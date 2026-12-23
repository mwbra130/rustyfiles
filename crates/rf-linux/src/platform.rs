//! Scaffolding implementations for the Linux platform layer.
//!
//! Only the minimum needed to compile `rf-app` and open a working window on
//! Linux lives here for now (`known`, `drives`, `listing`, `encoding`, `osver`,
//! `single_instance`, `handover`). Full freedesktop implementations (Trash,
//! UDisks2, inotify, `copy_file_range`, icon themes, `xdg-mime`) will replace
//! these stubs in follow-up PRs.
#![allow(dead_code, unused_variables)]

pub mod accent {
    use std::sync::atomic::{AtomicU32, Ordering};

    pub const DEFAULT_ACCENT: u32 = 0x0078D4;
    static OVERRIDE: AtomicU32 = AtomicU32::new(u32::MAX);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AccentPalette {
        pub shades: [u32; 7],
    }

    impl AccentPalette {
        pub fn light2(&self) -> u32 { self.shades[1] }
        pub fn dark1(&self) -> u32 { self.shades[4] }
        pub fn base(&self) -> u32 { self.shades[3] }
    }

    pub fn parse_palette(raw: &[u8]) -> Option<AccentPalette> {
        if raw.len() < 28 { return None; }
        let mut shades = [0u32; 7];
        for (i, chunk) in raw.chunks_exact(4).take(7).enumerate() {
            shades[i] = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        }
        Some(AccentPalette { shades })
    }

    // The desktop's accent colour (issue 2): KDE's AccentColor, a pywal palette (the colour a riced Hyprland or Sway desktop is
    // drawn in), GNOME's accent-color. Files are read at once; GNOME's setting needs `gsettings`, asked on a thread of its own so the
    // first paint never waits for it (the next paint has it).
    static GNOME: std::sync::OnceLock<(Option<u32>, Option<bool>)> = std::sync::OnceLock::new();
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn home() -> std::path::PathBuf { std::env::var_os("HOME").map(Into::into).unwrap_or_default() }

    fn rgb_of(text: &str) -> Option<u32> {
        let p: Vec<u32> = text.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        (p.len() >= 3).then(|| (p[0].min(255) << 16) | (p[1].min(255) << 8) | p[2].min(255))
    }

    fn kde_value(section: &str, key: &str) -> Option<String> {
        kde_value_in(&std::fs::read_to_string(dirs::config_dir()?.join("kdeglobals")).ok()?, section, key)
    }

    /// A value of KDE's `kdeglobals` (an ini file).
    fn kde_value_in(text: &str, section: &str, key: &str) -> Option<String> {
        let mut inside = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                inside = line == format!("[{section}]");
            } else if inside {
                if let Some(v) = line.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
                    return Some(v.to_string());
                }
            }
        }
        None
    }

    fn pywal() -> Option<(u32, bool)> {
        pywal_in(&std::fs::read_to_string(home().join(".cache/wal/colors.json")).ok()?)
    }

    /// pywal's `colors.json`: its `color4` is the colour a pywal theme draws its accents in (bars, borders), and its background
    /// says dark or light.
    fn pywal_in(text: &str) -> Option<(u32, bool)> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let accent = parse_hex(v["colors"]["color4"].as_str()?)?;
        let bg = parse_hex(v["special"]["background"].as_str()?)?;
        Some((accent, luminance(bg) < 0.5))
    }

    pub fn gnome_named(name: &str) -> Option<u32> {
        Some(match name.trim().trim_matches('\'') {
            "blue" => 0x3584E4,
            "teal" => 0x2190A4,
            "green" => 0x3A944A,
            "yellow" => 0xC88800,
            "orange" => 0xED5B00,
            "red" => 0xE62D42,
            "pink" => 0xD56199,
            "purple" => 0x9141AC,
            "slate" => 0x6F8396,
            _ => return None,
        })
    }

    fn gnome() -> (Option<u32>, Option<bool>) {
        if let Some(v) = GNOME.get() {
            return *v;
        }
        if !ASKED.swap(true, Ordering::Relaxed) {
            std::thread::spawn(|| {
                let ask = |key: &str| {
                    std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).stderr(std::process::Stdio::null()).output().ok()
                        .filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                };
                let accent = ask("accent-color").and_then(|n| gnome_named(&n));
                let dark = ask("color-scheme").map(|s| s.contains("dark"));
                let _ = GNOME.set((accent, dark));
            });
        }
        (None, None)
    }

    fn luminance(c: u32) -> f32 {
        let (r, g, b) = ((c >> 16) & 255, (c >> 8) & 255, c & 255);
        (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0
    }

    /// (accent, dark), read again at most every few seconds: the palette asks on every paint, and a changed wallpaper (pywal) or
    /// desktop setting is followed soon enough
    /// The desktop's colour as last read: (when, accent, dark, whether GNOME had answered).
    static LAST: parking_lot::Mutex<Option<(std::time::Instant, Option<u32>, bool, bool)>> = parking_lot::Mutex::new(None);

    /// Forgets the colour read last: the next look reads the desktop again (a new pywal palette was just written; without this
    /// it showed only once the 3 s were over).
    pub fn forget() { *LAST.lock() = None; }

    fn desktop() -> (Option<u32>, bool) {
        let mut last = LAST.lock();
        let gnome_now = GNOME.get().is_some();
        if let Some((at, a, d, had_gnome)) = *last {
            if at.elapsed() < std::time::Duration::from_secs(3) && had_gnome == gnome_now {
                return (a, d);
            }
        }
        let accent = kde_value("General", "AccentColor").and_then(|v| rgb_of(&v)).or_else(|| pywal().map(|p| p.0)).or_else(|| gnome().0);
        let dark = read_dark();
        *last = Some((std::time::Instant::now(), accent, dark, GNOME.get().is_some()));
        (accent, dark)
    }

    pub fn desktop_accent() -> Option<u32> { desktop().0 }

    fn mix(c: u32, with: u32, t: f32) -> u32 {
        let ch = |s: u32| -> u32 {
            let (a, b) = (((c >> s) & 255) as f32, ((with >> s) & 255) as f32);
            ((a + (b - a) * t).round() as u32).min(255) << s
        };
        ch(16) | ch(8) | ch(0)
    }

    pub fn system_palette() -> Option<AccentPalette> { Some(from_color(desktop_accent().unwrap_or(DEFAULT_ACCENT))) }

    pub fn set_override(color: Option<u32>) {
        OVERRIDE.store(color.unwrap_or(u32::MAX), Ordering::Relaxed);
    }

    pub fn override_color() -> Option<u32> {
        let v = OVERRIDE.load(Ordering::Relaxed);
        (v != u32::MAX).then_some(v)
    }

    pub fn palette() -> Option<AccentPalette> {
        Some(from_color(color()))
    }

    /// Windows' seven accent shades (light 3, 2, 1, the colour, dark 1, 2, 3), made from one colour.
    pub fn from_color(base: u32) -> AccentPalette {
        let w = 0xFFFFFF;
        AccentPalette { shades: [mix(base, w, 0.60), mix(base, w, 0.40), mix(base, w, 0.20), base, mix(base, 0, 0.20), mix(base, 0, 0.40), mix(base, 0, 0.60)] }
    }

    pub fn parse_hex(text: &str) -> Option<u32> {
        let s = text.trim().trim_start_matches('#');
        if s.len() != 6 { return None; }
        u32::from_str_radix(s, 16).ok()
    }

    pub fn to_hex(color: u32) -> String { format!("#{:06X}", color & 0x00FF_FFFF) }
    pub fn color() -> u32 { override_color().or_else(desktop_accent).unwrap_or(DEFAULT_ACCENT) }
    pub fn dark_from_value(light_theme: Option<u32>) -> bool { light_theme == Some(0) }
    /// KDE's window colour, a pywal background, GNOME's colour scheme, a GTK theme named dark; dark when nothing says.
    pub fn system_is_dark() -> bool { desktop().1 }
    fn read_dark() -> bool {
        if let Some(bg) = kde_value("Colors:Window", "BackgroundNormal").and_then(|v| rgb_of(&v)) {
            return luminance(bg) < 0.5;
        }
        if let Some((_, dark)) = pywal() {
            return dark;
        }
        if let Some(dark) = gnome().1 {
            return dark;
        }
        std::env::var("GTK_THEME").map_or(true, |t| t.to_ascii_lowercase().contains("dark"))
    }
    pub fn apps_use_dark() -> bool { system_is_dark() }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn kde_accent_and_window_colour_are_read() {
            let text = "[General]\nAccentColor=61,174,233\n\n[Colors:Window]\nBackgroundNormal=32,35,38\n";
            assert_eq!(kde_value_in(text, "General", "AccentColor").and_then(|v| rgb_of(&v)), Some(0x3DAEE9));
            let bg = kde_value_in(text, "Colors:Window", "BackgroundNormal").and_then(|v| rgb_of(&v)).unwrap();
            assert!(luminance(bg) < 0.5);
            assert_eq!(kde_value_in(text, "Colors:View", "BackgroundNormal"), None);
        }

        #[test]
        fn a_pywal_palette_gives_the_accent_and_dark() {
            let text = r##"{"special": {"background": "#0b0d10", "foreground": "#c2c2c3"}, "colors": {"color0": "#0b0d10", "color4": "#3D5E85"}}"##;
            assert_eq!(pywal_in(text), Some((0x3D5E85, true)));
            assert_eq!(pywal_in("{}"), None);
        }

        #[test]
        fn gnome_names_and_shades() {
            assert_eq!(gnome_named("'purple'"), Some(0x9141AC));
            assert_eq!(gnome_named("'nope'"), None);
            let p = from_color(0x3D5E85);
            assert_eq!(p.base(), 0x3D5E85);
            // lighter shades before the colour, darker after it
            assert!(luminance(p.light2()) > luminance(p.base()) && luminance(p.dark1()) < luminance(p.base()));
        }
    }
}

pub mod apppkg {
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind { Msix, MsixBundle, Apk, Ipa, Nuget }

    #[derive(Debug, Clone, Default)]
    pub struct AppInfo {
        pub name: Option<String>,
        pub id: Option<String>,
        pub version: Option<String>,
        pub publisher: Option<String>,
        pub arch: Vec<String>,
        pub min_os: Option<String>,
        pub permissions: usize,
        pub description: Option<String>,
        pub icon_png: Option<Vec<u8>>,
    }

    pub fn icon(_bytes: &[u8], _max: u32) -> Option<crate::thumbs::Bgra> { None }
    pub fn kind_of(_path: &Path) -> Option<Kind> { None }
    pub fn info(_path: &Path) -> Option<(Kind, AppInfo)> { None }
}

pub mod apps {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct App {
        pub name: String,
        pub id: String,
    }

    impl App {
        pub fn parsing(&self) -> String { self.id.clone() }
    }

    #[derive(Debug, Clone)]
    pub enum Direct {
        Shortcut(PathBuf),
        Packaged(String),
        Nothing,
    }

    pub fn direct_way(_id: &str, _target: Option<PathBuf>, _args: Option<String>, _shortcut: Option<PathBuf>) -> Direct {
        Direct::Nothing
    }
    pub fn direct_way_of(_app: &App) -> Direct { Direct::Nothing }
    pub fn launch_directly_for_probe(_app: &App) -> anyhow::Result<()> { anyhow::bail!("not implemented on Linux yet") }

    /// The folders applications' `.desktop` entries are read from: the user's first, then the system's (XDG Base Directory).
    fn data_dirs() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(d) = dirs::data_dir() {
            v.push(d);
        }
        let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        v.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
        v
    }

    /// One application's `[Desktop Entry]`, as much of it as the app list and starting it need.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Entry {
        /// The `.desktop` file's name ("firefox.desktop"): the id the list gives and the app gives back.
        id: String,
        name: String,
        exec: String,
        icon: String,
    }

    /// The entry a `.desktop` file's text holds, when it is one to show: a program with a name and a command, neither hidden
    /// nor `NoDisplay`, and its `TryExec=` (when it has one) really installed.
    fn entry_of(id: &str, text: &str) -> Option<Entry> {
        let mut section = false;
        let (mut name, mut exec, mut icon, mut kind) = (String::new(), String::new(), String::new(), String::new());
        let (mut try_exec, mut hidden, mut no_display) = (None, false, false);
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line == "[Desktop Entry]";
                continue;
            }
            if !section || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "Name" => name = v.to_string(),
                "Exec" => exec = v.to_string(),
                "Icon" => icon = v.to_string(),
                "TryExec" => try_exec = Some(v.to_string()),
                "Type" => kind = v.to_string(),
                "NoDisplay" => no_display = v.eq_ignore_ascii_case("true"),
                "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }
        if kind != "Application" || hidden || no_display || name.is_empty() || exec.is_empty() {
            return None;
        }
        if let Some(t) = try_exec.filter(|t| !t.is_empty()) {
            let there = if t.contains('/') { Path::new(&t).is_file() } else { crate::on_path(&t) };
            if !there {
                return None;
            }
        }
        Some(Entry { id: id.to_string(), name, exec, icon })
    }

    /// The applications of these data folders, each `.desktop` id once (the first folder keeps one it shares with a later
    /// folder, as the XDG spec says), sorted by name.
    fn entries_in(dirs: &[PathBuf]) -> Vec<Entry> {
        let mut by_id: std::collections::BTreeMap<String, Entry> = std::collections::BTreeMap::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(d.join("applications")) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if path.extension().and_then(|x| x.to_str()) != Some("desktop") {
                    continue;
                }
                let Some(id) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
                if by_id.contains_key(&id) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                if let Some(entry) = entry_of(&id, &text) {
                    by_id.insert(id, entry);
                }
            }
        }
        let mut v: Vec<Entry> = by_id.into_values().collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        v
    }

    /// The installed applications of the desktop: what "All apps" lists and what the default-app chooser offers.
    pub fn list() -> anyhow::Result<Vec<App>> {
        Ok(entries_in(&data_dirs()).into_iter().map(|e| App { name: e.name, id: e.id }).collect())
    }

    /// An `Exec=` line as a program and its arguments, with the field codes the spec gives: `%f %F %u %U` are the file (none
    /// here: the app list starts a program, not a file), `%i` the icon, `%c` the name, `%k` the desktop file, `%%` a percent.
    fn exec_argv(exec: &str, icon: &str, name: &str, desktop_file: &str) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for w in crate::thumbnails::split_args(exec) {
            // A field code may stand inside an argument ("--title=%c"), so each argument is rebuilt with its
            // codes expanded, and one left empty is dropped (issue 1362, the Desktop Entry spec).
            let mut word = String::new();
            let mut chars = w.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    word.push(c);
                    continue;
                }
                match chars.next() {
                    // no file: the app list starts a program, not a file
                    Some('f' | 'F' | 'u' | 'U') => {}
                    // %i stands for two arguments, so it is only expanded where it is the whole one
                    Some('i') if w == "%i" => {
                        if !icon.is_empty() {
                            out.push("--icon".into());
                            out.push(icon.into());
                        }
                    }
                    Some('c') => word.push_str(name),
                    Some('k') => word.push_str(desktop_file),
                    Some('%') => word.push('%'),
                    // deprecated by the spec: removed
                    Some('d' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                    // an unknown code stays as it was typed
                    Some(other) => {
                        word.push('%');
                        word.push(other);
                    }
                    None => word.push('%'),
                }
            }
            if !word.is_empty() {
                out.push(word);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Starts `argv` and leaves it running on its own: without a terminal, and reaped on a thread of its own so it is no
    /// zombie of this window.
    fn spawn(argv: &[String]) -> anyhow::Result<()> {
        let mut child = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow::anyhow!("{}: {e}", argv[0]))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// Starts one application of the list.
    pub fn launch(app: &App) -> anyhow::Result<()> {
        let dirs = data_dirs();
        let entry = entries_in(&dirs).into_iter().find(|e| e.id == app.id).ok_or_else(|| anyhow::anyhow!("{}: no application entry", app.id))?;
        let file = dirs.iter().map(|d| d.join("applications").join(&entry.id)).find(|p| p.is_file()).unwrap_or_default();
        let argv = exec_argv(&entry.exec, &entry.icon, &entry.name, &file.to_string_lossy())
            .ok_or_else(|| anyhow::anyhow!("{}: empty Exec=", entry.id))?;
        spawn(&argv)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-apps-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        fn desktop(name: &str, exec: &str) -> String {
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n")
        }

        /// The list the app asks for is the desktop's own applications (the public call, over XDG's folders).
        #[test]
        fn the_installed_applications_are_listed() {
            let d = scratch("xdg");
            let apps = d.join("applications");
            std::fs::create_dir_all(&apps).unwrap();
            std::fs::write(apps.join("firefox.desktop"), desktop("Firefox", "/usr/bin/firefox %u")).unwrap();
            std::fs::write(apps.join("hidden.desktop"), "[Desktop Entry]\nType=Application\nName=Hidden\nExec=x\nNoDisplay=true\n").unwrap();
            // SAFETY: this test alone sets these two variables, and it puts them back before it ends
            unsafe {
                std::env::set_var("XDG_DATA_HOME", &d);
                std::env::set_var("XDG_DATA_DIRS", d.join("system"));
            }
            let got = list();
            unsafe {
                std::env::remove_var("XDG_DATA_HOME");
                std::env::remove_var("XDG_DATA_DIRS");
            }
            let names: Vec<String> = got.unwrap().into_iter().map(|a| a.name).collect();
            assert_eq!(names, ["Firefox"]);
            let _ = std::fs::remove_dir_all(&d);
        }

        /// The list is read from the data folders: the user's entry wins over the system's of the same id, hidden and
        /// non-program entries are not apps, and the list is by name.
        #[test]
        fn the_application_list_is_read_once_per_id_and_sorted() {
            let d = scratch("list");
            let (user, system) = (d.join("user").join("applications"), d.join("system").join("applications"));
            std::fs::create_dir_all(&user).unwrap();
            std::fs::create_dir_all(&system).unwrap();
            std::fs::write(user.join("firefox.desktop"), desktop("Firefox", "/usr/bin/firefox %u")).unwrap();
            std::fs::write(system.join("firefox.desktop"), desktop("Firefox (system)", "/usr/bin/firefox")).unwrap();
            std::fs::write(system.join("gimp.desktop"), desktop("GIMP", "gimp %U")).unwrap();
            std::fs::write(system.join("hidden.desktop"), "[Desktop Entry]\nType=Application\nName=Hidden\nExec=x\nNoDisplay=true\n").unwrap();
            std::fs::write(system.join("gone.desktop"), "[Desktop Entry]\nType=Application\nName=Gone\nExec=x\nHidden=true\n").unwrap();
            std::fs::write(system.join("link.desktop"), "[Desktop Entry]\nType=Link\nName=A link\nURL=https://example.com\n").unwrap();
            std::fs::write(system.join("nothere.desktop"), "[Desktop Entry]\nType=Application\nName=Not here\nExec=x\nTryExec=/nonexistent/program\n").unwrap();
            std::fs::write(system.join("notes.txt"), "not a desktop entry").unwrap();
            let got: Vec<String> = entries_in(&[d.join("user"), d.join("system")]).into_iter().map(|e| e.name).collect();
            assert_eq!(got, ["Firefox", "GIMP"]);
            let _ = std::fs::remove_dir_all(&d);
        }

        /// `Exec=` becomes the program and its arguments; the field codes that stand for a file go (no file is opened), and
        /// the others are filled in.
        #[test]
        fn an_exec_line_becomes_the_program_and_its_arguments() {
            let argv = |exec, icon, name, file| exec_argv(exec, icon, name, file).unwrap();
            assert_eq!(argv("/usr/bin/firefox --new-window %u", "firefox", "Firefox", "/x/f.desktop"), ["/usr/bin/firefox", "--new-window"]);
            assert_eq!(argv("gimp %i %c %k %%", "gimp", "GIMP", "/x/g.desktop"), ["gimp", "--icon", "gimp", "GIMP", "/x/g.desktop", "%"]);
            // an empty icon gets no --icon with an empty argument
            assert_eq!(argv("app %i", "", "App", ""), ["app"]);
            assert_eq!(exec_argv("%f", "", "", ""), None, "nothing to start");
        }

        /// The Desktop Entry spec expands a field code wherever it stands in an argument ("--title=%c"), and
        /// the deprecated ones (%d %D %n %N %v %m) are removed. %i stands for two arguments, so it is only
        /// expanded where it is the whole one.
        #[test]
        fn field_codes_inside_an_argument_are_expanded() {
            let argv = |exec, icon, name, file| exec_argv(exec, icon, name, file).unwrap();
            assert_eq!(
                argv("app --title=%c --icon=%k %d", "appicon", "My App", "/x/a.desktop"),
                ["app", "--title=My App", "--icon=/x/a.desktop"]
            );
            assert_eq!(argv("app %%f", "", "", ""), ["app", "%f"], "%% is a percent, not a code");
            assert_eq!(argv("app --icon=%i", "appicon", "", ""), ["app", "--icon=%i"], "a two-argument code only whole");
        }

        /// A program of the list really starts, detached, with the arguments its entry asks for.
        #[test]
        fn an_application_starts_from_its_entry() {
            let d = scratch("launch");
            let apps = d.join("applications");
            std::fs::create_dir_all(&apps).unwrap();
            let mark = d.join("started");
            std::fs::write(apps.join("probe.desktop"), desktop("Probe", &format!("/bin/sh -c \"echo hi > {}\" %U", mark.display()))).unwrap();
            let entry = entries_in(&[d.clone()]).into_iter().find(|e| e.id == "probe.desktop").unwrap();
            let argv = exec_argv(&entry.exec, &entry.icon, &entry.name, "").unwrap();
            spawn(&argv).unwrap();
            for _ in 0..100 {
                if mark.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(std::fs::read_to_string(&mark).unwrap(), "hi\n");
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}


pub mod clipboard {
    use std::path::PathBuf;
    use crate::fileops::Transfer;

    pub enum Content {
        Png(Vec<u8>),
        Rgba { w: u32, h: u32, rgba: Vec<u8> },
        Text(String),
    }

    // The files copied or cut are kept in this process, so Copy, Cut and Paste work between rustyfiles' own folders, tabs and
    // windows. They are not on the desktop's clipboard yet: rf-gpui's Linux clipboard holds text and pictures only (no
    // text/uri-list), so another program does not see them, nor do they see its files.
    static FILES: std::sync::Mutex<Option<(Vec<PathBuf>, Transfer)>> = std::sync::Mutex::new(None);
    static SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

    fn files() -> std::sync::MutexGuard<'static, Option<(Vec<PathBuf>, Transfer)>> {
        FILES.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn clear(_owner: isize) -> anyhow::Result<()> {
        *files() = None;
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub fn sequence() -> u32 { SEQUENCE.load(std::sync::atomic::Ordering::Relaxed) }
    pub fn set_files(_owner: isize, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
        *files() = (!paths.is_empty()).then(|| (paths.to_vec(), kind));
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub fn has_files() -> bool { files().is_some() }
    pub fn can_paste() -> bool { has_files() }
    pub fn get_files(_owner: isize) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> { Ok(files().clone()) }
    pub fn get_content(_owner: isize) -> anyhow::Result<Option<Content>> { Ok(None) }
    pub fn set_image(_owner: isize, _w: u32, _h: u32, _rgba: &[u8], _png: &[u8]) -> anyhow::Result<()> { Ok(()) }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn files_put_on_the_clipboard_come_back_with_how_they_go() {
            let before = sequence();
            set_files(0, &[PathBuf::from("/a"), PathBuf::from("/b c")], Transfer::Move).unwrap();
            assert!(sequence() != before && has_files() && can_paste());
            assert_eq!(get_files(0).unwrap(), Some((vec![PathBuf::from("/a"), PathBuf::from("/b c")], Transfer::Move)));
            set_files(0, &[], Transfer::Copy).unwrap();
            assert!(!has_files(), "nothing copied is an empty clipboard");
            set_files(0, &[PathBuf::from("/a")], Transfer::Copy).unwrap();
            clear(0).unwrap();
            assert_eq!(get_files(0).unwrap(), None);
        }
    }
}

pub mod complete {
    use std::path::PathBuf;

    /// Folder completions for `input`: the folders whose name starts with what was typed after
    /// the last separator, in any case, sorted the way the file list sorts names and at most
    /// `limit` of them. `~` at the start is the user's folder; hidden folders are left out unless
    /// `include_hidden`, or the typed name itself starts with a dot. Only folders, and only for an
    /// absolute place (what `completable` takes).
    pub fn complete_dirs(input: &str, limit: usize, include_hidden: bool) -> Vec<PathBuf> {
        if limit == 0 {
            return Vec::new();
        }
        let input = input.trim().trim_matches('"');
        let home = std::env::var("HOME").unwrap_or_default();
        let input = expand_home(input, &home);
        let Some(cut) = input.rfind('/') else { return Vec::new() };
        let (dir, prefix) = (&input[..=cut], input[cut + 1..].to_lowercase());
        if !dir.starts_with('/') {
            return Vec::new();
        }
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else { return out };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // A typed dot asks for the hidden ones (issue 2909): the rest stay out unless asked for.
            if !include_hidden && name.starts_with('.') && !prefix.starts_with('.') {
                continue;
            }
            if !name.to_lowercase().starts_with(&prefix) {
                continue;
            }
            // (a link to a folder counts, as it does in the file list)
            let path = PathBuf::from(dir).join(entry.file_name());
            if !path.is_dir() {
                continue;
            }
            out.push(path);
        }
        out.sort_by(|a, b| {
            rf_core::sort::natural_cmp(&a.file_name().unwrap_or_default().to_string_lossy(), &b.file_name().unwrap_or_default().to_string_lossy())
        });
        out.truncate(limit);
        out
    }

    /// `~` and `~/...` with the user's folder, as a shell and the address bar read them; any other
    /// text (another user's `~name`, a path) is kept as it is.
    fn expand_home(input: &str, home: &str) -> String {
        let home = home.trim_end_matches('/');
        if home.is_empty() {
            return input.to_string();
        }
        match input.strip_prefix('~') {
            Some("") => home.to_string(),
            Some(rest) if rest.starts_with('/') => format!("{home}{rest}"),
            _ => input.to_string(),
        }
    }
    pub fn completable(p: &str) -> bool { p.starts_with('/') || p.starts_with('~') }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-complete-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn typed_paths_complete_to_their_folders() {
            let base = scratch("dirs");
            for dir in ["Alpha", "alphabet", "Beta", ".hidden"] {
                std::fs::create_dir_all(base.join(dir)).unwrap();
            }
            std::fs::write(base.join("Alpha.txt"), b"x").unwrap();

            let names = |input: &str, limit: usize, hidden: bool| -> Vec<String> {
                complete_dirs(input, limit, hidden).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
            };
            assert_eq!(names(&format!("{}/Al", base.display()), 10, false), ["Alpha", "alphabet"], "prefix in any case, files left out");
            assert_eq!(names(&format!("{}/", base.display()), 10, false), ["Alpha", "alphabet", "Beta"], "hidden folders only when asked");
            assert!(names(&format!("{}/", base.display()), 10, true).contains(&".hidden".to_string()));
            assert_eq!(names(&format!("{}/", base.display()), 2, true).len(), 2, "the limit is kept");
            std::os::unix::fs::symlink(base.join("Alpha"), base.join("link")).unwrap();
            assert!(names(&format!("{}/li", base.display()), 10, false).contains(&"link".to_string()), "a link to a folder completes too");
            assert!(complete_dirs("relative/Al", 5, false).is_empty());
            assert!(complete_dirs(&format!("{}/missing/", base.display()), 5, false).is_empty());
            assert!(complete_dirs(&format!("{}/Al", base.display()), 0, false).is_empty(), "no limit, nothing");
            std::fs::remove_dir_all(&base).unwrap();
        }

        /// Issue 2909: a typed dot means the hidden folders are what is asked for. With
        /// hidden items off the rest stay out, but ".con" completes ".config".
        #[test]
        fn a_typed_dot_completes_hidden_folders() {
            let base = scratch("hidden-prefix");
            std::fs::create_dir_all(base.join(".config")).unwrap();
            std::fs::create_dir_all(base.join("config")).unwrap();
            let names = |input: &str| -> Vec<String> {
                complete_dirs(input, 10, false).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
            };
            assert_eq!(names(&format!("{}/.con", base.display())), [".config"], "the dot asks for the hidden one");
            assert_eq!(names(&format!("{}/con", base.display())), ["config"], "without it hidden folders stay out");
            std::fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn a_tilde_is_the_home_folder() {
            assert_eq!(expand_home("~/Pictures", "/home/ada"), "/home/ada/Pictures");
            assert_eq!(expand_home("~", "/home/ada"), "/home/ada");
            assert_eq!(expand_home("~", "/home/ada/"), "/home/ada");
            assert_eq!(expand_home("/tmp/x", "/home/ada"), "/tmp/x");
            assert_eq!(expand_home("~other/x", "/home/ada"), "~other/x");
            assert_eq!(expand_home("~/x", ""), "~/x", "no home known: as typed");
        }
    }
}

pub mod datefmt {
    //! The "System" date style: the short date and time of the user's locale (LC_ALL, LC_TIME or LANG), as `date +%x` writes
    //! them. It was ISO 8601 for everyone, the same as the "Universal" style. With no usable locale (the C locale, a locale that
    //! is not installed, a format chrono cannot write) it stays ISO 8601.
    use chrono::format::{Item, StrftimeItems};
    use chrono::{DateTime, Local};
    use std::sync::OnceLock;

    struct Formats {
        date: String,
        time: String,
    }

    pub fn short_date_time(dt: &DateTime<Local>) -> Option<String> {
        Some(match formats() {
            Some(f) => format!("{} {}", dt.format(&f.date), dt.format(&f.time)),
            None => dt.format("%Y-%m-%d %H:%M").to_string(),
        })
    }
    pub fn short_date(dt: &DateTime<Local>) -> Option<String> {
        Some(match formats() {
            Some(f) => dt.format(&f.date).to_string(),
            None => dt.format("%Y-%m-%d").to_string(),
        })
    }

    /// The locale's formats, read once (the locale of a running program does not change).
    fn formats() -> Option<&'static Formats> {
        static FORMATS: OnceLock<Option<Formats>> = OnceLock::new();
        FORMATS.get_or_init(|| locale_formats().and_then(|(d, t)| usable(&d, &t))).as_ref()
    }

    /// D_FMT and T_FMT of the locale the environment names for LC_TIME. Read through a locale object of its own: `setlocale`
    /// would change the whole process, under threads that are already running.
    fn locale_formats() -> Option<(String, String)> {
        // SAFETY: `newlocale` gets a valid C string and no base locale. `nl_langinfo_l` is given the locale it returned, which
        // is freed only after both strings it points into were copied out.
        unsafe {
            let loc = libc::newlocale(libc::LC_TIME_MASK, c"".as_ptr(), std::ptr::null_mut());
            if loc.is_null() {
                return None;
            }
            let item = |what| {
                let p = libc::nl_langinfo_l(what, loc);
                (!p.is_null()).then(|| std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
            };
            let formats = item(libc::D_FMT).zip(item(libc::T_FMT));
            libc::freelocale(loc);
            formats
        }
    }

    /// The date format and the time format without seconds, when the locale is not the C one and chrono can write the date (a
    /// format chrono does not know would fail at the first date shown). A time chrono cannot write is "13:45".
    fn usable(date: &str, time: &str) -> Option<Formats> {
        // (the C and POSIX locale, also what glibc gives for C.UTF-8: no regional format chosen)
        if date == "%m/%d/%y" && time == "%H:%M:%S" {
            return None;
        }
        let writable = |f: &str| !f.trim().is_empty() && StrftimeItems::new(f).all(|i| !matches!(i, Item::Error));
        // Day and month names: chrono writes them in English only, and in full ("Thursday 05 November 2026" for en_IN), too
        // long for a column, so such a locale keeps ISO 8601.
        let names = ["%a", "%A", "%b", "%B", "%h"].iter().any(|n| date.contains(n));
        if names || !writable(date) {
            return None;
        }
        let time = without_seconds(time);
        let time = if writable(&time) { time } else { "%H:%M".into() };
        Some(Formats { date: date.to_string(), time })
    }

    /// "13:45" as the file list shows it, from a locale time format that has seconds (and sometimes the zone, "%Z").
    fn without_seconds(time: &str) -> String {
        let mut t = time.replace("%T", "%H:%M").replace("%r", "%I:%M %p").replace(" %Z", "").replace("%Z", "");
        // the seconds with the mark before them (":", ".") or the word after them (ja_JP "%S秒", ko_KR " %S초")
        for s in [":%S", ".%S", " %S초", "%S秒", "%S초", "%S"] {
            t = t.replace(s, "");
        }
        t.trim().to_string()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn written(date: &str, time: &str) -> Option<(String, String)> {
            let f = usable(date, time)?;
            let dt = chrono::NaiveDate::from_ymd_opt(2026, 11, 5).unwrap().and_hms_opt(13, 45, 9).unwrap();
            Some((dt.format(&f.date).to_string(), dt.format(&f.time).to_string()))
        }

        #[test]
        fn locale_formats_are_written_without_seconds() {
            // glibc's ru_RU, de_DE, en_US, en_GB and tr_TR
            assert_eq!(written("%d.%m.%Y", "%H:%M:%S"), Some(("05.11.2026".into(), "13:45".into())));
            assert_eq!(written("%m/%d/%Y", "%r"), Some(("11/05/2026".into(), "01:45 PM".into())));
            assert_eq!(written("%d/%m/%y", "%T"), Some(("05/11/26".into(), "13:45".into())));
            assert_eq!(written("%d-%m-%Y", "%H:%M:%S"), Some(("05-11-2026".into(), "13:45".into())));
        }

        #[test]
        fn seconds_and_zones_are_dropped_in_other_forms_too() {
            // ja_JP, ko_KR, a %T or %r inside a longer format, and the zone of en_IN's "%I:%M:%S %p %Z"
            assert_eq!(without_seconds("%H時%M分%S秒"), "%H時%M分");
            assert_eq!(without_seconds("%p %I시 %M분 %S초"), "%p %I시 %M분");
            assert_eq!(without_seconds("%T %Z"), "%H:%M");
            assert_eq!(without_seconds("%I:%M:%S %p %Z"), "%I:%M %p");
            assert_eq!(without_seconds("%H.%M.%S"), "%H.%M");
        }

        #[test]
        fn the_c_locale_names_and_unknown_dates_stay_iso() {
            assert!(usable("%m/%d/%y", "%H:%M:%S").is_none());
            assert!(usable("", "%H:%M:%S").is_none());
            assert!(usable("%Ey", "%H:%M:%S").is_none());
            assert!(usable("%A %d %B %Y", "%I:%M:%S %p %Z").is_none());
            // a time chrono cannot write leaves the locale's date
            assert_eq!(written("%d.%m.%Y", "%OH:%OM:%OS"), Some(("05.11.2026".into(), "13:45".into())));
        }
    }
}

pub mod design {
    use std::path::Path;

    pub const EXTENSIONS: &[&str] = &[
        "cdr", "cdrt", "ai", "eps", "epsf", "fig", "kra", "ora", "sketch", "xd", "xmind", "pdn", "pip", "pix", "procreate",
    ];
    pub fn is_design_ext(ext: &str) -> bool {
        EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext))
    }
    pub fn sniff(_ext: &str, _head: &[u8]) -> bool { false }
    pub fn preview(_path: &Path) -> Option<image::RgbaImage> { None }
}

pub mod dialogs {
    use std::path::{Path, PathBuf};

    pub enum Pick<'a> {
        Folder,
        File { filters: &'a [(&'a str, &'a str)] },
        Save { filters: &'a [(&'a str, &'a str)], default_name: &'a str },
    }

    /// The desktop's own chooser: zenity (GTK) or, on KDE, kdialog. Issue 2: as a stub every "Choose a folder" (Ferry's folder
    /// for received files among them) did nothing on Linux. None when cancelled or when neither program is there.
    pub fn pick(_owner: isize, title: &str, kind: Pick<'_>) -> Option<PathBuf> {
        let out = if crate::on_path("zenity") {
            let mut c = std::process::Command::new("zenity");
            c.args(["--file-selection", &format!("--title={title}")]);
            match &kind {
                Pick::Folder => {
                    c.arg("--directory");
                }
                Pick::File { filters } => {
                    c.args(zenity_filters(filters));
                }
                Pick::Save { filters, default_name } => {
                    c.args(["--save", "--confirm-overwrite", &format!("--filename={default_name}")]).args(zenity_filters(filters));
                }
            }
            c.output().ok()?
        } else if crate::on_path("kdialog") {
            let mut c = std::process::Command::new("kdialog");
            c.args(["--title", title]);
            match &kind {
                Pick::Folder => c.args(["--getexistingdirectory", "."]),
                Pick::File { .. } => c.args(["--getopenfilename", "."]),
                Pick::Save { default_name, .. } => c.args(["--getsavefilename", default_name]),
            };
            c.output().ok()?
        } else {
            log::warn!("pick: neither zenity nor kdialog is installed");
            return None;
        };
        let path = String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string();
        (out.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
    }
    /// Windows' filters ("Pictures", "*.png;*.jpg") as zenity's ("--file-filter=Pictures | *.png *.jpg").
    fn zenity_filters(filters: &[(&str, &str)]) -> Vec<String> {
        filters.iter().map(|(name, pattern)| format!("--file-filter={name} | {}", pattern.replace(';', " "))).collect()
    }
    #[cfg(test)]
    #[test]
    fn filters_are_written_the_zenity_way() {
        assert_eq!(zenity_filters(&[("Pictures", "*.png;*.jpg")]), vec!["--file-filter=Pictures | *.png *.jpg".to_string()]);
    }
    // Starting at sign-in: an XDG autostart entry in ~/.config/autostart ("Desktop Application Autostart Specification"), which
    // GNOME, KDE Plasma, Xfce, Cinnamon, MATE and LXQt read at sign-in. It opens a window: with no tray icon on Linux yet, a start
    // in the background (`--background`, Windows') would leave nothing to see.
    const AUTOSTART_FILE: &str = "com.rustyfiles.linux.desktop";

    fn autostart_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("autostart").join(AUTOSTART_FILE))
    }

    /// Whether the entry starts the app: present, and not turned off (`Hidden=true`, or GNOME's `X-GNOME-Autostart-enabled=false`
    /// that its Startup Applications writes).
    fn autostart_is_on(text: &str) -> bool {
        // (the spec allows spaces around `=`)
        let value = |key: &str| {
            text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_ascii_lowercase()))
        };
        value("Hidden").as_deref() != Some("true") && value("X-GNOME-Autostart-enabled").as_deref() != Some("false")
    }

    /// `path` as one argument of an `Exec` key (Desktop Entry Specification, "The Exec key"): in double quotes with `"`, `` ` ``, `$`
    /// and `\` escaped by a backslash, then every backslash doubled as a string value asks, and `%` doubled. None for a path that
    /// is not UTF-8 or holds a control character, which the key cannot carry.
    fn exec_arg(path: &Path) -> Option<String> {
        let s = path.to_str().filter(|s| !s.chars().any(char::is_control))?;
        let mut quoted = String::from("\"");
        for c in s.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        Some(quoted.replace('\\', "\\\\").replace('%', "%%"))
    }

    fn autostart_entry(exe: &Path) -> anyhow::Result<String> {
        let exec = exec_arg(exe).ok_or_else(|| anyhow::anyhow!("the program's path cannot go in an autostart entry: {}", exe.display()))?;
        Ok(format!(
            "[Desktop Entry]\nType=Application\nName=rustyfiles\nExec={exec}\nIcon=rustyfiles\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        ))
    }

    pub fn starts_with_windows() -> bool {
        autostart_path().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| autostart_is_on(&t))
    }
    pub fn starts_with_windows_as(_name: &str) -> bool { false }
    pub fn set_start_with_windows(exe: &Path, on: bool) -> anyhow::Result<()> {
        let path = autostart_path().ok_or_else(|| anyhow::anyhow!("no configuration folder"))?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow::anyhow!("{}: {e}", path.display())),
                _ => Ok(()),
            };
        }
        let text = autostart_entry(exe)?;
        let dir = path.parent().ok_or_else(|| anyhow::anyhow!("no autostart folder"))?;
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("{}: {e}", dir.display()))?;
        // (written beside it and renamed: a sign-in never reads half an entry)
        let part = dir.join(format!(".{AUTOSTART_FILE}.part"));
        std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, &path)).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            anyhow::anyhow!("{}: {e}", path.display())
        })
    }

    #[cfg(test)]
    mod autostart_tests {
        use super::*;

        #[test]
        fn a_path_goes_in_exec_quoted_and_escaped() {
            assert_eq!(exec_arg(Path::new("/usr/bin/rustyfiles")).unwrap(), "\"/usr/bin/rustyfiles\"");
            assert_eq!(exec_arg(Path::new("/home/u/My Apps/rusty files.AppImage")).unwrap(), "\"/home/u/My Apps/rusty files.AppImage\"");
            // `"`, `$` and `\` take a backslash, which is doubled again; `%` is doubled
            assert_eq!(exec_arg(Path::new("/a\"b$c\\d%e")).unwrap(), "\"/a\\\\\"b\\\\$c\\\\\\\\d%%e\"");
            assert_eq!(exec_arg(Path::new("/a\nb")), None);
        }

        #[test]
        fn the_entry_says_whether_it_starts_the_app() {
            let entry = autostart_entry(Path::new("/opt/rustyfiles/rustyfiles")).unwrap();
            assert!(entry.starts_with("[Desktop Entry]\n") && entry.contains("\nExec=\"/opt/rustyfiles/rustyfiles\"\n"));
            assert!(autostart_is_on(&entry));
            assert!(!autostart_is_on(&entry.replace("X-GNOME-Autostart-enabled=true", "X-GNOME-Autostart-enabled=false")));
            assert!(!autostart_is_on(&format!("{entry}Hidden=true\n")));
            assert!(!autostart_is_on(&format!("{entry}Hidden = true\n")));
        }
    }
    pub fn set_sign_in_task(_exe: &Path, _on: bool) -> std::io::Result<()> { Ok(()) }
    pub fn set_start_with_windows_as(_name: &str, _exe: &Path, _args: &[&str], _on: bool) -> anyhow::Result<()> { Ok(()) }
}

pub mod diskusage;

pub mod duplicates;

/// The document previews (Word, Excel, PowerPoint, OpenDocument, RTF, HTML, SQLite, crash dumps,
/// prefetch files) are pure parsing with no Windows call in them: the very same source as rf-win's,
/// so that the two cannot drift apart.
#[path = "../../rf-win/src/docs/mod.rs"]
pub mod docs;

pub mod drives {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    static HIDDEN_MASK: AtomicU32 = AtomicU32::new(0);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DriveKind { Fixed, Removable, Network, Optical, RamDisk, Unknown }

    #[derive(Debug, Clone)]
    pub struct Drive {
        pub root: PathBuf,
        pub letter: char,
        pub label: String,
        pub kind: DriveKind,
        pub total: u64,
        pub free: u64,
        pub fs: String,
        pub external: bool,
        /// Listed but not mounted (an unmounted partition, a card reader with no card), as on Windows.
        pub no_media: bool,
    }

    impl Drive {
        pub fn display_name(&self) -> String {
            if self.label.is_empty() {
                self.root.display().to_string()
            } else {
                self.label.clone()
            }
        }
        pub fn used_fraction(&self) -> f32 {
            if self.total == 0 { return 0.0; }
            (self.total.saturating_sub(self.free) as f64 / self.total as f64) as f32
        }
    }

    pub fn letter_bit(letter: char) -> Option<u32> {
        let up = letter.to_ascii_uppercase();
        if up.is_ascii_uppercase() { Some(1u32 << (up as u32 - 'A' as u32)) } else { None }
    }
    pub fn mask_of_letters<S: AsRef<str>>(letters: &[S]) -> u32 {
        letters.iter().filter_map(|s| s.as_ref().chars().next().and_then(letter_bit)).fold(0, |a, b| a | b)
    }
    pub fn letters_of_mask(mask: u32) -> Vec<char> {
        (0..26).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
    }
    pub fn set_hidden(mask: u32) { HIDDEN_MASK.store(mask, Ordering::Relaxed); }
    pub fn hidden() -> u32 { HIDDEN_MASK.load(Ordering::Relaxed) }
    pub fn policy_hidden() -> u32 { 0 }
    pub fn visible_drives() -> Vec<Drive> {
        let hidden = hidden();
        list_drives().into_iter().filter(|d| letter_bit(d.letter).is_none_or(|b| hidden & b == 0)).collect()
    }
    pub fn letter_present(letter: char) -> bool { list_drives().iter().any(|d| d.letter.eq_ignore_ascii_case(&letter)) }

    /// The mounted and mountable volumes (crate::devices: sysfs, udev and mountinfo).
    pub fn list_drives() -> Vec<Drive> { crate::devices::drives().into_iter().map(|(d, _)| d).collect() }

    pub fn share_label(_share: &str) -> Option<String> { None }
    pub fn mapped_label(_share: &str) -> Option<String> { None }
    pub fn set_mapped_label(_share: &str, _label: &str) -> std::io::Result<()> { Ok(()) }
    pub fn share_of(_letter: char) -> Option<String> { None }
    pub fn mapped_drives() -> Vec<(char, String)> { Vec::new() }
    fn volume_of(p: &Path) -> Option<crate::devices::Volume> {
        // the volume whose mount point is the longest prefix of the path
        crate::devices::scan().into_iter().filter(|v| v.mount.as_ref().is_some_and(|m| p.starts_with(m))).max_by_key(|v| v.mount.as_ref().map_or(0, |m| m.as_os_str().len()))
    }
    // (GVfs's folders too: one FUSE mount holds every place it connected, so its file system type says nothing)
    pub fn is_network_path(p: &Path) -> bool { crate::gvfs::is_mounted_path(p) || volume_of(p).is_some_and(|v| v.network) }
    pub fn external_bus(letter: char) -> bool { list_drives().iter().any(|d| d.letter.eq_ignore_ascii_case(&letter) && d.external) }
    pub fn is_removable(path: &Path) -> bool { volume_of(path).is_some_and(|v| v.removable) }
    pub fn slow_to_read(path: &Path) -> bool { crate::gvfs::is_mounted_path(path) || volume_of(path).is_some_and(|v| v.network || v.rotational) }
    pub fn drive_mask() -> u32 { crate::devices::mask() }
    pub fn seek_penalty(path: &Path) -> Option<bool> { volume_of(path).filter(|v| !v.network).map(|v| v.rotational) }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Bus { Nvme, Sata, Usb, Sd, Raid, Spaces, Scsi, Virtual, Other(u32) }

    #[derive(Debug, Clone, Default)]
    pub struct DiskInfo {
        pub bus: Option<Bus>,
        pub model: Option<String>,
        pub seek_penalty: Option<bool>,
        pub removable: bool,
        pub host_memory_buffer_kib: Option<(u32, u32)>,
    }

    impl DiskInfo {
        pub fn dramless(&self) -> Option<bool> { None }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub enum DiskKind { Hdd, SataSsd, NvmeSsd, DramlessSsd, UsbStick, Network, Unknown }

    impl DiskKind {
        pub const CHOICES: [DiskKind; 6] = [
            DiskKind::Hdd, DiskKind::SataSsd, DiskKind::NvmeSsd, DiskKind::DramlessSsd, DiskKind::UsbStick, DiskKind::Network,
        ];
    }

    pub fn disk_info(path: &Path) -> DiskInfo {
        let Some(v) = volume_of(path) else { return DiskInfo::default() };
        let bus = if v.network { None } else if v.usb { Some(Bus::Usb) } else if v.disk.starts_with("nvme") { Some(Bus::Nvme) } else if v.disk.starts_with("mmcblk") { Some(Bus::Sd) } else if v.disk.starts_with("sd") { Some(Bus::Sata) } else { Some(Bus::Other(0)) };
        DiskInfo { bus, model: (!v.model.is_empty()).then(|| v.model.clone()), seek_penalty: (!v.network).then_some(v.rotational), removable: v.removable, host_memory_buffer_kib: None }
    }
    pub fn disk_kind(path: &Path) -> DiskKind {
        if volume_of(path).is_some_and(|v| v.network) { return DiskKind::Network; }
        kind_from(&disk_info(path))
    }
    pub fn kind_from(i: &DiskInfo) -> DiskKind {
        match (i.bus, i.seek_penalty) {
            (Some(Bus::Usb | Bus::Sd), Some(false)) if i.removable => DiskKind::UsbStick,
            (_, Some(true)) => DiskKind::Hdd,
            (Some(Bus::Nvme), _) => DiskKind::NvmeSsd,
            (Some(_), Some(false)) => DiskKind::SataSsd,
            _ => DiskKind::Unknown,
        }
    }
    pub fn space_of(root: &Path) -> Option<(u64, u64)> {
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let c = std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).ok()?;
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let unit = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        Some((st.f_bavail as u64 * unit, st.f_blocks as u64 * unit))
    }
    pub fn label_and_fs_of(_root: &Path) -> Option<(String, String)> {
        None
    }
}

pub mod editors {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Editor {
        pub name: &'static str,
        pub exe: PathBuf,
    }

    pub fn peek() -> (Vec<Editor>, bool) { (Vec::new(), true) }
    pub fn refresh() -> bool { false }
    pub fn installed() -> Vec<Editor> { Vec::new() }
    pub fn name_of(list: &[Editor], exe: &Path) -> Option<&'static str> {
        list.iter().find(|e| e.exe == exe).map(|e| e.name)
    }
    pub fn registered_program(_name: &str, _exe: &str) -> Option<PathBuf> { None }
}

pub mod elf {
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind { Unknown, Relocatable, Executable, Shared, Core }

    #[derive(Debug, Clone)]
    pub struct ElfInfo {
        pub bits: u8,
        pub little_endian: bool,
        pub machine: String,
        pub kind: Kind,
        pub os: Option<&'static str>,
        pub interpreter: Option<String>,
        pub soname: Option<String>,
        pub needed: Vec<String>,
    }

    pub fn is_elf(_path: &Path) -> bool { false }
    pub fn info(_path: &Path) -> Option<ElfInfo> { None }
    pub fn parse(_b: &[u8]) -> Option<ElfInfo> { None }
}

pub mod encoding {
    pub fn legacy_ansi_codepage() -> u32 { 65001 }
    pub fn decode_text(raw: &[u8]) -> String { String::from_utf8_lossy(raw).into_owned() }
    pub fn user_locale_is_turkish() -> bool {
        ["LC_ALL", "LC_COLLATE", "LANG"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.is_empty())
            .is_some_and(|v| v.to_ascii_lowercase().starts_with("tr"))
    }
}

pub mod fastcopy {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::SystemTime;
    use crate::drives::DiskKind;
    use crate::fileops::{Tracker, Transfer};

    pub static DROP_WSL_ZONE: AtomicBool = AtomicBool::new(false);
    pub const NOT_VERIFIED: &str = "Unverified files";
    pub const VERIFYING: &str = "Verifying…";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Verify { Off, Quick, Full }

    #[derive(Debug, Clone)]
    pub struct Conflict {
        pub src: PathBuf,
        pub dst: PathBuf,
        pub src_dir: bool,
        pub dst_dir: bool,
        pub src_size: u64,
        pub dst_size: u64,
        pub src_time: Option<SystemTime>,
        pub dst_time: Option<SystemTime>,
    }

    impl Conflict {
        pub fn mismatched(&self) -> bool { self.src_dir != self.dst_dir }
    }

    /// As on Windows: `As` is "keep both" under a name the user typed.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Resolve { Replace, Skip, KeepBoth, As(String) }

    #[derive(Debug, Clone, Default)]
    pub struct Outcome {
        pub undo: Vec<(PathBuf, PathBuf)>,
        pub failed: Vec<(PathBuf, PathBuf)>,
        pub whole: Vec<PathBuf>,
    }

    #[derive(Debug, Clone)]
    pub struct Interrupted {
        pub journal: PathBuf,
        pub kind: Transfer,
        pub verify: Verify,
        pub sources: Vec<PathBuf>,
        pub dest: PathBuf,
        pub files: usize,
        pub done: usize,
    }

    pub fn on_wsl(_p: &Path) -> bool { false }
    pub fn set_journal_dir(_dir: PathBuf) {}
    pub fn interrupted() -> Vec<Interrupted> { Vec::new() }
    pub fn discard(_journal: &Path) {}
    pub fn resume(_journal: &Path, _tracker: Arc<Tracker>) -> anyhow::Result<bool> { Ok(false) }
    pub fn set_disk_overrides(_list: Vec<(String, DiskKind)>) {}
    pub fn kind_for(_p: &Path) -> DiskKind { DiskKind::Unknown }
    pub fn threads_for_kind(_kind: DiskKind, _cores: usize) -> usize { 1 }
    pub fn copy(sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker, _threads: usize) -> Outcome {
        let before = tracker.results.lock().unwrap().len();
        let ok = crate::ops::transfer(Transfer::Copy, sources, dest_dir, tracker).is_ok();
        let undo = tracker.results.lock().unwrap()[before..].to_vec();
        let failed = if ok { Vec::new() } else { tracker.failures.lock().unwrap().iter().filter_map(|(_, p)| p.clone().map(|p| (p, dest_dir.to_path_buf()))).collect() };
        Outcome { undo, failed, whole: Vec::new() }
    }
    pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        crate::ops::transfer(kind, sources, dest_dir, &tracker)
    }
}

pub mod fastdelete {
    use std::path::PathBuf;
    use std::sync::Arc;
    use crate::fileops::Tracker;

    pub fn delete_permanent(paths: &[PathBuf], tracker: Arc<Tracker>, _threads: usize) -> anyhow::Result<bool> {
        crate::ops::delete_permanent(paths, &tracker)
    }
    pub fn delete_without_shell(paths: &[PathBuf], tracker: Arc<Tracker>, _threads: usize) -> anyhow::Result<bool> {
        crate::ops::delete_permanent(paths, &tracker)
    }
    pub fn remove_verified(_files: &[PathBuf], _dirs: &[PathBuf]) -> bool { false }
    pub fn threads_for(_paths: &[PathBuf]) -> usize { 1 }
}

pub mod fastrecycle {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use crate::fileops::Tracker;

    pub fn info_bytes(_size: u64, _deleted: u64, _original: &str) -> Vec<u8> { Vec::new() }
    pub fn bin_names(_item: &Path, _six: &str) -> (String, String) { (String::new(), String::new()) }
    pub fn recycle(paths: &[PathBuf], _tracker: &Arc<Tracker>) -> Vec<PathBuf> { paths.to_vec() }
    pub fn bin_refuses_any(_paths: &[PathBuf]) -> bool { false }
}

pub mod fileactions {
    use std::path::{Path, PathBuf};

    pub fn is_image(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif")
        })
    }
    pub fn is_font(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "woff" | "woff2")
        })
    }
    pub fn is_runnable(_p: &Path) -> bool { false }
    pub fn is_msi(_p: &Path) -> bool { false }
    pub fn is_disk_image(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("iso"))
    }
    pub fn has_verb(_p: &Path, _verb: &str) -> bool { false }
    pub fn has_drop_handler(_p: &Path) -> bool { false }

    /// One program that puts a picture on the background, with its arguments.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WallpaperCommand {
        pub program: String,
        pub args: Vec<String>,
    }

    /// The desktops the session names, lower case, each once, in the order they are named: `XDG_CURRENT_DESKTOP` is a
    /// colon-separated list ("ubuntu:GNOME"), `XDG_SESSION_DESKTOP` and `DESKTOP_SESSION` name one each ("plasma", "xfce").
    /// A full path in `DESKTOP_SESSION` ("/usr/share/xsessions/plasma") gives its last part. Pure.
    pub fn desktop_names(current: Option<&str>, session: Option<&str>, desktop_session: Option<&str>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for text in [current, session, desktop_session].into_iter().flatten() {
            for name in text.split([':', ';']) {
                let name = name.rsplit('/').next().unwrap_or(name).trim().to_lowercase();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    /// `path` as a `file://` URI, the form the GSettings schemas take: everything outside the unreserved characters is
    /// percent-encoded (`%20` for a space, the UTF-8 bytes of a Turkish letter), so a picture whose name has spaces or non-ASCII
    /// letters still reaches the desktop. Pure.
    pub fn file_uri(path: &Path) -> String {
        let mut out = String::from("file://");
        for &b in path.as_os_str().as_encoded_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    /// The programs to run to put `path` on the background, in order: the desktop's own tool, else a generic X11 one. `has` says
    /// whether a program is in $PATH. Empty when nothing here can do it. Pure: nothing runs.
    pub fn wallpaper_commands(path: &Path, desktops: &[String], has: &dyn Fn(&str) -> bool) -> Vec<WallpaperCommand> {
        let plain = path.display().to_string();
        let uri = file_uri(path);
        let named = |names: &[&str]| desktops.iter().any(|d| names.contains(&d.as_str()));
        let cmd = |program: &str, args: &[&str]| WallpaperCommand {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        };
        let mut out: Vec<WallpaperCommand> = Vec::new();
        if named(&["gnome", "ubuntu", "unity", "budgie", "pantheon", "pop"]) && has("gsettings") {
            // both the light and the dark picture: without the second, a desktop in dark mode keeps its old one
            out.push(cmd("gsettings", &["set", "org.gnome.desktop.background", "picture-uri", &uri]));
            out.push(cmd("gsettings", &["set", "org.gnome.desktop.background", "picture-uri-dark", &uri]));
        } else if named(&["cinnamon"]) && has("gsettings") {
            out.push(cmd("gsettings", &["set", "org.cinnamon.desktop.background", "picture-uri", &uri]));
        } else if named(&["mate"]) && has("gsettings") {
            out.push(cmd("gsettings", &["set", "org.mate.background", "picture-filename", &plain]));
        } else if named(&["kde", "plasma"]) && has("qdbus") {
            // each desktop's background is its own plasma item: a script asks every one for its configuration.
            // The URI is percent-encoded, so no quote of the user's file name can end the script's string.
            let script = format!(
                concat!(
                    "var ds = desktops(); ",
                    "for (i = 0; i < ds.length; i++) {{ ",
                    "d = ds[i]; d.wallpaperPlugin = \"org.kde.image\"; ",
                    "d.currentConfigGroup = Array(\"Wallpaper\", \"org.kde.image\", \"General\"); ",
                    "d.writeConfig(\"Image\", \"{}\"); }}"
                ),
                uri
            );
            out.push(cmd("qdbus", &["org.kde.plasmashell", "/PlasmaShell", "org.kde.PlasmaShell.evaluateScript", &script]));
        } else if named(&["xfce", "xfce5"]) && has("xfconf-query") {
            out.push(cmd("xfconf-query", &["-c", "xfce4-desktop", "-p", "/backdrop/screen0/monitor0/workspace0/last-image", "-s", &plain]));
        } else if named(&["sway"]) && has("swaymsg") {
            out.push(cmd("swaymsg", &["output", "*", "bg", &plain, "fill"]));
        } else if named(&["hyprland"]) && has("hyprctl") {
            out.push(cmd("hyprctl", &["hyprpaper", "wallpaper", &format!(",{plain}")]));
        } else if named(&["lxde", "lxqt"]) && has("pcmanfm") {
            out.push(cmd("pcmanfm", &["--set-wallpaper", &plain]));
        }
        if out.is_empty() {
            // a desktop with no tool of its own (or an unknown one): the X11 tools that set the root picture
            if has("feh") {
                out.push(cmd("feh", &["--bg-fill", &plain]));
            } else if has("hsetroot") {
                out.push(cmd("hsetroot", &["-fill", &plain]));
            } else if has("xwallpaper") {
                out.push(cmd("xwallpaper", &["--zoom", &plain]));
            }
        }
        out
    }

    /// Puts `path` on the background with the first tool that works ([`wallpaper_commands`]). The picture must be a file of its
    /// own: a picture inside an archive is extracted by the app before this is called.
    pub fn set_wallpaper(path: &Path) -> anyhow::Result<()> {
        if !path.is_file() {
            anyhow::bail!("the picture {} is not a file", path.display());
        }
        let desktops = desktop_names(
            std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
            std::env::var("XDG_SESSION_DESKTOP").ok().as_deref(),
            std::env::var("DESKTOP_SESSION").ok().as_deref(),
        );
        let commands = wallpaper_commands(path, &desktops, &crate::on_path);
        if commands.is_empty() {
            anyhow::bail!(
                "no program here sets the wallpaper (desktop: {})",
                if desktops.is_empty() { "unknown".to_string() } else { desktops.join(", ") }
            );
        }
        // every command is tried (GNOME's dark picture may not exist on an old desktop) and one that worked is enough;
        // the first error is kept for when none did
        let mut first_error: Option<anyhow::Error> = None;
        let mut worked = false;
        for c in &commands {
            match std::process::Command::new(&c.program).args(&c.args).status() {
                Ok(s) if s.success() => worked = true,
                Ok(s) => {
                    first_error.get_or_insert(anyhow::anyhow!("{} exited with {s}", c.program));
                }
                Err(e) => {
                    first_error.get_or_insert(anyhow::anyhow!("{}: {e}", c.program));
                }
            };
        }
        if worked { Ok(()) } else { Err(first_error.unwrap_or_else(|| anyhow::anyhow!("the wallpaper was not set"))) }
    }

    /// Installs a font for this user, as Windows' "Install" does without administrator rights: a copy in the user's font folder
    /// (`$XDG_DATA_HOME/fonts`, else `~/.local/share/fonts`), where fontconfig looks, and the font cache built again so programs
    /// started from now on see it. A font of that name already there is kept. The menu entry used to end in "not implemented".
    pub fn install_font_for_user(path: &Path) -> anyhow::Result<PathBuf> {
        let dir = dirs::font_dir().ok_or_else(|| anyhow::anyhow!("no font folder for this user"))?;
        let dest = install_font_into(path, &dir)?;
        // (without fc-cache the font is found at the next cache refresh; nothing is lost when the program is missing)
        match std::process::Command::new("fc-cache").arg(&dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status() {
            Ok(s) if !s.success() => log::warn!("fc-cache {}: {s}", dir.display()),
            Err(e) => log::warn!("fc-cache: {e}"),
            Ok(_) => {}
        }
        Ok(dest)
    }

    /// Copies the font file into `dir` under its own name, unless a file of that name is there; the path it has there.
    fn install_font_into(path: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
        let name = path.file_name().ok_or_else(|| anyhow::anyhow!("{}: no file name", path.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("{}: {e}", dir.display()))?;
        let dest = dir.join(name);
        // (create_new: an existing font, or a link someone left at that name, is never written through)
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(mut out) => {
                let copied = std::fs::File::open(path).and_then(|mut src| std::io::copy(&mut src, &mut out));
                if let Err(e) = copied {
                    drop(out);
                    let _ = std::fs::remove_file(&dest);
                    return Err(anyhow::anyhow!("{}: {e}", path.display()));
                }
                Ok(dest)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(dest),
            Err(e) => Err(anyhow::anyhow!("{}: {e}", dest.display())),
        }
    }

    #[cfg(test)]
    mod font_tests {
        use super::*;

        #[test]
        fn a_font_is_copied_once_and_an_existing_one_is_kept() {
            let tmp = std::env::temp_dir().join(format!("rf-font-test-{}", std::process::id()));
            let src_dir = tmp.join("src");
            let fonts = tmp.join("fonts");
            std::fs::create_dir_all(&src_dir).unwrap();
            let font = src_dir.join("Some Font.ttf");
            std::fs::write(&font, b"first").unwrap();
            install_font_into(&font, &fonts).unwrap();
            assert_eq!(std::fs::read(fonts.join("Some Font.ttf")).unwrap(), b"first");
            // a second install of another file with that name leaves the installed one alone
            std::fs::write(&font, b"second").unwrap();
            install_font_into(&font, &fonts).unwrap();
            assert_eq!(std::fs::read(fonts.join("Some Font.ttf")).unwrap(), b"first");
            // a font that cannot be read leaves no empty file behind
            assert!(install_font_into(&src_dir.join("missing.otf"), &fonts).is_err());
            assert!(!fonts.join("missing.otf").exists());
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    #[cfg(test)]
    mod wallpaper_tests {
        use super::*;

        fn tools(names: &'static [&'static str]) -> impl Fn(&str) -> bool {
            move |p| names.contains(&p)
        }

        fn argv(c: &WallpaperCommand) -> Vec<&str> {
            c.args.iter().map(String::as_str).collect()
        }

        #[test]
        fn the_session_names_its_desktops_once_each_in_order() {
            assert_eq!(desktop_names(Some("ubuntu:GNOME"), Some("ubuntu"), None), ["ubuntu", "gnome"]);
            assert_eq!(desktop_names(None, None, Some("/usr/share/xsessions/plasma")), ["plasma"]);
            assert_eq!(desktop_names(Some("KDE"), None, Some("plasma")), ["kde", "plasma"]);
            assert!(desktop_names(None, None, None).is_empty());
        }

        #[test]
        fn a_file_uri_encodes_what_a_shell_would_not_take() {
            assert_eq!(file_uri(Path::new("/home/ali/Pictures/cat.jpg")), "file:///home/ali/Pictures/cat.jpg");
            assert_eq!(file_uri(Path::new("/home/ali/My Pictures/cat 1.jpg")), "file:///home/ali/My%20Pictures/cat%201.jpg");
            assert_eq!(file_uri(Path::new("/tmp/göl.jpg")), "file:///tmp/g%C3%B6l.jpg");
        }

        #[test]
        fn gnome_takes_the_picture_for_both_modes() {
            let cmds = wallpaper_commands(Path::new("/tmp/a.png"), &["gnome".into()], &tools(&["gsettings"]));
            assert_eq!(cmds.len(), 2);
            assert_eq!(cmds[0].program, "gsettings");
            assert_eq!(argv(&cmds[0])[..3], ["set", "org.gnome.desktop.background", "picture-uri"]);
            assert_eq!(argv(&cmds[0])[3], "file:///tmp/a.png");
            assert_eq!(argv(&cmds[1])[2], "picture-uri-dark");
        }

        #[test]
        fn kde_gets_a_script_that_sets_every_desktops_picture() {
            let cmds = wallpaper_commands(Path::new("/tmp/a b.png"), &["kde".into()], &tools(&["qdbus"]));
            assert_eq!(cmds.len(), 1);
            assert_eq!(cmds[0].program, "qdbus");
            let script = cmds[0].args.last().unwrap();
            assert!(script.contains("org.kde.image") && script.contains("file:///tmp/a%20b.png"), "{script}");
        }

        #[test]
        fn the_desktops_own_tool_wins_and_a_missing_one_falls_back() {
            let p = Path::new("/tmp/a.png");
            let own = wallpaper_commands(p, &["sway".into()], &tools(&["swaymsg", "feh"]));
            assert_eq!(own.len(), 1);
            assert_eq!(own[0].program, "swaymsg");
            assert_eq!(argv(&own[0])[..3], ["output", "*", "bg"]);
            let fallback = wallpaper_commands(p, &["sway".into()], &tools(&["feh"]));
            assert_eq!(fallback[0].program, "feh");
        }

        #[test]
        fn the_generic_x11_tools_are_tried_in_order() {
            let p = Path::new("/tmp/a.png");
            assert_eq!(wallpaper_commands(p, &[], &tools(&["hsetroot", "feh"]))[0].program, "feh");
            assert_eq!(wallpaper_commands(p, &[], &tools(&["hsetroot"]))[0].program, "hsetroot");
            assert_eq!(wallpaper_commands(p, &[], &tools(&["xwallpaper"]))[0].program, "xwallpaper");
            assert!(wallpaper_commands(p, &[], &tools(&[])).is_empty());
            assert!(wallpaper_commands(p, &["unknown-desktop".into()], &tools(&[])).is_empty());
        }
    }

    pub fn is_inf(_p: &Path) -> bool { false }
}

pub mod fileinfo {
    use std::path::Path;

    pub const ARCHIVE: u32 = 0x20;
    pub const NOT_INDEXED: u32 = 0x2000;
    pub const COMPRESSED: u32 = 0x800;
    pub const ENCRYPTED: u32 = 0x4000;

    #[derive(Debug, Clone, Default)]
    pub struct Info {
        pub is_dir: bool,
        pub size: u64,
        pub size_on_disk: Option<u64>,
        pub created_ms: i64,
        pub modified_ms: i64,
        pub accessed_ms: i64,
        pub attrs: u32,
        pub opens_with: Option<String>,
        pub type_name: Option<String>,
    }

    pub fn info(path: &Path) -> std::io::Result<Info> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        let is_dir = meta.is_dir();
        Ok(Info {
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            // (st_blocks counts 512-byte units whatever the file system's block size: what the file really holds, less for a
            // sparse file)
            size_on_disk: (!is_dir).then(|| meta.blocks().saturating_mul(512)),
            // The three times were left at 0 and Properties showed them empty. The creation time comes from statx and is not
            // kept by every file system (then 0, and Properties leaves the row out).
            created_ms: ms(meta.created()),
            modified_ms: ms(meta.modified()),
            accessed_ms: ms(meta.accessed()),
            ..Default::default()
        })
    }

    /// Milliseconds since 1970 (negative before it), 0 for a time the file system does not keep.
    fn ms(t: std::io::Result<std::time::SystemTime>) -> i64 {
        // (a time too far off for i64 milliseconds, which a FUSE file system can report, is no time)
        match t {
            Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
                Ok(d) => i64::try_from(d.as_millis()).unwrap_or(0),
                Err(e) => i64::try_from(e.duration().as_millis()).map_or(0, |v| -v),
            },
            Err(_) => 0,
        }
    }
    pub fn size_on_disk(_path: &Path) -> Option<u64> { None }
    pub fn opens_with(_path: &Path) -> Option<String> { None }
    pub fn type_name(_path: &Path) -> Option<String> { None }
    pub fn zone_blocked(_path: &Path) -> bool { false }
    pub fn streams(_path: &Path) -> Vec<(String, u64)> { Vec::new() }
    pub fn mark_downloaded(_path: &Path, _from: &str) -> std::io::Result<()> { Ok(()) }
    pub fn unblock(_path: &Path) -> std::io::Result<()> { Ok(()) }
    pub fn set_flags(_path: &Path, _readonly: Option<bool>, _hidden: Option<bool>) -> std::io::Result<()> { Ok(()) }
    pub fn set_attrs(_path: &Path, _set: u32, _clear: u32) -> std::io::Result<()> { Ok(()) }
    pub fn set_attrs_tree(_dir: &Path, _set: u32, _clear: u32, _cancel: &dyn Fn() -> bool) -> std::io::Result<usize> { Ok(0) }
    pub fn set_compressed(_path: &Path, _on: bool) -> std::io::Result<()> { Ok(()) }
    pub fn set_encrypted(_path: &Path, _on: bool) -> std::io::Result<()> { Ok(()) }
    pub fn volume_caps(_path: &Path) -> (bool, bool) { (false, false) }
    pub fn share_of(_dir: &Path) -> Option<String> { None }
    pub fn keeping_access_time<T>(_path: &Path, read: impl FnOnce() -> T) -> T { read() }
    pub fn info_for_totals(path: &Path) -> std::io::Result<Info> { info(path) }
}

pub mod fileops {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Transfer { Copy, Move }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Held { Delete, Move }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum NoRoom { Retry, Anyway, Cancel }

    #[derive(Debug)]
    pub struct InUse;
    impl std::fmt::Display for InUse {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("file is in use")
        }
    }
    impl std::error::Error for InUse {}

    #[derive(Default)]
    pub struct ByteProgress {
        done: AtomicU64,
        total: AtomicU64,
    }

    impl ByteProgress {
        pub fn set(&self, done: u64, total: u64) {
            // total first: a reader that sees the new `done` never pairs it with an older, smaller total
            self.total.store(total, Ordering::Relaxed);
            self.done.store(done.min(total), Ordering::Relaxed);
        }
        pub fn get(&self) -> (u64, u64) {
            let done = self.done.load(Ordering::Relaxed);
            let total = self.total.load(Ordering::Relaxed);
            (done.min(total), total)
        }
    }

    pub struct Tracker {
        pub bytes: Arc<ByteProgress>,
        pub on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>,
        pub cancel: Arc<AtomicBool>,
        pub results: Mutex<Vec<(PathBuf, PathBuf)>>,
        pub paused: Arc<AtomicBool>,
        pub limit: AtomicU64,
        pub verify: AtomicU8,
        pub ask: Option<Box<dyn Fn(&[crate::fastcopy::Conflict]) -> Option<Vec<crate::fastcopy::Resolve>> + Send + Sync>>,
        pub failures: Mutex<Vec<(i32, Option<PathBuf>)>>,
        pub in_use: Option<Box<dyn Fn(&[PathBuf], Held) -> bool + Send + Sync>>,
        pub no_room: Option<Box<dyn Fn(&Path, u64, u64) -> NoRoom + Send + Sync>>,
        pub retitle: Option<Box<dyn Fn(String) + Send + Sync>>,
    }

    impl Tracker {
        pub fn set_verify(&self, v: crate::fastcopy::Verify) {
            let n = match v {
                crate::fastcopy::Verify::Off => 0,
                crate::fastcopy::Verify::Quick => 1,
                crate::fastcopy::Verify::Full => 2,
            };
            self.verify.store(n, Ordering::Relaxed);
        }
        pub fn verify_mode(&self) -> crate::fastcopy::Verify {
            match self.verify.load(Ordering::Relaxed) {
                1 => crate::fastcopy::Verify::Quick,
                2 => crate::fastcopy::Verify::Full,
                _ => crate::fastcopy::Verify::Off,
            }
        }
        pub fn new(on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>, cancel: Arc<AtomicBool>) -> Self {
            Self {
                bytes: Arc::new(ByteProgress::default()),
                on_progress,
                cancel,
                results: Mutex::new(Vec::new()),
                paused: Arc::new(AtomicBool::new(false)),
                limit: AtomicU64::new(0),
                verify: AtomicU8::new(0),
                ask: None,
                failures: Mutex::new(Vec::new()),
                in_use: None,
                no_room: None,
                retitle: None,
            }
        }
    }

    pub fn set_dialog_owner(_hwnd: isize) {}
    pub fn shell_copy(_sources: &[PathBuf], _dest_dir: &Path, _flags: u32) -> anyhow::Result<()> {
        anyhow::bail!("not implemented on Linux yet")
    }
    fn quiet() -> Tracker { Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))) }
    pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<bool> {
        crate::ops::transfer(kind, sources, dest_dir, &quiet())
    }
    pub fn transfer_tracked(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        crate::ops::transfer(kind, sources, dest_dir, &tracker)
    }
    pub fn delete(paths: &[PathBuf], permanent: bool) -> anyhow::Result<bool> {
        crate::ops::delete_tracked(paths, permanent, &quiet())
    }
    pub fn delete_tracked(paths: &[PathBuf], permanent: bool, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        crate::ops::delete_tracked(paths, permanent, &tracker)
    }
    /// (Windows only: there a name such as `nul` is a device's; here it is a file like any other)
    pub fn device_named(_p: &Path) -> bool { false }
    /// Gives `path` the name `new_name` in its own folder, as Windows' rename does without a shell window: an item that already
    /// has the name is not replaced (the app asks before; on Linux a change of case only is another name), and a name that would
    /// put the item into another folder is refused. Renaming in a folder, Undo of a rename and the desktop's rename all come here.
    pub fn rename(path: &Path, new_name: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(
            !new_name.is_empty() && new_name != "." && new_name != ".." && !new_name.contains(['/', '\0']),
            "invalid name: {new_name:?}"
        );
        let to = path.with_file_name(new_name);
        match rename_no_replace(path, &to) {
            Ok(()) => {}
            // a file system without RENAME_NOREPLACE (some FUSE ones): the plain rename, when nothing has that name yet
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => {
                if std::fs::symlink_metadata(&to).is_ok() {
                    return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
                }
                std::fs::rename(path, &to)?;
            }
            // FAT and exFAT (USB sticks) take a.txt and A.txt for the same name: a change of case only finds "itself" there, and
            // goes through a passing name
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && same_file(path, &to) => {
                let passing = unique_name(path.parent().unwrap_or(Path::new(".")), &format!(".rf-rename-{}", std::process::id()), "");
                std::fs::rename(path, &passing)?;
                if let Err(e) = std::fs::rename(&passing, &to) {
                    let _ = std::fs::rename(&passing, path);
                    return Err(e.into());
                }
            }
            Err(e) => return Err(e.into()),
        }
        Ok(true)
    }
    /// Whether two paths name the very same item (the same device and inode).
    fn same_file(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let src = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "source path contains NUL byte"))?;
        let dst = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "destination path contains NUL byte"))?;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                dst.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    pub fn unique_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
        let base = if ext.is_empty() { stem.to_string() } else { format!("{stem}.{ext}") };
        let first = dir.join(&base);
        if !first.exists() { return first; }
        for n in 2..=9999 {
            let name = if ext.is_empty() { format!("{stem} ({n})") } else { format!("{stem} ({n}).{ext}") };
            let p = dir.join(name);
            if !p.exists() { return p; }
        }
        first
    }
    pub fn new_folder(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
        let p = unique_name(dir, name, "");
        std::fs::create_dir(&p)?;
        Ok(p)
    }
    pub fn new_folder_in_shell(_parsing: &str, _name: &str) -> anyhow::Result<bool> {
        anyhow::bail!("shell folders are not implemented on Linux yet")
    }
    pub fn new_text_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        let p = unique_name(dir, stem, ext);
        std::fs::write(&p, b"")?;
        Ok(p)
    }

    #[cfg(test)]
    mod tests {
        use super::{ByteProgress, rename};

        fn folder(tag: &str) -> std::path::PathBuf {
            let d = std::env::temp_dir().join(format!("rf-rename-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn a_file_and_a_folder_take_the_new_name_in_their_own_folder() {
            let d = folder("plain");
            std::fs::write(d.join("a.txt"), b"x").unwrap();
            std::fs::create_dir(d.join("sub")).unwrap();
            assert!(rename(&d.join("a.txt"), "b.txt").unwrap());
            assert!(rename(&d.join("sub"), "Sub 2").unwrap());
            assert!(!d.join("a.txt").exists() && std::fs::read(d.join("b.txt")).unwrap() == b"x");
            assert!(d.join("Sub 2").is_dir());
            // a change of case only is another name on Linux
            assert!(rename(&d.join("b.txt"), "B.txt").unwrap());
            assert!(d.join("B.txt").exists());
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn an_item_with_the_new_name_is_not_replaced() {
            let d = folder("clash");
            std::fs::write(d.join("a.txt"), b"a").unwrap();
            std::fs::write(d.join("b.txt"), b"b").unwrap();
            let e = rename(&d.join("a.txt"), "b.txt").unwrap_err();
            assert_eq!(e.downcast_ref::<std::io::Error>().map(|e| e.kind()), Some(std::io::ErrorKind::AlreadyExists));
            assert_eq!(std::fs::read(d.join("b.txt")).unwrap(), b"b");
            assert!(d.join("a.txt").exists());
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn a_name_that_leads_into_another_folder_is_refused() {
            let d = folder("bad");
            std::fs::write(d.join("a.txt"), b"a").unwrap();
            std::fs::create_dir(d.join("sub")).unwrap();
            for bad in ["", ".", "..", "sub/a.txt", "../a.txt", "a\0b"] {
                assert!(rename(&d.join("a.txt"), bad).is_err(), "{bad:?}");
            }
            assert!(d.join("a.txt").exists() && !d.join("sub/a.txt").exists());
            std::fs::remove_dir_all(&d).unwrap();
        }

        /// The interface reads the counters while the copy thread writes them. A `done` read
        /// beside an older, smaller `total` must not read as past the end, or the bar shows the
        /// whole of it while the copy still runs (issue 1408). The Windows tracker clamps the same way.
        #[test]
        fn done_never_reads_past_the_total() {
            let p = ByteProgress::default();
            p.set(150, 100);
            assert_eq!(p.get(), (100, 100));
            p.set(40, 100);
            assert_eq!(p.get(), (40, 100));
        }
    }
}

pub mod foldersize {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io::Read;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    pub use crate::hash::Cancelled;
    pub const PERSIST_LIMIT: usize = 20_000;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct FolderSize {
        pub bytes: u64,
        pub files: u64,
        pub dirs: u64,
        pub allocated: Option<u64>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SizeState {
        Partial(u64),
        Provisional(FolderSize),
        Done(FolderSize),
    }

    /// Everything under one folder, counted without following links: a symbolic link is neither
    /// counted nor entered (Windows leaves its reparse points out the same way), an unreadable
    /// sub-folder is skipped silently. `stop` is asked before every entry, `progress` gets the
    /// running totals once a folder has been listed.
    fn walk(root: &Path, stop: &dyn Fn() -> bool, progress: &mut dyn FnMut(&FolderSize)) -> FolderSize {
        use std::os::unix::fs::MetadataExt as _;
        let (mut bytes, mut files, mut dirs) = (0u64, 0u64, 0u64);
        let (mut allocated, mut any_alloc) = (0u64, false);
        let mut todo = vec![root.to_path_buf()];
        while let Some(dir) = todo.pop() {
            if stop() {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                if stop() {
                    break;
                }
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_dir() {
                    dirs += 1;
                    todo.push(entry.path());
                } else if kind.is_file() {
                    let Ok(md) = entry.metadata() else { continue };
                    bytes = bytes.saturating_add(md.len());
                    files += 1;
                    allocated = allocated.saturating_add(md.blocks().saturating_mul(512));
                    any_alloc = true;
                }
            }
            progress(&FolderSize { bytes, files, dirs, allocated: any_alloc.then_some(allocated) });
        }
        FolderSize { bytes, files, dirs, allocated: any_alloc.then_some(allocated) }
    }

    #[derive(Default)]
    struct Slot {
        bytes: AtomicU64,
        files: AtomicU64,
        dirs: AtomicU64,
        allocated: AtomicU64,
        any_alloc: AtomicBool,
        done: AtomicBool,
        /// A value remembered from an earlier run: shown until the fresh one ends.
        seed: Option<FolderSize>,
    }

    impl Slot {
        fn snapshot(&self) -> FolderSize {
            FolderSize {
                bytes: self.bytes.load(Ordering::Relaxed),
                files: self.files.load(Ordering::Relaxed),
                dirs: self.dirs.load(Ordering::Relaxed),
                allocated: self.any_alloc.load(Ordering::Relaxed).then(|| self.allocated.load(Ordering::Relaxed)),
            }
        }

        fn fill(&self, s: FolderSize) {
            self.bytes.store(s.bytes, Ordering::Relaxed);
            self.files.store(s.files, Ordering::Relaxed);
            self.dirs.store(s.dirs, Ordering::Relaxed);
            if let Some(a) = s.allocated {
                self.allocated.store(a, Ordering::Relaxed);
                self.any_alloc.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Sizes of several folders, measured together by a few threads. Each folder finishes on its
    /// own; a folder already measured and unchanged comes from [`shared_cache`].
    pub struct SizeBatch {
        slots: Vec<Slot>,
        roots: Vec<PathBuf>,
        next: AtomicUsize,
        stop: AtomicBool,
    }

    impl SizeBatch {
        /// Starts at once and returns immediately: nothing touches the disk on the calling thread.
        pub fn start(dirs: Vec<PathBuf>) -> Arc<Self> {
            let b = Arc::new(SizeBatch {
                slots: dirs.iter().map(|d| Slot { seed: shared_cache().provisional(d), ..Default::default() }).collect(),
                roots: dirs,
                next: AtomicUsize::new(0),
                stop: AtomicBool::new(false),
            });
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(4).min(b.roots.len().max(1));
            for _ in 0..workers {
                let b = b.clone();
                let _ = std::thread::Builder::new().name("rf-foldersize".into()).spawn(move || {
                    loop {
                        let i = b.next.fetch_add(1, Ordering::Relaxed);
                        let Some(root) = b.roots.get(i) else { break };
                        let slot = &b.slots[i];
                        let stop = || b.stop.load(Ordering::Relaxed);
                        slot.fill(walk(root, &stop, &mut |_| {}));
                        slot.done.store(true, Ordering::Release);
                    }
                });
            }
            b
        }

        pub fn len(&self) -> usize {
            self.slots.len()
        }

        pub fn is_empty(&self) -> bool {
            self.slots.is_empty()
        }

        pub fn state(&self, i: usize) -> SizeState {
            let s = &self.slots[i];
            if s.done.load(Ordering::Acquire) {
                SizeState::Done(s.snapshot())
            } else if let Some(seed) = s.seed {
                SizeState::Provisional(seed)
            } else {
                SizeState::Partial(s.bytes.load(Ordering::Relaxed))
            }
        }

        /// Running totals (final once [`finished`](Self::finished)).
        pub fn totals(&self, i: usize) -> FolderSize {
            self.slots[i].snapshot()
        }

        pub fn finished(&self) -> bool {
            self.slots.iter().all(|s| s.done.load(Ordering::Acquire))
        }

        /// Stops all walks soon; a stopped result is not put in the cache.
        pub fn cancel(&self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Totals for everything under `dir` (blocking: call it off the UI thread). `on_progress` gets
    /// the running totals about every 100 ms, `cancel` is asked at the same pace; on cancel the
    /// error downcasts to [`Cancelled`].
    pub fn folder_size(dir: &Path, cancel: &dyn Fn() -> bool, on_progress: &mut dyn FnMut(&FolderSize)) -> anyhow::Result<FolderSize> {
        anyhow::ensure!(dir.is_dir(), rf_core::tr::tr("Klasör bulunamadı: {path}").replace("{path}", &dir.display().to_string()));
        let mut since = Instant::now();
        let size = walk(dir, cancel, &mut |s| {
            if since.elapsed() >= Duration::from_millis(100) {
                since = Instant::now();
                on_progress(s);
            }
        });
        anyhow::ensure!(!cancel(), Cancelled);
        on_progress(&size);
        Ok(size)
    }

    struct CacheEntry {
        size: FolderSize,
        seq: u64,
        /// Read from the cache file, not measured in this run: good for showing, not for trusting.
        provisional: bool,
    }

    #[derive(Default)]
    struct Inner {
        map: HashMap<PathBuf, CacheEntry>,
        seq: u64,
    }

    /// Folder sizes shared by the Size column, the preview pane and Properties. Sizes keep
    /// least-recently inserted first out; a value read from the file is provisional until the
    /// folder is measured again.
    pub struct FolderSizeCache {
        capacity: usize,
        inner: Mutex<Inner>,
    }

    impl FolderSizeCache {
        pub fn new(capacity: usize) -> Self {
            Self { capacity: capacity.max(1), inner: Mutex::new(Inner::default()) }
        }

        fn trim(g: &mut Inner, capacity: usize) {
            while g.map.len() > capacity {
                let Some(oldest) = g.map.iter().min_by_key(|(_, e)| e.seq).map(|(k, _)| k.clone()) else { break };
                g.map.remove(&oldest);
            }
        }

        pub fn get(&self, dir: &Path) -> Option<FolderSize> {
            let g = self.inner.lock().ok()?;
            g.map.get(dir).filter(|e| !e.provisional).map(|e| e.size)
        }

        pub fn provisional(&self, dir: &Path) -> Option<FolderSize> {
            let g = self.inner.lock().ok()?;
            g.map.get(dir).filter(|e| e.provisional).map(|e| e.size)
        }

        pub fn insert(&self, dir: &Path, size: FolderSize) {
            let Ok(mut g) = self.inner.lock() else { return };
            g.seq += 1;
            let seq = g.seq;
            g.map.insert(dir.to_path_buf(), CacheEntry { size, seq, provisional: false });
            Self::trim(&mut g, self.capacity);
        }

        pub fn invalidate(&self, dir: &Path) {
            if let Ok(mut g) = self.inner.lock() {
                g.map.remove(dir);
            }
        }

        /// Forgets `dir` and every folder above it (a change inside one moves all their sizes), not the ones beside them.
        pub fn invalidate_up(&self, dir: &Path) {
            let Ok(mut g) = self.inner.lock() else { return };
            for a in dir.ancestors() {
                g.map.remove(a);
            }
        }

        pub fn clear(&self) {
            if let Ok(mut g) = self.inner.lock() {
                g.map.clear();
            }
        }

        pub fn get_or_compute(&self, dir: &Path, cancel: &dyn Fn() -> bool, on_progress: &mut dyn FnMut(&FolderSize)) -> anyhow::Result<FolderSize> {
            if let Some(size) = self.get(dir) {
                return Ok(size);
            }
            let size = folder_size(dir, cancel, on_progress)?;
            self.insert(dir, size);
            Ok(size)
        }

        pub fn save_to(&self, path: &Path, limit: usize) -> std::io::Result<()> {
            let entries: Vec<(PathBuf, FolderSize)> = {
                let Ok(g) = self.inner.lock() else { return Ok(()) };
                let mut entries: Vec<(&PathBuf, &CacheEntry)> = g.map.iter().collect();
                entries.sort_by_key(|(_, e)| std::cmp::Reverse(e.seq));
                entries.into_iter().take(limit).map(|(p, e)| (p.clone(), e.size)).collect()
            };
            let mut out = Vec::new();
            out.extend_from_slice(b"RFFS1");
            out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            for (p, s) in entries {
                out.extend_from_slice(&s.bytes.to_le_bytes());
                out.extend_from_slice(&s.files.to_le_bytes());
                out.extend_from_slice(&s.dirs.to_le_bytes());
                out.extend_from_slice(&s.allocated.unwrap_or(u64::MAX).to_le_bytes());
                let p = p.as_os_str().as_bytes();
                out.extend_from_slice(&(p.len() as u32).to_le_bytes());
                out.extend_from_slice(p);
            }
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(path, out)
        }

        pub fn load_from(&self, path: &Path) -> usize {
            let Ok(bytes) = std::fs::File::open(path).and_then(|mut f| {
                let mut b = Vec::new();
                f.read_to_end(&mut b).map(|_| b)
            }) else {
                return 0;
            };
            if bytes.get(..5) != Some(b"RFFS1") {
                return 0;
            }
            let mut at = 5;
            let mut take = |n: usize| -> Option<&[u8]> {
                let out = bytes.get(at..at + n)?;
                at += n;
                Some(out)
            };
            let Some(n) = take(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else { return 0 };
            let Ok(mut g) = self.inner.lock() else { return 0 };
            let mut loaded = 0;
            for _ in 0..n {
                let Some(num) = take(32) else { break };
                let word = |i: usize| u64::from_le_bytes(num[i * 8..i * 8 + 8].try_into().unwrap());
                let size = FolderSize {
                    bytes: word(0),
                    files: word(1),
                    dirs: word(2),
                    allocated: (word(3) != u64::MAX).then(|| word(3)),
                };
                let Some(len) = take(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else { break };
                let Some(p) = take(len as usize) else { break };
                let p = PathBuf::from(OsString::from_vec(p.to_vec()));
                g.seq += 1;
                let seq = g.seq;
                g.map.entry(p).and_modify(|e| {
                    if e.provisional {
                        e.size = size;
                        e.seq = seq;
                    }
                }).or_insert(CacheEntry { size, seq, provisional: true });
                loaded += 1;
            }
            Self::trim(&mut g, self.capacity);
            loaded
        }

        /// Writes the cache in the background (called when the app ends).
        pub fn persist(&'static self, path: PathBuf) {
            std::thread::spawn(move || {
                let _ = self.save_to(&path, PERSIST_LIMIT);
            });
        }
    }

    pub fn shared_cache() -> &'static FolderSizeCache {
        static CACHE: OnceLock<FolderSizeCache> = OnceLock::new();
        CACHE.get_or_init(|| FolderSizeCache::new(PERSIST_LIMIT))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn tree(tag: &str) -> PathBuf {
            let root = std::env::temp_dir().join(format!("rf-linux-fsize-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("a/b")).unwrap();
            std::fs::create_dir_all(root.join("empty")).unwrap();
            std::fs::write(root.join("x.bin"), vec![1u8; 1000]).unwrap();
            std::fs::write(root.join("a/y.bin"), vec![2u8; 5000]).unwrap();
            std::fs::write(root.join("a/b/z.bin"), vec![3u8; 70_000]).unwrap();
            root
        }

        #[test]
        fn sums_a_tree_and_counts_its_folders() {
            let root = tree("sum");
            let s = folder_size(&root, &|| false, &mut |_| {}).unwrap();
            assert_eq!((s.bytes, s.files, s.dirs), (76_000, 3, 3));
            // Issue 3919: a compressed filesystem reports fewer allocated bytes than the
            // files hold. Compare with the blocks the files themselves report.
            use std::os::unix::fs::MetadataExt as _;
            let blocks: u64 = ["x.bin", "a/y.bin", "a/b/z.bin"]
                .iter()
                .map(|rel| std::fs::metadata(root.join(rel)).unwrap().blocks().saturating_mul(512))
                .sum();
            assert_eq!(s.allocated, Some(blocks), "block sizes: {s:?}");
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn cancel_and_missing() {
            let root = tree("cancel");
            let e = folder_size(&root, &|| true, &mut |_| {}).unwrap_err();
            assert!(e.downcast_ref::<Cancelled>().is_some(), "{e}");
            assert!(folder_size(Path::new("/definitely/not/here/rf"), &|| false, &mut |_| {}).is_err());
            std::fs::remove_dir_all(&root).unwrap();
        }

        fn wait(b: &SizeBatch) {
            let t = Instant::now();
            while !b.finished() {
                assert!(t.elapsed() < Duration::from_secs(10), "batch did not finish");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn a_batch_sizes_each_folder() {
            let (r1, r2) = (tree("batch1"), tree("batch2"));
            std::fs::write(r2.join("extra.bin"), vec![0u8; 24_000]).unwrap();
            let missing = PathBuf::from("/definitely/not/here/rf");
            let b = SizeBatch::start(vec![r1.clone(), r2.clone(), r1.join("empty"), missing]);
            wait(&b);
            let got = |i| match b.state(i) {
                SizeState::Done(s) => (s.bytes, s.files, s.dirs),
                s => panic!("{s:?}"),
            };
            assert_eq!(got(0), (76_000, 3, 3));
            assert_eq!(got(1), (100_000, 4, 3));
            assert_eq!(got(2), (0, 0, 0));
            assert_eq!(got(3), (0, 0, 0), "unreadable: empty, but finished");
            std::fs::remove_dir_all(&r1).unwrap();
            std::fs::remove_dir_all(&r2).unwrap();
        }

        #[test]
        fn the_cache_remembers_forgets_upwards_and_reads_back_provisional() {
            let root = tree("cache");
            let c = FolderSizeCache::new(10);
            let s = c.get_or_compute(&root, &|| false, &mut |_| {}).unwrap();
            assert_eq!(c.get(&root), Some(s));
            assert_eq!(c.provisional(&root), None);
            // a change deep inside forgets every folder above, not the ones beside
            let beside = root.join("empty");
            c.insert(&beside, FolderSize::default());
            c.invalidate_up(&root.join("a/b"));
            assert_eq!(c.get(&root), None);
            assert_eq!(c.get(&root.join("a")), None);
            assert_eq!(c.get(&beside), Some(FolderSize::default()));
            // what the file holds is shown, but measured again when asked for
            let file = root.join("foldersizes.bin");
            c.insert(&root, s);
            c.save_to(&file, 100).unwrap();
            let d = FolderSizeCache::new(10);
            assert!(d.load_from(&file) >= 1);
            assert_eq!(d.get(&root), None);
            assert_eq!(d.provisional(&root), Some(s));
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
}

pub mod git {
    use std::collections::HashMap;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    use anyhow::{Result, bail};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum FileState { Modified, Added, Deleted, Renamed, Untracked, Ignored, Conflicted }

    impl FileState {
        /// Priority when folding several descendants into one folder state.
        fn rank(self) -> u8 {
            match self {
                FileState::Conflicted => 4,
                FileState::Modified | FileState::Added | FileState::Deleted | FileState::Renamed => 3,
                FileState::Untracked => 2,
                FileState::Ignored => 1,
            }
        }

        pub fn label(self) -> &'static str {
            match self {
                Self::Modified => "M",
                Self::Added => "A",
                Self::Deleted => "D",
                Self::Renamed => "R",
                Self::Untracked => "?",
                Self::Ignored => "!",
                Self::Conflicted => "U",
            }
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct GitStatus {
        pub root: PathBuf,
        pub branch: String,
        pub ahead: u32,
        pub behind: u32,
        pub files: HashMap<PathBuf, FileState>,
        pub dirs: HashMap<PathBuf, FileState>,
    }

    impl GitStatus {
        /// Rebuilds `dirs` from `files`: a folder takes the strongest state of what is under it, ignored files not counting.
        pub fn reindex(&mut self) {
            let mut dirs: HashMap<PathBuf, FileState> = HashMap::new();
            for (p, &st) in &self.files {
                if st == FileState::Ignored {
                    continue;
                }
                let folded = match st {
                    FileState::Conflicted => FileState::Conflicted,
                    FileState::Untracked => FileState::Untracked,
                    _ => FileState::Modified,
                };
                for a in p.ancestors().skip(1) {
                    if a.as_os_str().is_empty() {
                        break;
                    }
                    dirs.entry(a.to_path_buf())
                        .and_modify(|cur| {
                            if folded.rank() > cur.rank() || (folded.rank() == cur.rank() && folded == FileState::Modified) {
                                *cur = folded;
                            }
                        })
                        .or_insert(folded);
                }
            }
            self.dirs = dirs;
        }

        pub fn is_clean(&self) -> bool { self.files.values().all(|&s| s == FileState::Ignored) }
    }

    /// Walks up from `dir` looking for a `.git` entry (directory, or file for worktrees and submodules).
    pub fn repo_root(dir: &Path) -> Option<PathBuf> {
        dir.ancestors().find(|a| a.join(".git").exists()).map(Path::to_path_buf)
    }

    // --------------------------------------------------------------------------------------------------------------
    // Running git
    // --------------------------------------------------------------------------------------------------------------

    /// A git command in `root`, without the file monitor or the untracked cache a repository may name, and with no
    /// terminal to ask a password on.
    fn git_base(root: &Path) -> std::io::Result<Command> {
        // (the program Settings > Developer > Git names, else `git` from the PATH; one that is not Git is not run)
        let program = crate::git_program::program();
        crate::git_program::check(&program)?;
        let mut c = Command::new(program);
        c.args(["-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false", "--no-optional-locks"])
            .args(["-c", "status.submoduleSummary=false", "-c", "submodule.recurse=false", "-c", "diff.ignoreSubmodules=all"])
            .current_dir(root)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_CONFIG")
            .stdin(Stdio::null());
        Ok(c)
    }

    fn output(c: &mut Command) -> std::io::Result<Output> { c.output() }

    fn spawn_err(e: std::io::Error) -> anyhow::Error { anyhow::Error::new(e).context("git could not be started") }

    /// [`git_base`] for reading while browsing: a partial clone is not fetched from, and no commit signature is checked
    /// (that would run the repository's gpg program).
    fn git_read(root: &Path) -> std::io::Result<Command> {
        let mut c = git_base(root)?;
        c.args(["-c", "log.showSignature=false", "-c", "protocol.allow=never"]);
        for p in ["file", "ssh", "git", "http", "https", "ext", "fd"] {
            c.args(["-c", &format!("protocol.{p}.allow=never")]);
        }
        c.env("GIT_NO_LAZY_FETCH", "1").env("GIT_ALLOW_PROTOCOL", "none");
        Ok(c)
    }

    /// The `-c` arguments that switch off the filters the repository itself defines. A clean / smudge / process filter
    /// is a program, and git runs it to compare files: a downloaded project could start anything just by being browsed.
    /// The user's own filters (the global ones, such as Git LFS) stay.
    fn repo_filter_args(root: &Path) -> Result<Vec<String>> {
        let scoped = git_base(root).map_err(spawn_err)?.args(["config", "--list", "-z", "--name-only", "--show-scope"]).output().map_err(spawn_err)?;
        let (out, scoped) = if scoped.status.success() {
            (scoped, true)
        } else {
            // git before 2.26 has no --show-scope
            (git_base(root).map_err(spawn_err)?.args(["config", "--list", "-z", "--name-only"]).output().map_err(spawn_err)?, false)
        };
        if !out.status.success() {
            // not a repository (yet): there is nothing of the repository's to switch off
            return Ok(Vec::new());
        }
        if out.stdout.last() != Some(&0) {
            bail!("git config output was incomplete");
        }
        let mut fields: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
        fields.pop();
        if scoped && fields.len() % 2 != 0 {
            bail!("git config output was not understood");
        }
        let entries: Vec<(bool, &[u8])> = if scoped {
            fields.chunks_exact(2).map(|e| (!matches!(e[0], b"system" | b"global" | b"command"), e[1])).collect()
        } else {
            fields.into_iter().map(|k| (true, k)).collect()
        };
        let mut names = std::collections::BTreeSet::new();
        for (repo, key) in entries {
            if !repo {
                continue;
            }
            let Some(rest) = key.strip_prefix(b"filter.") else { continue };
            let Some(dot) = rest.iter().rposition(|&b| b == b'.') else { continue };
            let name = &rest[..dot];
            if !name.iter().all(|b| b.is_ascii_alphanumeric() || b"-_. ".contains(b)) {
                bail!("a filter in the repository settings cannot be switched off safely: {}", String::from_utf8_lossy(name));
            }
            names.insert(String::from_utf8_lossy(name).into_owned());
        }
        let mut args = Vec::new();
        for n in names {
            for s in ["clean=", "smudge=", "process=", "required=false"] {
                args.push("-c".to_string());
                args.push(format!("filter.{n}.{s}"));
            }
        }
        Ok(args)
    }

    fn git_cmd(root: &Path) -> Result<Command> {
        let mut c = git_base(root).map_err(spawn_err)?;
        c.args(repo_filter_args(root)?);
        Ok(c)
    }

    fn run_git(root: &Path, args: &[&str]) -> Result<Output> {
        let mut c = git_base(root).map_err(spawn_err)?;
        c.args(args);
        output(&mut c).map_err(spawn_err)
    }

    fn text_of(out: Output, what: &str) -> Result<String> {
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { err.into_owned() };
            bail!("{what}: {}", err.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn git_text(root: &Path, args: &[&str], what: &str) -> Result<String> { text_of(run_git(root, args)?, what) }

    // --------------------------------------------------------------------------------------------------------------
    // Status
    // --------------------------------------------------------------------------------------------------------------

    const STATUS: [&str; 7] =
        ["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=normal", "--ignored=matching", "--ignore-submodules=dirty"];

    pub fn status(repo_root: &Path) -> Result<GitStatus> {
        let overrides = repo_filter_args(repo_root)?;
        let mut c = git_read(repo_root).map_err(spawn_err)?;
        c.args(overrides).args(STATUS);
        let out = output(&mut c).map_err(spawn_err)?;
        if !out.status.success() {
            bail!("git status failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(parse_porcelain_v2(repo_root, &out.stdout))
    }

    fn map_xy(kind: char, x: char, y: char) -> FileState {
        if kind == '2' {
            FileState::Renamed
        } else if x == 'D' || y == 'D' {
            FileState::Deleted
        } else if x == 'A' || y == 'A' {
            FileState::Added
        } else {
            FileState::Modified
        }
    }

    /// Parses `git status --porcelain=v2 --branch -z`. Tolerant: unknown or malformed records are skipped.
    pub fn parse_porcelain_v2(root: &Path, raw: &[u8]) -> GitStatus {
        let text = String::from_utf8_lossy(raw);
        let mut st = GitStatus { root: root.to_path_buf(), ..Default::default() };
        let mut oid = String::new();
        let mut recs = text.split('\0');
        while let Some(rec) = recs.next() {
            if rec.is_empty() {
                continue;
            }
            if let Some(h) = rec.strip_prefix("# ") {
                if let Some(v) = h.strip_prefix("branch.oid ") {
                    oid = v.to_string();
                } else if let Some(v) = h.strip_prefix("branch.head ") {
                    st.branch = v.to_string();
                } else if let Some(v) = h.strip_prefix("branch.ab ") {
                    for tok in v.split_whitespace() {
                        if let Some(n) = tok.strip_prefix('+') {
                            st.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = tok.strip_prefix('-') {
                            st.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                continue;
            }
            let mut chars = rec.chars();
            let kind = chars.next().unwrap_or(' ');
            let (state, path) = match kind {
                '1' => {
                    // 1 XY sub mH mI mW hH hI path  (the path may contain spaces)
                    let f: Vec<&str> = rec.splitn(9, ' ').collect();
                    if f.len() < 9 {
                        continue;
                    }
                    let mut xy = f[1].chars();
                    (map_xy('1', xy.next().unwrap_or('.'), xy.next().unwrap_or('.')), f[8])
                }
                '2' => {
                    // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
                    let f: Vec<&str> = rec.splitn(10, ' ').collect();
                    let _orig = recs.next(); // the old path is not a record of its own
                    if f.len() < 10 {
                        continue;
                    }
                    (FileState::Renamed, f[9])
                }
                'u' => {
                    // u XY sub m1 m2 m3 mW h1 h2 h3 path
                    let f: Vec<&str> = rec.splitn(11, ' ').collect();
                    if f.len() < 11 {
                        continue;
                    }
                    (FileState::Conflicted, f[10])
                }
                '?' => match rec.get(2..) {
                    Some(p) => (FileState::Untracked, p),
                    None => continue,
                },
                '!' => match rec.get(2..) {
                    Some(p) => (FileState::Ignored, p),
                    None => continue,
                },
                _ => continue,
            };
            let p = path.trim_end_matches('/');
            if !p.is_empty() {
                st.files.insert(PathBuf::from(p), state);
            }
        }
        if st.branch == "(detached)" {
            let short: String = oid.chars().take(7).collect();
            st.branch = if short.is_empty() { "HEAD".into() } else { format!("HEAD ({short})") };
        }
        st.reindex();
        st
    }

    /// `path` relative to `root` (Linux paths are compared exactly).
    fn rel_to(root: &Path, path: &Path) -> Option<PathBuf> { path.strip_prefix(root).ok().map(Path::to_path_buf) }

    /// State of the entry `name` inside `dir`: a file its own, a folder the aggregate of its descendants.
    pub fn state_for_child(status: &GitStatus, dir: &Path, name: &str) -> Option<FileState> {
        let child = rel_to(&status.root, dir)?.join(name);
        if let Some(&s) = status.files.get(&child) {
            return Some(s);
        }
        for a in child.ancestors().skip(1) {
            if a.as_os_str().is_empty() {
                break;
            }
            if let Some(&s @ (FileState::Untracked | FileState::Ignored)) = status.files.get(a) {
                return Some(s);
            }
        }
        status.dirs.get(&child).copied()
    }

    /// The different states the direct children of `dir` show, found from the status alone.
    pub fn states_in(status: &GitStatus, dir: &Path) -> Vec<FileState> {
        let Some(rel) = rel_to(&status.root, dir) else { return Vec::new() };
        let mut out: Vec<FileState> = Vec::new();
        let mut add = |s: FileState| {
            if !out.contains(&s) {
                out.push(s);
            }
        };
        for a in rel.ancestors().take_while(|a| !a.as_os_str().is_empty()) {
            if let Some(&s @ (FileState::Untracked | FileState::Ignored)) = status.files.get(a) {
                add(s);
            }
        }
        for (p, s) in status.files.iter().chain(status.dirs.iter()) {
            if p.parent() == Some(rel.as_path()) {
                add(*s);
            }
        }
        out
    }

    // --------------------------------------------------------------------------------------------------------------
    // Branches
    // --------------------------------------------------------------------------------------------------------------

    #[derive(Debug, Clone)]
    pub struct Branch {
        pub name: String,
        pub is_remote: bool,
        pub is_head: bool,
        pub upstream: Option<String>,
        pub ahead: u32,
        pub behind: u32,
    }

    pub fn branches(root: &Path) -> Result<Vec<Branch>> {
        let text = git_text(
            root,
            &[
                "for-each-ref",
                "--format=%(HEAD)%00%(refname)%00%(upstream:short)%00%(upstream:track,nobracket)",
                "refs/heads",
                "refs/remotes",
            ],
            "branches could not be listed",
        )?;
        let mut local = Vec::new();
        let mut remote = Vec::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\0').collect();
            if f.len() < 4 {
                continue;
            }
            let (is_head, refname, upstream, track) = (f[0].trim() == "*", f[1], f[2], f[3]);
            if let Some(n) = refname.strip_prefix("refs/heads/") {
                let (mut ahead, mut behind) = (0, 0);
                for part in track.split(',') {
                    let part = part.trim();
                    if let Some(v) = part.strip_prefix("ahead ") {
                        ahead = v.trim().parse().unwrap_or(0);
                    } else if let Some(v) = part.strip_prefix("behind ") {
                        behind = v.trim().parse().unwrap_or(0);
                    }
                }
                local.push(Branch {
                    name: n.to_string(),
                    is_remote: false,
                    is_head,
                    upstream: (!upstream.is_empty()).then(|| upstream.to_string()),
                    ahead,
                    behind,
                });
            } else if let Some(n) = refname.strip_prefix("refs/remotes/") {
                if n.ends_with("/HEAD") || !n.contains('/') {
                    continue;
                }
                remote.push(Branch { name: n.to_string(), is_remote: true, is_head: false, upstream: None, ahead: 0, behind: 0 });
            }
        }
        local.sort_by(|a, b| b.is_head.cmp(&a.is_head).then_with(|| a.name.cmp(&b.name)));
        remote.sort_by(|a, b| a.name.cmp(&b.name));
        local.extend(remote);
        Ok(local)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CheckoutMode { Normal, Stash, Discard }

    enum Target {
        Local(String),
        Track(String),
    }

    fn ref_exists(root: &Path, full_ref: &str) -> bool {
        run_git(root, &["show-ref", "--verify", "--quiet", full_ref]).map(|o| o.status.success()).unwrap_or(false)
    }

    fn resolve_target(root: &Path, branch: &str) -> Result<Target> {
        if branch.starts_with('-') || branch.is_empty() {
            bail!("invalid branch name: {branch}");
        }
        if ref_exists(root, &format!("refs/heads/{branch}")) {
            return Ok(Target::Local(branch.to_string()));
        }
        if ref_exists(root, &format!("refs/remotes/{branch}")) {
            let local = branch.split_once('/').map(|(_, n)| n).unwrap_or(branch);
            if ref_exists(root, &format!("refs/heads/{local}")) {
                return Ok(Target::Local(local.to_string()));
            }
            return Ok(Target::Track(branch.to_string()));
        }
        bail!("branch not found: {branch}")
    }

    fn switch_to(root: &Path, target: &Target, force: bool) -> Result<()> {
        let mut args: Vec<&str> = vec!["switch"];
        if force {
            args.push("--force");
        }
        match target {
            Target::Local(n) => args.push(n),
            Target::Track(r) => {
                args.push("--track");
                args.push(r);
            }
        }
        let out = run_git(root, &args)?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        if err.contains("overwritten") || err.contains("would be lost") {
            bail!("could not switch branch: local changes conflict. Stash or discard them.\n{err}");
        }
        bail!("could not switch branch: {err}")
    }

    /// Switches to `branch`. A remote-tracking name (`origin/foo`) creates and tracks local `foo` (or switches to it
    /// when it already exists).
    pub fn checkout(root: &Path, branch: &str, mode: CheckoutMode) -> Result<()> {
        let target = resolve_target(root, branch)?;
        match mode {
            CheckoutMode::Normal => switch_to(root, &target, false),
            CheckoutMode::Discard => switch_to(root, &target, true),
            CheckoutMode::Stash => {
                let dirty = !git_text(root, &["status", "--porcelain"], "git status failed")?.trim().is_empty();
                if dirty {
                    git_text(root, &["stash", "push", "--include-untracked", "-m", "rustyfiles checkout"], "changes could not be stashed")?;
                }
                if let Err(e) = switch_to(root, &target, false) {
                    if dirty {
                        let _ = run_git(root, &["stash", "pop"]);
                    }
                    return Err(e);
                }
                if dirty {
                    git_text(root, &["stash", "pop"], "the branch switched but the stashed changes could not be put back (they are in the stash list)")?;
                }
                Ok(())
            }
        }
    }

    /// Local check mirroring `git check-ref-format --branch` (without starting git).
    pub fn is_valid_branch_name(name: &str) -> bool {
        if name.is_empty() || name == "@" || name.starts_with('-') || name.starts_with('/') {
            return false;
        }
        if name.ends_with('/') || name.ends_with(".lock") || name.ends_with('.') {
            return false;
        }
        if name.contains("..") || name.contains("@{") || name.contains("//") {
            return false;
        }
        if name.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c)) {
            return false;
        }
        name.split('/').all(|c| !c.starts_with('.') && !c.ends_with(".lock"))
    }

    /// Creates branch `name` (from `from`, default HEAD); optionally switches to it.
    pub fn create_branch(root: &Path, name: &str, from: Option<&str>, checkout: bool) -> Result<()> {
        if !is_valid_branch_name(name) {
            bail!("invalid branch name: {name}");
        }
        if let Some(f) = from
            && (f.is_empty() || f.starts_with('-'))
        {
            bail!("invalid starting point: {f}");
        }
        let mut args: Vec<&str> = if checkout { vec!["switch", "-c", name] } else { vec!["branch", name] };
        if let Some(f) = from {
            args.push(f);
        }
        git_text(root, &args, "the branch could not be created").map(|_| ())
    }

    /// Deletes a local branch (`force` allows unmerged branches).
    pub fn delete_branch(root: &Path, name: &str, force: bool) -> Result<()> {
        if name.is_empty() || name.starts_with('-') {
            bail!("invalid branch name: {name}");
        }
        let flag = if force { "-D" } else { "-d" };
        git_text(root, &["branch", flag, name], "the branch could not be deleted").map(|_| ())
    }

    // --------------------------------------------------------------------------------------------------------------
    // Remotes and the operations the menu runs
    // --------------------------------------------------------------------------------------------------------------

    fn flush_line(cur: &mut Vec<u8>, kept: &mut Vec<String>, cb: &mut dyn FnMut(&str)) {
        if cur.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(cur).trim().to_string();
        cur.clear();
        if line.is_empty() {
            return;
        }
        cb(&line);
        if !is_progress_line(&line) {
            kept.push(line);
        }
    }

    fn is_progress_line(line: &str) -> bool {
        let l = line.strip_prefix("remote: ").unwrap_or(line);
        l.contains('%')
            && ["Receiving objects", "Resolving deltas", "Counting objects", "Compressing objects", "Writing objects", "Enumerating objects", "Updating files"]
                .iter()
                .any(|p| l.starts_with(p))
    }

    /// Runs `cmd`, feeding every stderr line (split on `\r` and `\n`, so progress arrives live) to `on_progress`.
    fn run_streaming(mut cmd: Command, what: &str, on_progress: &mut dyn FnMut(&str)) -> Result<()> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(spawn_err)?;
        let mut stdout = child.stdout.take().expect("stdout piped");
        let out_thread = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = stdout.read_to_end(&mut v);
            v
        });
        let mut stderr = child.stderr.take().expect("stderr piped");
        let mut kept: Vec<String> = Vec::new();
        let mut cur: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for &b in &buf[..n] {
                        if b == b'\r' || b == b'\n' {
                            flush_line(&mut cur, &mut kept, on_progress);
                        } else {
                            cur.push(b);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        flush_line(&mut cur, &mut kept, on_progress);
        let status = child.wait().map_err(spawn_err)?;
        let out_bytes = out_thread.join().unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        let tail = |lines: Vec<String>| -> String {
            let skip = lines.len().saturating_sub(6);
            lines[skip..].join("\n")
        };
        let mut msg = tail(kept);
        if msg.is_empty() {
            let stdout_lines: Vec<String> =
                String::from_utf8_lossy(&out_bytes).lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
            msg = tail(stdout_lines);
        }
        if msg.is_empty() {
            msg = format!("exit code {}", status.code().unwrap_or(-1));
        }
        bail!("{what} failed: {msg}")
    }

    fn remotes(root: &Path) -> Result<Vec<String>> {
        let t = git_text(root, &["remote"], "the remotes could not be read")?;
        Ok(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
    }

    fn require_remote(root: &Path) -> Result<Vec<String>> {
        let r = remotes(root)?;
        if r.is_empty() {
            bail!("no remote is set");
        }
        Ok(r)
    }

    fn current_branch(root: &Path) -> Option<String> {
        let out = run_git(root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    }

    fn upstream_of(root: &Path, branch: &str) -> Option<String> {
        let out = run_git(root, &["for-each-ref", "--format=%(upstream:short)", &format!("refs/heads/{branch}")]).ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// `git fetch --all --prune` with live progress lines.
    pub fn fetch(root: &Path, on_progress: &mut dyn FnMut(&str)) -> Result<()> {
        require_remote(root)?;
        let mut c = git_cmd(root)?;
        c.args(["fetch", "--all", "--prune", "--progress"]);
        run_streaming(c, "git fetch", on_progress)
    }

    /// `git pull --no-edit` (the user's `pull.rebase` is kept).
    pub fn pull(root: &Path, on_progress: &mut dyn FnMut(&str)) -> Result<()> {
        require_remote(root)?;
        let Some(branch) = current_branch(root) else { bail!("cannot pull on a detached HEAD") };
        if upstream_of(root, &branch).is_none() {
            bail!("branch '{branch}' has no upstream");
        }
        let mut c = git_cmd(root)?;
        let has_rebase_cfg = run_git(root, &["config", "--get", "pull.rebase"]).map(|o| o.status.success()).unwrap_or(false);
        if !has_rebase_cfg {
            c.args(["-c", "pull.rebase=false"]);
        }
        c.args(["pull", "--no-edit", "--progress"]);
        run_streaming(c, "git pull", on_progress)
    }

    /// `git push`; a branch without an upstream is pushed with `-u <remote> <branch>`.
    pub fn push(root: &Path, on_progress: &mut dyn FnMut(&str)) -> Result<()> {
        let remotes = require_remote(root)?;
        let Some(branch) = current_branch(root) else { bail!("cannot push on a detached HEAD") };
        let mut c = git_cmd(root)?;
        c.args(["push", "--progress"]);
        if upstream_of(root, &branch).is_none() {
            let remote = remotes.iter().find(|r| *r == "origin").unwrap_or(&remotes[0]);
            c.args(["-u", remote, &branch]);
        }
        run_streaming(c, "git push", on_progress)
    }

    /// Pull (when the branch has an upstream) then push.
    pub fn sync(root: &Path, on_progress: &mut dyn FnMut(&str)) -> Result<()> {
        require_remote(root)?;
        if let Some(b) = current_branch(root)
            && upstream_of(root, &b).is_some()
        {
            pull(root, on_progress)?;
        }
        push(root, on_progress)
    }

    /// URL of `origin` (or the first remote); `None` when there is no remote.
    pub fn remote_url(root: &Path) -> Option<String> {
        let r = remotes(root).ok()?;
        let name = r.iter().find(|n| *n == "origin").or_else(|| r.first())?;
        let out = run_git(root, &["remote", "get-url", name]).ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    }

    /// Points `origin` at `url` (adds it, or changes its address).
    pub fn connect_remote(root: &Path, url: &str) -> Result<()> {
        let url = url.trim();
        if url.is_empty() {
            bail!("the repository address is empty");
        }
        if url.starts_with('-') {
            bail!("the repository address is invalid");
        }
        let verb = if remotes(root)?.iter().any(|r| r == "origin") { "set-url" } else { "add" };
        git_text(root, &["remote", verb, "--", "origin", url], "the remote could not be connected").map(|_| ())
    }

    /// Whether there is anything to commit (changed, added, deleted or untracked files).
    pub fn has_changes(root: &Path) -> bool {
        let Ok(mut c) = git_cmd(root) else { return false };
        c.args(["status", "--porcelain"]);
        output(&mut c).is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
    }

    /// Stages everything and commits it with `message`.
    pub fn commit_all(root: &Path, message: &str) -> Result<()> {
        let message = message.trim();
        if message.is_empty() {
            bail!("the commit message is empty");
        }
        if !has_changes(root) {
            bail!("there is nothing to commit");
        }
        let mut c = git_cmd(root)?;
        c.args(["add", "-A"]);
        text_of(output(&mut c).map_err(spawn_err)?, "the changes could not be staged")?;
        let mut c = git_cmd(root)?;
        c.args(["commit", "-q", "-m", message]);
        text_of(output(&mut c).map_err(spawn_err)?, "the commit failed").map(|_| ())
    }

    /// `git init` in `dir` (created when missing).
    pub fn init(dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).map_err(|e| anyhow::Error::new(e).context("the folder could not be created"))?;
        text_of(git_base(dir).map_err(spawn_err)?.args(["init", "-q"]).output().map_err(spawn_err)?, "the repository could not be started").map(|_| ())
    }

    /// Clones `url` into a new folder under `dest_parent` (named after the repository) and returns that folder.
    pub fn clone(url: &str, dest_parent: &Path, on_progress: &mut dyn FnMut(&str)) -> Result<PathBuf> {
        let url = url.trim();
        if url.is_empty() {
            bail!("the repository address is empty");
        }
        let last = url.trim_end_matches(['/', '\\']).rsplit(['/', '\\', ':']).next().unwrap_or("");
        let name = last.strip_suffix(".git").unwrap_or(last);
        let name = if name.is_empty() { "repo" } else { name };
        std::fs::create_dir_all(dest_parent).map_err(|e| anyhow::Error::new(e).context("the destination folder could not be created"))?;
        let mut c = git_base(dest_parent).map_err(spawn_err)?;
        c.args(["clone", "--progress", "--", url, name]);
        run_streaming(c, "git clone", on_progress)?;
        Ok(dest_parent.join(name))
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Commit {
        pub sha: String,
        pub message: String,
        pub author: String,
        pub time_ms: i64,
    }

    /// `git log -1` for `path` (or HEAD when `None`). `None` when there is no such commit.
    pub fn last_commit(root: &Path, path: Option<&Path>) -> Option<Commit> {
        let mut c = git_read(root).ok()?;
        c.args(["log", "-1", "--format=%h%x00%s%x00%an%x00%ct"]);
        if let Some(p) = path {
            c.arg("--").arg(p);
        }
        let out = output(&mut c).ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let f: Vec<&str> = text.trim_end_matches(['\r', '\n']).split('\0').collect();
        if f.len() < 4 || f[0].is_empty() {
            return None;
        }
        Some(Commit { sha: f[0].into(), message: f[1].into(), author: f[2].into(), time_ms: f[3].trim().parse::<i64>().ok()?.saturating_mul(1000) })
    }

    /// `dir` relative to `root` with `/` separators ("" for the root itself); `None` outside it.
    fn rel_inside(root: &Path, dir: &Path) -> Option<String> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let rel = dir.strip_prefix(&root).ok()?;
        let mut s = String::new();
        for c in rel.components() {
            if !s.is_empty() {
                s.push('/');
            }
            s.push_str(&c.as_os_str().to_string_lossy());
        }
        Some(s)
    }

    /// The latest commit touching each of `names` (children of `dir`), newest first and stopped once every name is found.
    pub fn last_commits_of_children(root: &Path, dir: &Path, names: &[String], max_commits: usize) -> HashMap<String, Commit> {
        use std::io::BufRead;
        let mut out = HashMap::new();
        let Some(rel) = rel_inside(root, dir) else { return out };
        let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
        let wanted: HashMap<String, &String> = names.iter().map(|n| (n.clone(), n)).collect();
        if wanted.is_empty() {
            return out;
        }
        let Ok(mut c) = git_read(root) else { return out };
        c.args(["-c", "core.quotepath=false", "log", "--no-renames", "--name-only", "--format=%x01%h%x1f%s%x1f%an%x1f%ct", "--"])
            .arg(if rel.is_empty() { ".".to_string() } else { rel.clone() })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = c.spawn() else { return out };
        let Some(stdout) = child.stdout.take() else { return out };
        let mut current: Option<Commit> = None;
        let mut commits = 0usize;
        for line in std::io::BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches('\r');
            if let Some(h) = line.strip_prefix('\u{1}') {
                commits += 1;
                if commits > max_commits {
                    break;
                }
                let f: Vec<&str> = h.split('\u{1f}').collect();
                current = (f.len() >= 4).then(|| Commit {
                    sha: f[0].into(),
                    message: f[1].into(),
                    author: f[2].into(),
                    time_ms: f[3].trim().parse::<i64>().unwrap_or(0).saturating_mul(1000),
                });
                continue;
            }
            let (Some(cm), Some(rest)) = (&current, line.strip_prefix(prefix.as_str())) else { continue };
            let first = rest.split('/').next().unwrap_or("");
            if first.is_empty() {
                continue;
            }
            if let Some(name) = wanted.get(first) {
                out.entry((*name).clone()).or_insert_with(|| cm.clone());
                if out.len() == wanted.len() {
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::Command;

        fn tmp(tag: &str) -> PathBuf {
            let p = std::env::temp_dir().join(format!("rf-linux-git-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            p
        }

        fn sh(dir: &Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        fn repo(tag: &str) -> PathBuf {
            let d = tmp(tag);
            sh(&d, &["init", "-q"]);
            sh(&d, &["config", "user.email", "test@example.com"]);
            sh(&d, &["config", "user.name", "Test"]);
            d
        }

        #[test]
        fn a_branch_name_is_checked() {
            for ok in ["main", "feature/x", "a-b_c", "v1.0"] {
                assert!(is_valid_branch_name(ok), "{ok}");
            }
            for bad in ["", "-x", "a b", "a..b", "a.lock", "a/", "/a", "a@{b", "a~b", "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b", "a//b", ".a", "a/.b", "@"] {
                assert!(!is_valid_branch_name(bad), "{bad}");
            }
        }

        #[test]
        fn porcelain_v2_becomes_files_and_folders() {
            let raw = b"# branch.oid abc123\0# branch.head main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 abc abc src/a.txt\0\
1 A. N... 100644 000000 100644 abc abc new.txt\0\
2 R. N... 100644 100644 100644 abc abc R100 renamed.txt\0old.txt\0\
? untracked/\0\
! ignored.log\0\
u UU N... 100644 100644 100644 100644 a b c conflict.txt\0";
            let st = parse_porcelain_v2(Path::new("/repo"), raw);
            assert_eq!(st.branch, "main");
            assert_eq!((st.ahead, st.behind), (2, 1));
            assert_eq!(st.files.get(Path::new("src/a.txt")), Some(&FileState::Modified));
            assert_eq!(st.files.get(Path::new("new.txt")), Some(&FileState::Added));
            assert_eq!(st.files.get(Path::new("renamed.txt")), Some(&FileState::Renamed));
            assert_eq!(st.files.get(Path::new("untracked")), Some(&FileState::Untracked));
            assert_eq!(st.files.get(Path::new("ignored.log")), Some(&FileState::Ignored));
            assert_eq!(st.files.get(Path::new("conflict.txt")), Some(&FileState::Conflicted));
            assert_eq!(st.dirs.get(Path::new("src")), Some(&FileState::Modified));
            assert!(!st.is_clean());
        }

        #[test]
        fn a_new_repository_is_committed_and_read() {
            let d = tmp("commit");
            init(&d).unwrap();
            sh(&d, &["config", "user.email", "test@example.com"]);
            sh(&d, &["config", "user.name", "Test"]);
            assert_eq!(repo_root(&d), Some(d.clone()));
            std::fs::write(d.join("a.txt"), b"a").unwrap();
            assert!(has_changes(&d));
            commit_all(&d, "first commit").unwrap();
            assert!(!has_changes(&d));
            let st = status(&d).unwrap();
            assert!(st.is_clean(), "{st:?}");
            assert_eq!(last_commit(&d, None).map(|c| c.message), Some("first commit".into()));
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn branches_are_listed_created_switched_and_deleted() {
            let d = repo("branches");
            std::fs::write(d.join("a"), b"a").unwrap();
            commit_all(&d, "first").unwrap();
            let head = branches(&d).unwrap().into_iter().find(|b| b.is_head).expect("a head branch").name;
            create_branch(&d, "feature/x", None, false).unwrap();
            let list = branches(&d).unwrap();
            assert!(list.iter().any(|b| b.name == "feature/x" && !b.is_head), "{list:?}");
            checkout(&d, "feature/x", CheckoutMode::Normal).unwrap();
            assert!(branches(&d).unwrap().iter().any(|b| b.name == "feature/x" && b.is_head));
            checkout(&d, &head, CheckoutMode::Normal).unwrap();
            delete_branch(&d, "feature/x", false).unwrap();
            assert!(!branches(&d).unwrap().iter().any(|b| b.name == "feature/x"));
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn a_remote_is_connected_and_a_repository_cloned() {
            let d = repo("remote");
            std::fs::write(d.join("a"), b"a").unwrap();
            commit_all(&d, "first").unwrap();
            let head = branches(&d).unwrap().into_iter().find(|b| b.is_head).expect("a head branch").name;
            let bare = tmp("origin.git");
            sh(&bare, &["init", "--bare", "-q"]);
            let url = bare.to_string_lossy().into_owned();
            connect_remote(&d, &url).unwrap();
            assert_eq!(remote_url(&d), Some(url.clone()));
            push(&d, &mut |_| {}).unwrap();
            sh(&bare, &["symbolic-ref", "HEAD", &format!("refs/heads/{head}")]);
            let parent = tmp("clone-parent");
            let c = clone(&url, &parent, &mut |_| {}).unwrap();
            assert_eq!(repo_root(&c), Some(c.clone()));
            assert!(c.join("a").exists(), "the cloned file is there");
            std::fs::remove_dir_all(&d).unwrap();
            std::fs::remove_dir_all(&bare).unwrap();
            std::fs::remove_dir_all(&parent).unwrap();
        }
    }
}

/// The Git program the Git commands run (Settings > Developer > "Git"): `git` from the PATH, or a program the user chose, and the
/// version it answers with. As stubs, Settings always said "Git not found" and a chosen program was not used. Linux starts the
/// program itself, with no shell between it and its arguments (rf-win's wslgit checks have nothing to guard here).
pub mod git_program {
    use std::collections::HashMap;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    /// What runs when no program is chosen: looked for on the PATH.
    const AUTOMATIC: &str = "git";
    /// What was seen is taken as it is for this long before the interface has it looked at again.
    const FRESH: Duration = Duration::from_secs(15);
    /// A program that has not answered by then is not Git.
    const LONGEST: Duration = Duration::from_secs(10);

    static CHOSEN: Mutex<String> = Mutex::new(String::new());

    /// Sets the program Git commands run: a path or a name, or empty for `git` from the PATH.
    pub fn set(program: &str) {
        *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = program.trim().trim_matches('"').to_string();
    }

    /// The program Git commands run now. A relative path with a folder in it is not taken: Git runs inside the repository, so it
    /// would name a program out of the repository being browsed.
    pub(crate) fn program() -> String {
        usable(&CHOSEN.lock().unwrap_or_else(|e| e.into_inner())).to_string()
    }

    fn usable(chosen: &str) -> &str {
        if chosen.is_empty() || (chosen.contains('/') && !chosen.starts_with('/')) { AUTOMATIC } else { chosen }
    }

    /// To be asked before a Git command runs: an error when the chosen program is not Git (it did not answer `--version` as Git
    /// does), so that a program picked by mistake (gitk, an editor) is not started for every folder browsed. Always fine for `git`
    /// from the PATH. Blocking the first time a program is seen.
    pub(crate) fn check(program: &str) -> std::io::Result<()> {
        if program == AUTOMATIC || known(program).version.is_some() {
            return Ok(());
        }
        Err(std::io::ErrorKind::NotFound.into())
    }

    /// What `program` is, looked at now unless it was a moment ago (or it did not answer: that is not tried again by itself).
    fn known(program: &str) -> Seen {
        let before = seen().get(program).cloned();
        match before {
            Some(s) if s.version.is_some() || s.hung || s.at.elapsed() < FRESH => s,
            _ => look(program),
        }
    }

    #[derive(Clone)]
    struct Seen {
        /// The version it answered with; `None`: it is not there, or it is not Git.
        version: Option<String>,
        /// It was started and did not answer: not tried again by itself.
        hung: bool,
        at: Instant,
    }

    fn seen() -> MutexGuard<'static, HashMap<String, Seen>> {
        static SEEN: std::sync::LazyLock<Mutex<HashMap<String, Seen>>> = std::sync::LazyLock::new(Default::default);
        SEEN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The program a setting's text names.
    fn named(setting: &str) -> &str {
        let program = setting.trim().trim_matches('"');
        if program.is_empty() { AUTOMATIC } else { program }
    }

    /// The version out of what `git --version` prints ("git version 2.48.1").
    fn version_in(text: &str) -> Option<String> {
        text.lines().find_map(|l| l.trim().strip_prefix("git version ")?.split_whitespace().next().map(str::to_string))
    }

    /// Runs `program --version`: the version, and whether it had to be stopped.
    fn ask(program: &str) -> (Option<String>, bool) {
        let spawned = Command::new(program)
            .arg("--version")
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                log::info!("git: {program}: {e}");
                return (None, false);
            }
        };
        let Some(out) = child.stdout.take() else { return (None, false) };
        let (tx, rx) = std::sync::mpsc::channel();
        // (a thread of its own, left behind when the program does not end: something it started may keep the pipe open)
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = out.take(16 * 1024).read_to_end(&mut text);
            let _ = tx.send(text);
        });
        let text = rx.recv_timeout(LONGEST);
        let _ = child.kill();
        let _ = child.wait();
        match text {
            Ok(text) => (version_in(&String::from_utf8_lossy(&text)), false),
            Err(_) => (None, true),
        }
    }

    fn look(program: &str) -> Seen {
        let (version, hung) = ask(program);
        let now = Seen { version, hung, at: Instant::now() };
        seen().insert(program.to_string(), now.clone());
        now
    }

    /// The version of the program `setting` names, as last seen (`None`: not looked at yet; `Some(None)`: no Git there), and whether
    /// that is recent enough to leave it.
    pub fn peek(setting: &str) -> (Option<Option<String>>, bool) {
        match seen().get(named(setting)) {
            Some(s) => (Some(s.version.clone()), s.hung || s.at.elapsed() < FRESH),
            None => (None, false),
        }
    }

    /// Looks at the program `setting` names; says whether its version is another than before. Blocking.
    pub fn refresh(setting: &str) -> bool {
        let program = named(setting);
        let before = seen().get(program).map(|s| s.version.clone());
        before != Some(look(program).version)
    }

    /// Forgets what was seen of the program `setting` names (it was chosen again: one that did not answer gets another try).
    pub fn forget(setting: &str) {
        seen().remove(named(setting));
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_version_is_read_from_what_git_prints() {
            assert_eq!(version_in("git version 2.48.1\n").as_deref(), Some("2.48.1"));
            assert_eq!(version_in("hello\ngit version 2.43.0").as_deref(), Some("2.43.0"));
            assert_eq!(version_in("usage: something"), None);
            assert_eq!(named(""), "git");
            assert_eq!(named(" \"/opt/git/bin/git\" "), "/opt/git/bin/git");
        }

        #[test]
        fn a_program_that_is_not_there_is_no_git() {
            let missing = std::env::temp_dir().join(format!("rf-no-git-{}", std::process::id())).display().to_string();
            assert!(refresh(&missing) || peek(&missing).0 == Some(None));
            assert_eq!(peek(&missing).0, Some(None));
            forget(&missing);
            assert_eq!(peek(&missing).0, None);
            // (a chosen program that is not Git is not run)
            assert_eq!(check(&missing).unwrap_err().kind(), std::io::ErrorKind::NotFound);
            assert!(check("git").is_ok());
        }

        #[test]
        fn a_relative_program_path_is_not_taken() {
            assert_eq!(usable("bin/git"), "git");
            assert_eq!(usable("./git"), "git");
            assert_eq!(usable("/opt/git/bin/git"), "/opt/git/bin/git");
            assert_eq!(usable("git2"), "git2");
            assert_eq!(usable(""), "git");
        }
    }
}

pub mod handover {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use crate::single_instance::{InstanceGuard, Role};

    pub struct Limits {
        pub connect: Duration,
        pub stall: Duration,
        pub exit_wait: Duration,
    }

    pub const LIMITS: Limits = Limits {
        connect: Duration::from_secs(2),
        stall: Duration::from_secs(5),
        exit_wait: Duration::from_secs(5),
    };

    pub struct Gate {
        leaving: AtomicBool,
    }

    impl Gate {
        pub const fn new() -> Gate { Gate { leaving: AtomicBool::new(false) } }
        pub fn admit(&self) -> bool { !self.leaving.load(Ordering::Relaxed) }
        pub fn finished(&self) -> bool { false }
        pub fn try_leave(&self) -> bool {
            self.leaving.store(true, Ordering::Relaxed);
            true
        }
        pub fn leave_now(&self) { self.leaving.store(true, Ordering::Relaxed); }
        pub fn is_leaving(&self) -> bool { self.leaving.load(Ordering::Relaxed) }
        pub fn stay(&self) { self.leaving.store(false, Ordering::Relaxed); }
    }

    pub static GATE: Gate = Gate::new();
    /// For the sockets of programs that never leave half-way (DirectLook, the dock's search): always admits.
    pub static OPEN: Gate = Gate::new();

    /// Whether `RUSTYFILES_TRACE_HANDOVER` is on, as on Windows; the steps then go to the log.
    pub fn tracing() -> bool { std::env::var_os("RUSTYFILES_TRACE_HANDOVER").is_some() }
    pub fn trace(step: &str) {
        if tracing() {
            log::info!("handover: {step}");
        }
    }

    // One running rustyfiles per user: a second launch hands its folder to the first through a Unix socket in
    // $XDG_RUNTIME_DIR and ends (the Windows side does this with a named pipe). A line goes over, a line ("ok" or
    // "no") comes back. Issue 2: without it every folder opened from another program was a new process.
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    /// The socket each first instance listens on, by app name, from `acquire_in` until `serve_with` takes it.
    static LISTENERS: parking_lot::Mutex<Vec<(String, UnixListener)>> = parking_lot::Mutex::new(Vec::new());

    fn take_listener(app: &str) -> Option<UnixListener> {
        let mut l = LISTENERS.lock();
        let i = l.iter().position(|(a, _)| a == app)?;
        Some(l.remove(i).1)
    }

    /// Binds `app`'s socket for `serve_with` to take, taking over one a crash left behind.
    pub(crate) fn bind(app: &str) {
        if let Some(l) = listen(app) {
            LISTENERS.lock().push((app.to_string(), l));
        }
    }
    fn listen(app: &str) -> Option<UnixListener> {
        let path = socket_path(app);
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).map_err(|e| log::warn!("single instance socket {}: {e}", path.display())).ok()?;
        // only this user may hand folders over (the socket falls back to the shared temp folder without $XDG_RUNTIME_DIR)
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        Some(l)
    }
    #[cfg(test)]
    pub(crate) fn unbind(app: &str) { let _ = std::fs::remove_file(socket_path(app)); }
    /// Sends one line to `app`: None when nobody listens, else whether it answered "ok".
    pub(crate) fn send_line(app: &str, message: &str, limit: Duration) -> Option<bool> {
        send(app, message, &Limits { connect: limit, stall: limit, exit_wait: limit })
    }

    fn socket_path(app: &str) -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        dir.join(format!("{app}-{}.sock", unsafe { libc::getuid() }))
    }

    pub struct Ack(Option<UnixStream>);
    impl Ack {
        fn answer(&mut self, word: &str) -> bool {
            self.0.take().is_some_and(|mut s| s.write_all(word.as_bytes()).is_ok())
        }
        /// (the return is whether a quit was held back for this request: never here, `Gate::try_leave` holds none back)
        pub fn done(mut self) -> bool { self.answer("ok\n"); false }
        pub fn refuse(mut self) -> bool { trace("first: request refused, the second launch shows it itself"); self.answer("no\n"); false }
    }
    impl Drop for Ack {
        fn drop(&mut self) { let _ = self.answer("ok\n"); }
    }

    pub fn serve(on_message: impl Fn(String, Ack) + Send + Sync + 'static) { serve_with("rustyfiles", &GATE, on_message) }
    pub fn serve_with(app: &str, gate: &'static Gate, on_message: impl Fn(String, Ack) + Send + Sync + 'static) {
        // (a program that took no socket in `acquire_in`, such as the dock's search, makes it here)
        let Some(listener) = take_listener(app).or_else(|| listen(app)) else { return };
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(LIMITS.connect));
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let msg = line.trim_end_matches(['\r', '\n']).to_string();
                let mut ack = Ack(Some(stream));
                if !gate.admit() {
                    ack.answer("no\n");
                    continue;
                }
                on_message(msg, ack);
            }
        });
    }

    fn send(app: &str, message: &str, lim: &Limits) -> Option<bool> {
        let mut s = UnixStream::connect(socket_path(app)).ok()?;
        let _ = s.set_write_timeout(Some(lim.connect));
        let _ = s.set_read_timeout(Some(lim.stall));
        s.write_all(format!("{}\n", message.replace('\n', " ")).as_bytes()).ok()?;
        let mut reply = String::new();
        BufReader::new(&s).read_line(&mut reply).ok()?;
        Some(reply.trim() == "ok")
    }

    /// Brings the running window forward: Wayland gives no program that right, Hyprland's own command does.
    fn raise_running() {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            let _ = std::process::Command::new("hyprctl").args(["dispatch", "focuswindow", "class:com.rustyfiles.linux"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
    }

    pub fn acquire(message: &str) -> Role { acquire_in("rustyfiles", message, &LIMITS) }
    pub fn send_followup(message: &str) -> bool { send("rustyfiles", message, &LIMITS).unwrap_or(false) }
    pub fn acquire_in(app: &str, message: &str, lim: &Limits) -> Role {
        // A "no" is asked again for a moment: the running one may be between two states (a window closing, one being made). Going on
        // at once made a second rustyfiles with a window of its own, which then lived on in the background (issue 2).
        let mut answer = send(app, message, lim);
        let mut tries = 0;
        while answer == Some(false) && tries < 6 {
            std::thread::sleep(Duration::from_millis(250));
            tries += 1;
            answer = send(app, message, lim);
        }
        match answer {
            Some(true) => {
                trace(&format!("second: handed over (after {tries} retries)"));
                std::thread::sleep(Duration::from_millis(150));
                raise_running();
                return Role::Forwarded;
            }
            // the running one is leaving: this one shows the folder itself (without the socket)
            Some(false) => {
                trace("second: refused, showing it here");
                return Role::Primary(InstanceGuard);
            }
            None => trace("second: nobody answered, this one is the first"),
        }
        // nobody answered: a socket left by a crash is taken over
        bind(app);
        Role::Primary(InstanceGuard)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        static TEST_GATE: Gate = Gate::new();

        #[test]
        fn a_second_launch_is_handed_to_the_first() {
            let app = format!("rf-test-{}", std::process::id());
            let lim = Limits { connect: Duration::from_secs(1), stall: Duration::from_secs(2), exit_wait: Duration::from_secs(1) };
            // nobody there: this one is the first, and holds the socket
            assert!(matches!(acquire_in(&app, "", &lim), Role::Primary(_)));
            let (tx, rx) = std::sync::mpsc::channel();
            serve_with(&app, &TEST_GATE, move |m, ack| {
                let _ = tx.send(m);
                ack.done();
            });
            assert!(matches!(send(&app, "/tmp/some folder", &lim), Some(true)));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "/tmp/some folder");
            let _ = std::fs::remove_file(socket_path(&app));
        }

        #[test]
        fn a_socket_left_by_a_crash_is_taken_over() {
            let app = format!("rf-test-stale-{}", std::process::id());
            let lim = Limits { connect: Duration::from_secs(1), stall: Duration::from_secs(1), exit_wait: Duration::from_secs(1) };
            // a socket file nobody listens on
            drop(UnixListener::bind(socket_path(&app)).unwrap());
            assert!(matches!(acquire_in(&app, "", &lim), Role::Primary(_)));
            assert!(take_listener(&app).is_some());
            let _ = std::fs::remove_file(socket_path(&app));
        }
    }
}

pub mod hash {
    use std::io::Read;
    use std::path::Path;

    #[derive(Debug, Clone, Default)]
    pub struct Hashes {
        pub md5: String,
        pub sha1: String,
        pub sha256: String,
        pub sha384: String,
        pub sha512: String,
        pub crc32: String,
        pub size: u64,
    }

    #[derive(Debug)]
    pub struct Cancelled;

    impl std::fmt::Display for Cancelled {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Cancelled")
        }
    }
    impl std::error::Error for Cancelled {}

    const BUF: usize = 1 << 20;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn compute(
        path: &Path,
        on_progress: &mut dyn FnMut(u64, u64),
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<Hashes> {
        let mut f = std::fs::File::open(path)?;
        let total = f.metadata()?.len();
        compute_reader(&mut f, total, on_progress, cancel)
    }

    pub fn compute_reader(
        reader: &mut dyn Read,
        total: u64,
        on_progress: &mut dyn FnMut(u64, u64),
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<Hashes> {
        use md5::Md5;
        use sha1::Sha1;
        use sha2::{Digest, Sha256, Sha384, Sha512};
        let (mut md5, mut sha1, mut sha256, mut sha384, mut sha512) =
            (Md5::new(), Sha1::new(), Sha256::new(), Sha384::new(), Sha512::new());
        let mut crc = crc32fast::Hasher::new();
        let mut buf = vec![0u8; BUF];
        let mut done = 0u64;
        loop {
            if cancel() {
                return Err(Cancelled.into());
            }
            // Read a whole chunk where the reader has it, so progress is reported per MiB and not per pipe read.
            let mut n = 0;
            while n < BUF {
                let k = reader.read(&mut buf[n..])?;
                if k == 0 {
                    break;
                }
                n += k;
            }
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            // one pass over the file fills all six
            md5.update(chunk);
            sha1.update(chunk);
            sha256.update(chunk);
            sha384.update(chunk);
            sha512.update(chunk);
            crc.update(chunk);
            done += n as u64;
            on_progress(done, total.max(done));
            if n < BUF {
                break;
            }
        }
        Ok(Hashes {
            md5: hex(&md5.finalize()),
            sha1: hex(&sha1.finalize()),
            sha256: hex(&sha256.finalize()),
            sha384: hex(&sha384.finalize()),
            sha512: hex(&sha512.finalize()),
            crc32: format!("{:08x}", crc.finalize()),
            size: done,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn known_vectors() {
            let mut data: &[u8] = b"abc";
            let h = compute_reader(&mut data, 3, &mut |_, _| {}, &|| false).unwrap();
            assert_eq!(h.md5, "900150983cd24fb0d6963f7d28e17f72");
            assert_eq!(h.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
            assert_eq!(h.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
            assert_eq!(h.sha384, "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7");
            assert_eq!(h.sha512, "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f");
            assert_eq!(h.crc32, "352441c2");
            assert_eq!(h.size, 3);
        }

        #[test]
        fn an_empty_reader_hashes_the_empty_string() {
            let mut data: &[u8] = b"";
            let h = compute_reader(&mut data, 0, &mut |_, _| {}, &|| false).unwrap();
            assert_eq!(h.md5, "d41d8cd98f00b204e9800998ecf8427e");
            assert_eq!(h.sha1, "da39a3ee5e6b4b0d3255bfef95601890afd80709");
            assert_eq!(h.sha256, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
            assert_eq!(h.sha384, "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b");
            assert_eq!(h.sha512, "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e");
            assert_eq!(h.crc32, "00000000");
            assert_eq!(h.size, 0);
        }

        #[test]
        fn progress_is_reported_per_chunk_and_a_cancel_stops() {
            let p = std::env::temp_dir().join(format!("rf-linux-hash-{}.bin", std::process::id()));
            std::fs::write(&p, vec![7u8; (1 << 20) * 2 + (1 << 19)]).unwrap();
            let mut calls = Vec::new();
            compute(&p, &mut |d, t| calls.push((d, t)), &|| false).unwrap();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls.last().unwrap().0, (1 << 20) * 2 + (1 << 19));
            let e = compute(&p, &mut |_, _| {}, &|| true).unwrap_err();
            assert!(e.downcast_ref::<Cancelled>().is_some());
            let _ = std::fs::remove_file(&p);
        }
    }
}


pub mod known {
    use std::path::PathBuf;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum KnownFolder { Desktop, Downloads, Documents, Pictures, Music, Videos, Profile }

    impl KnownFolder {
        pub const PINNED_DEFAULTS: [KnownFolder; 6] = [
            KnownFolder::Desktop,
            KnownFolder::Downloads,
            KnownFolder::Documents,
            KnownFolder::Pictures,
            KnownFolder::Music,
            KnownFolder::Videos,
        ];

        pub fn title(self) -> &'static str {
            match self {
                Self::Desktop => "Desktop",
                Self::Downloads => "Downloads",
                Self::Documents => "Documents",
                Self::Pictures => "Pictures",
                Self::Music => "Music",
                Self::Videos => "Videos",
                Self::Profile => "Home",
            }
        }

        pub fn this_pc_name(self) -> &'static str {
            self.title()
        }

        pub fn path(self) -> Option<PathBuf> {
            match self {
                Self::Desktop => dirs::desktop_dir(),
                Self::Downloads => dirs::download_dir(),
                Self::Documents => dirs::document_dir(),
                Self::Pictures => dirs::picture_dir(),
                Self::Music => dirs::audio_dir(),
                Self::Videos => dirs::video_dir(),
                Self::Profile => dirs::home_dir(),
            }
        }
    }

    pub fn known_folders() -> Vec<(KnownFolder, PathBuf)> {
        [
            KnownFolder::Profile,
            KnownFolder::Desktop,
            KnownFolder::Downloads,
            KnownFolder::Documents,
            KnownFolder::Pictures,
            KnownFolder::Music,
            KnownFolder::Videos,
        ]
        .into_iter()
        .filter_map(|k| k.path().filter(|p| p.exists()).map(|p| (k, p)))
        .collect()
    }
}

pub mod listing {
    use std::path::Path;
    use std::time::UNIX_EPOCH;
    use rf_core::{Entry, EntryKind};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ListError {
        NotFound,
        AccessDenied,
        InvalidName,
        NotReady,
        NoMedia,
        NetworkPath,
        ServerSilent,
        Os(u32),
        Cancelled,
    }

    impl ListError {
        pub fn is_no_media_text(text: &str) -> bool {
            text == "no media in drive"
        }
    }

    impl std::fmt::Display for ListError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::NotFound => f.write_str("not found"),
                Self::AccessDenied => f.write_str("access denied"),
                Self::InvalidName => f.write_str("invalid name"),
                Self::NotReady => f.write_str("not ready"),
                Self::NoMedia => f.write_str("no media in drive"),
                Self::NetworkPath => f.write_str("network path"),
                Self::ServerSilent => f.write_str("server did not answer"),
                Self::Os(code) => write!(f, "OS error {code}"),
                Self::Cancelled => f.write_str("cancelled"),
            }
        }
    }
    impl std::error::Error for ListError {}

    fn map_err(e: std::io::Error) -> ListError {
        match e.kind() {
            std::io::ErrorKind::NotFound => ListError::NotFound,
            std::io::ErrorKind::PermissionDenied => ListError::AccessDenied,
            _ => ListError::Os(e.raw_os_error().unwrap_or(0) as u32),
        }
    }

    pub(crate) fn entry_from(name: &str, meta: &std::fs::Metadata, link: bool) -> Entry {
        let is_dir = meta.is_dir();
        let kind = if is_dir { EntryKind::Dir } else { EntryKind::File };
        let to_ms = |t: std::io::Result<std::time::SystemTime>| -> i64 {
            t.ok()
                .and_then(|s| s.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64)
        };
        let mut attrs = 0u32;
        if is_dir { attrs |= rf_core::entry::attrs::DIRECTORY; }
        if name.starts_with('.') { attrs |= rf_core::entry::attrs::HIDDEN; }
        if meta.permissions().readonly() { attrs |= rf_core::entry::attrs::READONLY; }
        if link { attrs |= rf_core::entry::attrs::REPARSE_POINT; }
        let mut e = Entry::new(
            name,
            kind,
            if is_dir { 0 } else { meta.len() },
            to_ms(meta.modified()),
            to_ms(meta.created()),
            attrs,
        );
        e.link = link;
        e
    }

    /// Minimal `read_dir` scaffolding so opening a folder works; full POSIX
    /// listing with tests lands in the next PR.
    pub fn list_dir(
        dir: &Path,
        batch_size: usize,
        cancel: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<usize, ListError> {
        // a drive in the list that is not mounted yet: opening it mounts it (udisks2)
        if !dir.exists() {
            match crate::devices::mount_for(dir) {
                Ok(Some(at)) if at != dir => return list_dir(&at, batch_size, cancel, on_batch),
                Ok(Some(_)) => {}
                Ok(None) => return Err(ListError::NotFound),
                Err(e) => {
                    log::warn!("mount {}: {e:#}", dir.display());
                    return Err(ListError::NotReady);
                }
            }
        }
        let rd = std::fs::read_dir(dir).map_err(map_err)?;
        let cap = batch_size.max(1).min(4096);
        let mut batch = Vec::with_capacity(cap);
        let mut total = 0usize;
        for item in rd {
            if cancel() {
                return Err(ListError::Cancelled);
            }
            let Ok(de) = item else { continue };
            let name = de.file_name().to_string_lossy().into_owned();
            let link = de.file_type().map_or(false, |ft| ft.is_symlink());
            let Ok(meta) = de.metadata().or_else(|_| std::fs::symlink_metadata(de.path())) else { continue };
            batch.push(entry_from(&name, &meta, link));
            total += 1;
            if batch.len() >= cap {
                on_batch(std::mem::replace(&mut batch, Vec::with_capacity(cap)));
            }
        }
        if !batch.is_empty() {
            on_batch(batch);
        }
        Ok(total)
    }

    pub fn stat_entry(dir: &Path, name: &str) -> Result<Option<Entry>, ListError> {
        let path = dir.join(name);
        let link = std::fs::symlink_metadata(&path).map_or(false, |m| m.file_type().is_symlink());
        match std::fs::metadata(&path).or_else(|_| std::fs::symlink_metadata(&path)) {
            Ok(meta) => Ok(Some(entry_from(name, &meta, link))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(map_err(e)),
        }
    }
}

pub mod look {
    pub mod keys {
        pub const VK_RETURN: u32 = 0x0D;
        pub const VK_ESCAPE: u32 = 0x1B;
        pub const VK_SPACE: u32 = 0x20;
        pub const VK_LEFT: u32 = 0x25;
        pub const VK_UP: u32 = 0x26;
        pub const VK_RIGHT: u32 = 0x27;
        pub const VK_DOWN: u32 = 0x28;
        pub const VK_F5: u32 = 0x74;
        pub const VK_F11: u32 = 0x7A;
        pub const HOLD_CLOSE_MS: u64 = 750;
        pub const GUARD_MS: u64 = 1000;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum LookKey { Space, Enter, Escape, Up, Down, Left, Right, F5, F11 }
        impl LookKey {
            pub fn from_vk(_vk: u32) -> Option<LookKey> { None }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum LookAction { Toggle, RunAndClose, Close, Reload, Fullscreen, SelectionMoved }

        #[derive(Default)]
        pub struct KeyGate;
        impl KeyGate {
            pub fn new() -> KeyGate { KeyGate }
            pub fn foreground_changed(&mut self) {}
            pub fn space_held(&self) -> bool { false }
            pub fn pointer_used(&mut self) {}
            pub fn on_key(&mut self, _vk: u32, _down: bool, _modifiers: bool, _now_ms: u64, _target_ok: bool) -> Option<LookAction> {
                None
            }
        }
    }

    pub mod target {
        use std::path::PathBuf;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum TargetKind { Explorer, Desktop, Dialog, Everything, DirectoryOpus, None }

        pub enum ExplorerPlace {
            Path(PathBuf),
            Shell(String),
            None,
        }

        pub fn classify(_class: &str, _title: &str, _has_shell_view: bool, _has_dui_view: bool) -> TargetKind {
            TargetKind::None
        }
        pub fn open_explorer_folders() -> Vec<PathBuf> { Vec::new() }
        pub fn foreground_target() -> (TargetKind, isize) { (TargetKind::None, 0) }
        pub fn is_typing(_hwnd: isize) -> bool { false }
        pub fn selected_path(_kind: TargetKind, _hwnd: isize) -> Option<PathBuf> { None }
        pub fn explorer_place(_hwnd: isize) -> Option<crate::explorer_catch::Caught> { None }
        pub fn explorer_place_now(_hwnd: isize) -> ExplorerPlace { ExplorerPlace::None }
    }

    pub mod hook {
        use super::keys::LookAction;
        use super::target::TargetKind;

        pub struct LookEvent {
            pub action: LookAction,
            pub target: TargetKind,
            pub hwnd: isize,
        }

        pub struct HookHandle;
        impl HookHandle {
            pub fn stop(self) {}
        }

        pub fn set_own_windows(_hwnds: Vec<isize>) {}
        pub fn pointer_in_preview() {}
        pub fn start(_on_event: impl Fn(LookEvent) + Send + 'static) -> HookHandle { HookHandle }
    }

    pub mod win {
        pub fn work_area_at_cursor() -> [f32; 4] { [0.0, 0.0, 1920.0, 1080.0] }
        pub fn work_area_of(_hwnd: isize) -> [f32; 4] { [0.0, 0.0, 1920.0, 1080.0] }
        pub fn allow_any_foreground() {}
        pub fn set_topmost(_hwnd: isize, _on: bool) {}
        pub fn set_rect(_hwnd: isize, _rect: [f32; 4], _scale: f32) {}
        pub fn set_show_in_taskbar(_hwnd: isize, _show: bool) {}
        pub fn process_running(_exe: &str) -> bool { false }
        pub fn in_top_strip(_p: (i32, i32), _width: i32, _strip: i32) -> bool { false }
        pub fn pointer_in_top_strip(_hwnd: isize, _strip: i32) -> bool { false }
        pub fn raise_without_focus(_hwnd: isize) {}
    }

    pub mod decode {
        use std::path::Path;
        use crate::thumbs::Bgra;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum DecodedSource {
            Image,
            WindowsCodec,
            EmbeddedJpeg,
            ShellThumbnail,
            ShellImage,
        }

        pub struct Decoded {
            pub source: DecodedSource,
            pub frames: Vec<(Bgra, u32)>,
            pub orientation: u8,
            pub exif: Vec<(String, String)>,
            pub width: u32,
            pub height: u32,
        }

        pub fn is_raw(_ext: &str) -> bool { false }
        pub fn decode_raw_preview(_path: &Path, _max_side: u32) -> Option<Decoded> { None }
        pub fn dimensions(_path: &Path) -> Option<(u32, u32)> { None }
        pub fn decode_full(_path: &Path, _max_side: u32) -> anyhow::Result<Decoded> {
            anyhow::bail!("image decode not implemented on Linux yet")
        }
        pub fn decode_picture(_path: &Path, _max_side: u32) -> anyhow::Result<Decoded> {
            anyhow::bail!("image decode not implemented on Linux yet")
        }
        pub fn decode_raw_detail(
            _path: &Path,
            _max_side: u32,
            _preview_orientation: u8,
            _preview_size: (u32, u32),
        ) -> anyhow::Result<Decoded> {
            anyhow::bail!("RAW decode not implemented on Linux yet")
        }
        pub fn same_raw_aspect(_a: (u32, u32), _b: (u32, u32)) -> bool { true }
    }

    pub mod pdf {
        use std::path::Path;
        use crate::thumbs::Bgra;

        pub const MAX_WIDTH: u32 = 4096;

        #[derive(Debug, PartialEq, Eq)]
        pub enum PdfError { Password, Unreadable }
        impl std::fmt::Display for PdfError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("PDF password error")
            }
        }
        impl std::error::Error for PdfError {}

        pub struct Pdf;
        impl Pdf {
            pub fn open(_path: &Path, _password: Option<&str>) -> anyhow::Result<Pdf> {
                anyhow::bail!("PDF preview not implemented on Linux yet")
            }
            pub fn page_count(&self) -> u32 { 0 }
            pub fn page_size(&self, _index: u32) -> anyhow::Result<(f32, f32)> { Ok((0.0, 0.0)) }
            pub fn render(&self, _index: u32, _width: u32) -> anyhow::Result<Bgra> {
                anyhow::bail!("PDF preview not implemented on Linux yet")
            }
        }
    }
}

pub mod memory {
    pub fn trim_working_set() {}

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GpuMemory {
        pub dedicated: u64,
        pub shared: u64,
    }

    pub fn gpu_memory() -> Option<GpuMemory> { None }
}

pub mod openrules {
    use std::path::Path;
    use std::sync::{Arc, OnceLock};
    use parking_lot::RwLock;
    use rf_core::openrules::OpenRule;

    fn store() -> &'static RwLock<Arc<Vec<OpenRule>>> {
        static RULES: OnceLock<RwLock<Arc<Vec<OpenRule>>>> = OnceLock::new();
        RULES.get_or_init(|| RwLock::new(Arc::new(Vec::new())))
    }

    pub fn set(rules: Vec<OpenRule>) { *store().write() = Arc::new(rules); }
    pub fn set_open_alone(_on: bool) {}
    pub fn rules() -> Arc<Vec<OpenRule>> { store().read().clone() }
    pub fn programs_for(_path: &Path) -> Vec<String> { Vec::new() }
    pub fn open_many(files: Vec<std::path::PathBuf>, _sort: rf_core::SortSpec) {
        for f in files {
            let _ = open(&f);
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Opened { Default, With(String) }

    pub fn default_for(_path: &Path, _rules: &[OpenRule], _is_dir: impl Fn(&Path) -> bool) -> Option<String> { None }
    pub fn open(path: &Path) -> anyhow::Result<Opened> {
        crate::shell::open(path)?;
        Ok(Opened::Default)
    }
    pub fn open_in_order(path: &Path, _key: rf_core::sort::SortKey, _ascending: bool) -> anyhow::Result<Opened> {
        open(path)
    }
    /// Starts `program` with the file as its argument, in the file's folder (what "Open with" does for a program the user chose).
    /// The file goes over as one argument of its own, not through a quoted command line: a name may hold a quote.
    pub fn open_in(program: &str, file: &Path) -> anyhow::Result<()> {
        crate::shell::spawn_detached(Path::new(program), [file.as_os_str()], file.parent())
    }
}

pub mod organize {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use rf_core::organize::{FileFact, FileKind, ProtectedPaths, Step};

    pub trait Recycler {
        fn can_recycle(&self, path: &Path) -> bool;
        fn bin_takes(&self, _path: &Path) -> bool { true }
        fn recycle(&self, paths: &[PathBuf]) -> anyhow::Result<Vec<(PathBuf, PathBuf)>>;
    }

    pub const SETTLE_MS: i64 = 10_000;
    pub const AUTO_CAP: usize = 500;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Why { Gone, NotAFile, Hidden, Partial, OutsideRoot, Link, InUse, TooYoung, NoRecycleBin, BinRefuses, Changed }
    impl Why {
        pub fn text(self) -> &'static str { "" }
        pub fn retry_later(self) -> bool { false }
    }

    #[derive(Debug, Clone)]
    pub struct Skip { pub path: PathBuf, pub why: Why }
    #[derive(Debug, Clone)]
    pub struct Failure { pub path: PathBuf, pub message: String }

    #[derive(Debug, Clone, Default)]
    pub struct Record {
        pub token: u64,
        pub moves: Vec<(PathBuf, PathBuf)>,
        pub recycled: Vec<(PathBuf, PathBuf)>,
        pub created_dirs: Vec<PathBuf>,
    }
    impl Record {
        pub fn count(&self) -> usize { self.moves.len() + self.recycled.len() }
    }

    #[derive(Debug, Clone, Default)]
    pub struct Report {
        pub record: Record,
        pub failed: Vec<Failure>,
        pub skipped: Vec<Skip>,
        pub deferred_by_cap: usize,
        pub cancelled: bool,
    }
    impl Report {
        pub fn retry_later(&self) -> Vec<PathBuf> { Vec::new() }
    }

    #[derive(Debug, Clone)]
    pub struct RunOptions { pub automatic: bool, pub cap: usize, pub now_ms: i64 }
    impl RunOptions {
        pub fn manual(now_ms: i64) -> Self { Self { automatic: false, cap: usize::MAX, now_ms } }
        pub fn automatic(now_ms: i64) -> Self { Self { automatic: true, cap: AUTO_CAP, now_ms } }
    }

    pub struct ShellRecycler { pub tracker: Arc<crate::fileops::Tracker> }
    impl Recycler for ShellRecycler {
        fn can_recycle(&self, _path: &Path) -> bool { false }
        fn recycle(&self, _paths: &[PathBuf]) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
            anyhow::bail!("not implemented on Linux yet")
        }
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct BinSettings { pub disabled: bool, pub max_bytes: Option<u64>, pub drive_bytes: u64 }
    pub fn bin_accepts(_s: BinSettings, _size: u64) -> bool { false }
    pub fn bin_settings(_path: &Path) -> BinSettings { BinSettings::default() }
    pub fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> { crate::fileops::rename_no_replace(from, to) }
    pub fn run(_steps: &[Step], _opts: &RunOptions, _recycler: &dyn Recycler, _progress: &dyn Fn(usize, usize, &str), _cancel: &AtomicBool) -> Report {
        Report::default()
    }

    #[derive(Debug, Clone, Default)]
    pub struct UndoReport { pub restored: usize, pub failed: Vec<Failure> }
    pub fn undo_moves(_rec: &Record) -> UndoReport { UndoReport::default() }
    pub fn redo_moves(_rec: &Record) -> UndoReport { UndoReport::default() }
    pub fn scan(_root: &Path, _subfolders: bool, _classify: fn(&str) -> FileKind, _protected: &ProtectedPaths, _cancelled: &dyn Fn() -> bool) -> Vec<FileFact> {
        Vec::new()
    }
    pub fn facts_for_names(_dir: &Path, _names: &[String], _classify: fn(&str) -> FileKind) -> Vec<FileFact> { Vec::new() }
    pub fn facts_for_paths(_paths: &[PathBuf], _classify: fn(&str) -> FileKind) -> Vec<FileFact> { Vec::new() }
    pub fn folder_problem(_root: &Path) -> Option<String> { None }
    pub fn exists(p: &Path) -> bool { p.exists() }
}

pub mod osver {
    pub const SYSTEM_BACKDROP_BUILD: u32 = 22621;
    pub fn build() -> u32 { 0 }
    pub fn is_win11() -> bool { false }
    pub fn system_backdrops() -> bool { false }
    pub fn has_system_backdrops(_build: u32) -> bool { false }
}

pub mod ownfolder {
    use std::path::{Path, PathBuf};

    pub fn is_inside(dir: &Path, root: &Path) -> bool { dir.starts_with(root) }
    pub fn install_root(_exe: &Path) -> Option<PathBuf> { None }
    pub fn neutral(profile: Option<PathBuf>, temp: PathBuf) -> PathBuf { profile.unwrap_or(temp) }
    pub fn must_leave(_exe: &Path, _cwd: &Path) -> bool { false }
    pub fn leave() -> Option<PathBuf> { None }
}

pub mod pane_picture {
    use std::path::Path;
    use crate::thumbs::Bgra;

    pub fn handles(_path: &Path) -> bool { false }
    pub fn decode(_path: &Path, _max_side: u32) -> anyhow::Result<Bgra> {
        anyhow::bail!("not implemented on Linux yet")
    }
}

pub mod pe {
    use std::path::Path;

    #[derive(Debug, Clone, Default)]
    pub struct PeInfo {
        pub arch: &'static str,
        pub version: Option<String>,
        pub product: Option<String>,
        pub company: Option<String>,
        pub description: Option<String>,
        pub product_version: Option<String>,
        pub copyright: Option<String>,
        pub original_filename: Option<String>,
        pub language: Option<String>,
        pub trademarks: Option<String>,
        pub internal_name: Option<String>,
    }

    pub fn info(_path: &Path) -> Option<PeInfo> { None }
}

pub mod portable {
    use std::path::{Path, PathBuf};

    pub fn data_dir_for(_exe: &Path, _is_file: &dyn Fn(&Path) -> bool) -> Option<PathBuf> { None }
    pub fn data_dir() -> Option<PathBuf> { None }
    pub fn launcher() -> Option<PathBuf> { None }
    pub fn mark_window(_hwnd: isize, _app_id: &str) {}
}

pub mod props;

pub mod psd_thumb {
    use std::path::Path;
    use crate::thumbs::Bgra;

    pub fn handles(_path: &Path) -> bool { false }
    pub fn thumbnail(_path: &Path, _size: u32) -> Option<Bgra> { None }
}

pub mod recycle {
    use std::path::{Path, PathBuf};

    use rf_core::freedesktop_trash::{Trash, TrashItem};

    #[derive(Debug, Clone)]
    pub struct RecycleItem {
        pub name: String,
        pub original_location: String,
        pub deleted_ms: i64,
        pub size: u64,
        pub parsing_path: String,
        pub is_dir: bool,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Restored {
        pub done: Vec<(PathBuf, PathBuf)>,
        pub gone: usize,
        pub taken: Vec<(PathBuf, PathBuf)>,
    }

    /// The trash the bin works with: the home trash (`$XDG_DATA_HOME/Trash`, else
    /// `~/.local/share/Trash`). `None` when neither variable names a folder: listing and emptying
    /// then find an empty bin, and a delete of items says there is nothing to delete.
    fn trash() -> Option<Trash> {
        Trash::from_env()
    }

    /// The key a trash item is told apart by: where the trash keeps it (`<trash>/files/<name>`),
    /// as text. A path that is text already is itself. One that is not UTF-8 (a name with bytes
    /// no text holds) is written percent-encoded behind a NUL, which no real path can contain:
    /// `to_string_lossy` would give two names that differ only in those bytes the same key, so
    /// restoring or deleting the one would act on the other. Commands compare keys exactly
    /// (see `delete_by_keys_in`), never lower-cased: Linux tells `Report.txt` from `report.txt`.
    fn parsing_key(path: &Path) -> String {
        if let Some(text) = path.to_str() {
            return text.to_string();
        }
        let mut out = String::from("\0");
        for &b in path.as_os_str().as_encoded_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    /// One trash record in the shape the bin's page shows, the same as `rf_win::recycle::RecycleItem`.
    /// `parsing_path` is the item's key ([`parsing_key`]), as the `$R` path is on Windows.
    fn item_of(t: TrashItem) -> RecycleItem {
        // (the name the user knows: a trash entry of a name that was taken reads "report 1.txt", the original is "report.txt")
        let name = t.original_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t.name.clone());
        RecycleItem {
            original_location: t.original_location(),
            name,
            deleted_ms: t.deleted_ms,
            size: t.size,
            parsing_path: parsing_key(&t.trashed_path),
            is_dir: t.is_dir,
        }
    }

    /// Whether `path` is one of the trash's own items (or its record): what `in_bin` asks.
    fn in_bin_into(trash: Option<&Trash>, path: &Path) -> bool {
        let Some(t) = trash else { return false };
        path.starts_with(t.files_dir()) || path.starts_with(t.info_dir())
    }

    pub struct ShellBin;
    impl ShellBin {
        pub fn new(_keys: &[String]) -> Self { Self }
    }
    impl crate::organize::Recycler for ShellBin {
        fn can_recycle(&self, _path: &Path) -> bool { false }
        fn recycle(&self, _paths: &[PathBuf]) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
            anyhow::bail!("trash not implemented on Linux yet")
        }
    }
    impl rf_core::recycle_bin::BinBackend for ShellBin {
        // (exact, not lower-cased: this file system tells case variants apart, and they are
        // different items in the trash)
        fn key(&self, parsing_path: &str) -> String { parsing_path.to_string() }
        fn list_keys(&self) -> anyhow::Result<Vec<String>> { list_keys_only() }
        fn delete_keys(&self, keys: &[String]) -> anyhow::Result<()> { delete_by_keys(keys) }
    }

    fn list_in(trash: Option<&Trash>) -> anyhow::Result<Vec<RecycleItem>> {
        let Some(t) = trash else { return Ok(Vec::new()) };
        Ok(t.list()?.into_iter().map(item_of).collect())
    }

    pub fn list() -> anyhow::Result<Vec<RecycleItem>> {
        list_in(trash().as_ref())
    }

    fn list_keys_only_in(trash: Option<&Trash>) -> anyhow::Result<Vec<String>> {
        Ok(list_in(trash)?.into_iter().map(|i| i.parsing_path).collect())
    }

    pub fn list_keys_only() -> anyhow::Result<Vec<String>> {
        list_keys_only_in(trash().as_ref())
    }

    fn attribute_survey_in(trash: Option<&Trash>) -> anyhow::Result<(usize, usize, usize, usize, usize)> {
        let items = list_in(trash)?;
        let folders = items.iter().filter(|i| i.is_dir).count();
        // (what the trash says an item is comes from the item itself: there is no shell attribute that could disagree)
        Ok((items.len(), folders, 0, folders, 0))
    }

    pub fn attribute_survey() -> anyhow::Result<(usize, usize, usize, usize, usize)> {
        attribute_survey_in(trash().as_ref())
    }

    fn restore_in(trash: Option<&Trash>, items: &[RecycleItem]) -> anyhow::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let Some(t) = trash else { anyhow::bail!("no trash folder") };
        let known = t.list()?;
        let wanted: Vec<TrashItem> = items
            .iter()
            .map(|i| {
                known
                    .iter()
                    .find(|k| parsing_key(&k.trashed_path) == i.parsing_path)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("{} is not in the bin", i.parsing_path))
            })
            .collect::<anyhow::Result<_>>()?;
        for (_, r) in t.restore(&wanted) {
            if let Err(e) = r {
                return Err(e.into());
            }
        }
        Ok(())
    }

    pub fn restore(items: &[RecycleItem]) -> anyhow::Result<()> {
        restore_in(trash().as_ref(), items)
    }

    fn delete_by_keys_in(trash: Option<&Trash>, keys: &[String]) -> anyhow::Result<()> {
        anyhow::ensure!(!keys.is_empty(), "no items to delete");
        let Some(t) = trash else { anyhow::bail!("no trash folder") };
        let wanted: Vec<TrashItem> = t
            .list()?
            .into_iter()
            .filter(|k| keys.iter().any(|key| parsing_key(&k.trashed_path) == *key))
            .collect();
        anyhow::ensure!(!wanted.is_empty(), "no item of the bin has that key");
        t.delete(&wanted)?;
        Ok(())
    }

    pub fn delete_by_keys(keys: &[String]) -> anyhow::Result<()> {
        delete_by_keys_in(trash().as_ref(), keys)
    }

    fn empty_in(trash: Option<&Trash>) -> anyhow::Result<()> {
        match trash {
            Some(t) => {
                t.empty()?;
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub fn empty(_confirm: bool) -> anyhow::Result<()> {
        empty_in(trash().as_ref())
    }

    fn info_in(trash: Option<&Trash>) -> anyhow::Result<(u64, u64)> {
        let items = list_in(trash)?;
        Ok((items.len() as u64, items.iter().map(|i| i.size).sum()))
    }

    pub fn info() -> anyhow::Result<(u64, u64)> {
        info_in(trash().as_ref())
    }

    pub fn in_bin(path: &Path) -> bool {
        in_bin_into(trash().as_ref(), path)
    }

    /// Puts back what a delete moved to the trash (the undo of a delete): each pair is (where it
    /// was, where the trash keeps it now). A file whose old place is taken again is left in the
    /// trash and reported in `taken`, never written over. `cancel` stops between two items.
    pub fn restore_moved(pairs: &[(PathBuf, PathBuf)], cancel: &dyn Fn() -> bool) -> Restored {
        let trash = rf_core::freedesktop_trash::Trash::from_env();
        restore_moved_into(trash.as_ref(), pairs, cancel)
    }

    fn restore_moved_into(trash: Option<&rf_core::freedesktop_trash::Trash>, pairs: &[(PathBuf, PathBuf)], cancel: &dyn Fn() -> bool) -> Restored {
        let mut out = Restored::default();
        for (orig, bin) in pairs {
            if cancel() {
                break;
            }
            if std::fs::symlink_metadata(bin).is_err() {
                out.gone += 1;
                continue;
            }
            if std::fs::symlink_metadata(orig).is_ok() {
                out.taken.push((orig.clone(), bin.clone()));
                continue;
            }
            let r = match trash {
                // the trash knows its record file and how to cross a file system
                Some(t) => t
                    .restore(&[rf_core::freedesktop_trash::TrashItem {
                        name: bin.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                        original_path: orig.clone(),
                        deletion_date: String::new(),
                        deleted_ms: 0,
                        size: 0,
                        trashed_path: bin.clone(),
                        is_dir: false,
                    }])
                    .pop()
                    .map(|(_, r)| r)
                    .unwrap_or_else(|| Err(std::io::Error::other("nothing to restore"))),
                None => crate::fileops::rename_no_replace(bin, orig).map(|()| orig.clone()),
            };
            match r {
                Ok(dest) => out.done.push((dest, bin.clone())),
                Err(e) => {
                    log::warn!("restore {}: {e}", orig.display());
                    out.taken.push((orig.clone(), bin.clone()));
                }
            }
        }
        out
    }

    pub fn cut(_items: &[RecycleItem]) -> anyhow::Result<()> { Ok(()) }
    pub fn drag_out(_owner: isize, _ui_thread: u32, _keys: &[String]) -> anyhow::Result<crate::dnd::DropEffect> {
        Ok(crate::dnd::DropEffect(0))
    }
    pub fn drop_into(_owner: isize, _dir: &Path, _bin_paths: &[PathBuf]) -> anyhow::Result<()> { Ok(()) }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-linux-recycle-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// Issue 3183: the bin's page listed nothing and its delete did nothing on Linux, although
        /// the freedesktop trash was already there. The page now lists, deletes and empties it.
        #[test]
        fn the_bin_lists_deletes_and_empties_what_the_trash_holds() {
            let d = scratch("bin-page");
            let trash = Trash::new(d.join("Trash"));
            let (a, b) = (d.join("a.txt"), d.join("b.txt"));
            std::fs::write(&a, b"aaa").unwrap();
            std::fs::write(&b, b"bb").unwrap();
            let ad = trash.trash(std::slice::from_ref(&a)).pop().unwrap().1.unwrap();
            let bd = trash.trash(std::slice::from_ref(&b)).pop().unwrap().1.unwrap();

            let listed = list_in(Some(&trash)).unwrap();
            assert_eq!(listed.len(), 2);
            assert!(listed.iter().any(|i| i.parsing_path == ad.to_string_lossy()), "the trash path is the item's key");
            let a_row = listed.iter().find(|i| i.parsing_path == ad.to_string_lossy()).unwrap();
            assert_eq!(a_row.original_location, d.to_string_lossy());
            assert_eq!(a_row.name, "a.txt", "the name shown is the original one, not the trash entry's");
            assert_eq!(list_keys_only_in(Some(&trash)).unwrap().len(), 2);
            assert_eq!(attribute_survey_in(Some(&trash)).unwrap(), (2, 0, 0, 0, 0));
            assert_eq!(info_in(Some(&trash)).unwrap(), (2, 5));
            assert!(in_bin_into(Some(&trash), &ad));
            assert!(!in_bin_into(Some(&trash), &d));

            delete_by_keys_in(Some(&trash), &[ad.to_string_lossy().into_owned()]).unwrap();
            assert!(!ad.exists(), "the deleted item is gone from the trash");
            assert_eq!(list_in(Some(&trash)).unwrap().len(), 1);

            empty_in(Some(&trash)).unwrap();
            assert!(list_in(Some(&trash)).unwrap().is_empty());
            assert!(!bd.exists());
            let _ = std::fs::remove_dir_all(&d);
        }

        /// The page's Restore puts the item back where it came from and drops its record.
        #[test]
        fn restoring_from_the_bin_puts_the_item_back() {
            let d = scratch("bin-restore");
            let trash = Trash::new(d.join("Trash"));
            let f = d.join("notes.txt");
            std::fs::write(&f, b"hello").unwrap();
            trash.trash(std::slice::from_ref(&f)).pop().unwrap().1.unwrap();
            let listed = list_in(Some(&trash)).unwrap();
            restore_in(Some(&trash), &listed).unwrap();
            assert_eq!(std::fs::read(&f).unwrap(), b"hello");
            assert!(trash.list().unwrap().is_empty(), "the record goes with it");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// `Report.txt` and `report.txt` in the trash are two items on Linux. Their keys used
        /// to be lower-cased into one, so deleting the one for good deleted both.
        #[test]
        fn deleting_one_case_variant_leaves_the_other() {
            let d = scratch("bin-case");
            let trash = Trash::new(d.join("Trash"));
            let (upper, lower) = (d.join("Report.txt"), d.join("report.txt"));
            std::fs::write(&upper, b"upper").unwrap();
            std::fs::write(&lower, b"lower").unwrap();
            trash.trash(std::slice::from_ref(&upper)).pop().unwrap().1.unwrap();
            trash.trash(std::slice::from_ref(&lower)).pop().unwrap().1.unwrap();

            let listed = list_in(Some(&trash)).unwrap();
            assert_eq!(listed.len(), 2);
            assert_ne!(listed[0].parsing_path, listed[1].parsing_path, "case variants keep different keys");
            let keys = list_keys_only_in(Some(&trash)).unwrap();
            assert_ne!(keys[0], keys[1]);
            let upper_row = listed.iter().find(|i| i.name == "Report.txt").unwrap().clone();
            delete_by_keys_in(Some(&trash), std::slice::from_ref(&upper_row.parsing_path)).unwrap();
            let left = list_in(Some(&trash)).unwrap();
            assert_eq!(left.len(), 1, "only the asked item went");
            assert_eq!(left[0].name, "report.txt");
            restore_in(Some(&trash), &left).unwrap();
            assert_eq!(std::fs::read(&lower).unwrap(), b"lower");
            assert!(!upper.exists());
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_name_that_is_not_utf8_keeps_a_key_of_its_own() {
            use std::os::unix::ffi::OsStrExt;
            let a = Path::new(std::ffi::OsStr::from_bytes(b"/Trash/files/a\xff.txt"));
            let b = Path::new(std::ffi::OsStr::from_bytes(b"/Trash/files/a\xfe.txt"));
            assert_eq!(a.to_string_lossy(), b.to_string_lossy(), "lossy text cannot tell them apart");
            assert_ne!(parsing_key(a), parsing_key(b));
            assert_eq!(parsing_key(Path::new("/Trash/files/Report.txt")), "/Trash/files/Report.txt", "a text path is its own key");
        }

        #[test]
        fn a_key_that_is_not_in_the_bin_is_an_error() {
            let d = scratch("bin-missing");
            let trash = Trash::new(d.join("Trash"));
            assert!(delete_by_keys_in(Some(&trash), &["/no/such/item".into()]).is_err());
            assert!(delete_by_keys_in(Some(&trash), &[]).is_err(), "nothing to delete is not a silent success");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn no_trash_folder_is_a_quiet_empty_bin() {
            assert!(list_in(None).unwrap().is_empty());
            assert_eq!(info_in(None).unwrap(), (0, 0));
            assert_eq!(attribute_survey_in(None).unwrap(), (0, 0, 0, 0, 0));
            assert!(!in_bin_into(None, Path::new("/x")));
            empty_in(None).unwrap();
            restore_in(None, &[]).unwrap();
        }

        #[test]
        fn undoing_a_delete_puts_the_file_back_and_clears_its_trash_record() {
            let d = scratch("undo");
            let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
            let f = d.join("notes.txt");
            std::fs::write(&f, b"hello").unwrap();
            let dest = trash.trash(std::slice::from_ref(&f)).pop().unwrap().1.unwrap();
            assert!(!f.exists() && dest.exists());
            let r = restore_moved_into(Some(&trash), &[(f.clone(), dest.clone())], &|| false);
            assert_eq!((r.done.len(), r.gone, r.taken.len()), (1, 0, 0));
            assert_eq!(std::fs::read(&f).unwrap(), b"hello");
            assert!(!dest.exists());
            assert!(trash.list().unwrap().is_empty(), "the .trashinfo record goes too");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_taken_place_is_reported_and_the_trash_entry_kept() {
            let d = scratch("undo-taken");
            let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
            let f = d.join("notes.txt");
            std::fs::write(&f, b"old").unwrap();
            let dest = trash.trash(std::slice::from_ref(&f)).pop().unwrap().1.unwrap();
            std::fs::write(&f, b"new").unwrap();
            let r = restore_moved_into(Some(&trash), &[(f.clone(), dest.clone())], &|| false);
            assert_eq!((r.done.len(), r.taken.len()), (0, 1));
            assert_eq!(std::fs::read(&f).unwrap(), b"new", "the file there is not written over");
            assert_eq!(std::fs::read(&dest).unwrap(), b"old");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_missing_trash_entry_is_counted_as_gone() {
            let d = scratch("undo-gone");
            let gone = d.join("Trash/files/notes.txt");
            let r = restore_moved_into(None, &[(d.join("notes.txt"), gone)], &|| false);
            assert_eq!((r.done.len(), r.gone, r.taken.len()), (0, 1, 0));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct Listing {
        pub skipped: usize,
        pub errors: usize,
    }

    pub fn items_by_keys(keys: &[String]) -> anyhow::Result<Vec<RecycleItem>> {
        let items = list()?;
        Ok(items.into_iter().filter(|i| keys.iter().any(|k| k == &i.parsing_path)).collect())
    }

    pub fn latest_item() -> anyhow::Result<Option<RecycleItem>> {
        let items = list()?;
        Ok(items.into_iter().max_by_key(|i| i.deleted_ms))
    }

    pub fn is_full() -> Option<bool> {
        list().ok().map(|v| !v.is_empty())
    }

    pub fn load_records(
        batch: usize,
        cancel: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<RecycleItem>),
    ) -> anyhow::Result<Listing> {
        let items = list()?;
        let step = batch.max(1);
        for chunk in items.chunks(step) {
            if cancel() {
                break;
            }
            on_batch(chunk.to_vec());
        }
        Ok(Listing::default())
    }
}

pub mod rotate {
    use std::path::Path;

    pub fn can_rotate(_p: &Path) -> bool { false }
    pub fn next_orientation(cur: u16, _clockwise: bool) -> u16 { cur }
    pub fn rotate(_path: &Path, _clockwise: bool) -> anyhow::Result<()> {
        anyhow::bail!("rotate not implemented on Linux yet")
    }
}

pub mod runcmd {
    //! Running the program of a command typed into the address field (issue 3204: on Linux a typed program did nothing).
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use rf_core::addrcmd::{self, CommandLine};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Found {
        pub exe: PathBuf,
        pub args: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Started { Yes, Declined, Pending, Failed(String) }

    /// Whether `p` is a file that can be run. On Unix that means a regular file with an
    /// execute bit: a script needs one too (Windows starts `.bat`/`.cmd` by their name).
    pub fn is_program_file(p: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    /// The folders a bare program name is looked for in: `PATH`, each folder once, empty
    /// entries left out (an empty entry would mean the open folder, which is not searched).
    pub fn search_dirs() -> Vec<PathBuf> {
        dirs_from_path(std::env::var_os("PATH").as_deref())
    }

    fn dirs_from_path(path: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for d in path.map(std::env::split_paths).into_iter().flatten() {
            // an entry may be quoted or hold a %VAR% (as Windows' PATH does)
            let d = PathBuf::from(addrcmd::expand_vars(d.to_string_lossy().trim_matches('"'), &|n| std::env::var(n).ok()));
            if !d.as_os_str().is_empty() && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        dirs
    }

    /// Looks for the program of the first reading that names one. `work_dir` is the folder a
    /// relative program with a folder part is taken from.
    pub fn find(readings: &[CommandLine], work_dir: &Path) -> Option<Found> {
        find_with(readings, work_dir, &search_dirs(), &is_program_file)
    }

    /// [`find`] with the world passed in (tests use folders they made themselves).
    ///
    /// A bare name (`htop`) is looked for in `dirs` only, never in the open folder: a file
    /// planted in a downloaded folder must not be started by typing a well-known name. A name
    /// with a folder part (`./tool`, `/usr/bin/tool`, `sub/tool`) is taken from there, and from
    /// nowhere else.
    pub fn find_with(readings: &[CommandLine], work_dir: &Path, dirs: &[PathBuf], exists: &dyn Fn(&Path) -> bool) -> Option<Found> {
        for r in readings {
            let program = addrcmd::expand_vars(r.program.trim(), &|n| std::env::var(n).ok());
            let program = addrcmd::expand_home(&program, &std::env::var("HOME").unwrap_or_default()).unwrap_or(program);
            if program.is_empty() {
                continue;
            }
            let hit = if program.contains('/') {
                let base = if Path::new(&program).is_absolute() { PathBuf::from(&program) } else { work_dir.join(&program) };
                exists(&base).then_some(base)
            } else {
                dirs.iter().map(|d| d.join(&program)).find(|p| exists(p))
            };
            if let Some(exe) = hit {
                return Some(Found { exe, args: r.args.clone() });
            }
        }
        None
    }

    /// Starts the program with the arguments as typed, in `work_dir`, and answers at once.
    /// A thread waits for it, so a program that has ended does not stay a zombie.
    pub fn start(found: &Found, work_dir: &Path) -> Started {
        let mut cmd = std::process::Command::new(&found.exe);
        cmd.args(crate::thumbnails::split_args(&found.args));
        if !work_dir.as_os_str().is_empty() {
            cmd.current_dir(work_dir);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Started::Yes
            }
            Err(e) => Started::Failed(e.to_string()),
        }
    }

    /// What the starting thread answered, or that it had not answered by `limit`.
    pub fn wait_for_start(rx: &std::sync::mpsc::Receiver<Result<(), (u32, String)>>, limit: Duration) -> Started {
        use std::sync::mpsc::RecvTimeoutError;
        match rx.recv_timeout(limit) {
            Ok(Ok(())) => Started::Yes,
            Ok(Err((_, message))) => Started::Failed(message),
            Err(RecvTimeoutError::Timeout) => Started::Pending,
            Err(RecvTimeoutError::Disconnected) => Started::Failed("the thread that starts programs ended without an answer".into()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-runcmd-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        fn cl(program: &str, args: &str) -> CommandLine {
            CommandLine { program: program.into(), args: args.into() }
        }

        fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt as _;
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        }

        #[test]
        fn only_an_executable_file_is_a_program() {
            let d = scratch("prog");
            let p = script(&d, "hello", "#!/bin/sh\nexit 0\n");
            assert!(is_program_file(&p), "an executable file is a program");
            let plain = d.join("notes.txt");
            std::fs::write(&plain, b"x").unwrap();
            assert!(!is_program_file(&plain), "no execute bit");
            assert!(!is_program_file(&d), "a folder is not a program");
            assert!(!is_program_file(&d.join("missing")));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn the_search_path_is_read_once_per_folder_and_without_empty_entries() {
            use std::ffi::OsStr;
            assert_eq!(dirs_from_path(Some(OsStr::new("/a:/b::/a"))), [PathBuf::from("/a"), PathBuf::from("/b")]);
            assert!(dirs_from_path(None).is_empty());
            let d = scratch("path");
            let quoted = format!("\"{}\"", d.display());
            assert_eq!(dirs_from_path(Some(OsStr::new(&quoted))), [d.clone()], "a quoted entry is still a folder");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_bare_name_is_found_on_the_search_path() {
            let d = scratch("bare");
            let p = script(&d, "mytool", "#!/bin/sh\nexit 0\n");
            let found = find_with(&[cl("mytool", "-x")], Path::new("/"), &[d.clone()], &|c: &Path| c.is_file());
            let found = found.expect("mytool is on the search path");
            assert_eq!(found.exe, p);
            assert_eq!(found.args, "-x");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_bare_name_is_not_taken_from_the_open_folder() {
            let work = scratch("work");
            let _ = script(&work, "planted", "#!/bin/sh\nexit 0\n");
            assert!(find_with(&[cl("planted", "")], &work, &[], &|c: &Path| c.is_file()).is_none(), "the open folder is not searched");
            let _ = std::fs::remove_dir_all(&work);
        }

        #[test]
        fn a_relative_program_is_taken_from_the_open_folder() {
            let d = scratch("rel");
            let sub = d.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            let p = script(&sub, "tool", "#!/bin/sh\nexit 0\n");
            let found = find_with(&[cl("sub/tool", "")], &d, &[], &|c: &Path| c.is_file()).expect("sub/tool is under the open folder");
            assert_eq!(found.exe, p);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn the_first_reading_that_names_a_program_wins() {
            let d = scratch("first");
            let _ = script(&d, "second", "#!/bin/sh\nexit 0\n");
            let found = find_with(&[cl("missing", ""), cl("second", "z")], Path::new("/"), &[d.clone()], &|c: &Path| c.is_file());
            assert_eq!(found.map(|f| f.args), Some("z".to_string()));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_started_program_runs_with_its_arguments_in_the_folder() {
            let d = scratch("start");
            let mark = d.join("mark.txt");
            let p = script(&d, "writer", "#!/bin/sh\nprintf %s \"$1\" > \"$2\"\n");
            let found = Found { exe: p, args: format!("hello \"{}\"", mark.display()) };
            assert!(matches!(start(&found, &d), Started::Yes));
            let mut waited = 0;
            while !mark.exists() && waited < 5_000 {
                std::thread::sleep(Duration::from_millis(20));
                waited += 20;
            }
            assert_eq!(std::fs::read_to_string(&mark).unwrap(), "hello");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn the_answer_of_the_starting_thread_is_read() {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(())).unwrap();
            assert!(matches!(wait_for_start(&rx, Duration::from_secs(1)), Started::Yes));

            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Err((1, "no".to_string()))).unwrap();
            assert!(matches!(wait_for_start(&rx, Duration::from_secs(1)), Started::Failed(m) if m == "no"));

            let (_tx, rx) = std::sync::mpsc::channel::<Result<(), (u32, String)>>();
            assert!(matches!(wait_for_start(&rx, Duration::from_millis(10)), Started::Pending));
        }
    }
}

pub mod runfind {
    pub use crate::runcmd::{Found, find, is_program_file, search_dirs};
}

pub mod shell {
    use std::path::{Path, PathBuf};

    pub fn ensure_com() {}
    pub fn mark_ui_thread() {}
    pub fn suppress_critical_error_dialogs() {}
    pub fn notify_updated(_dir: &Path) {}
    pub fn note_recent(_path: &Path) {}
    pub fn records_recent(_path: &Path) -> bool { false }
    pub fn set_terminal(_program: &str, _profile: &str, _args: Vec<String>) {}
    pub fn wt_arguments_for(_profile: &str) -> String { String::new() }
    pub fn wt_folder_misplaced(_args: &[String]) -> bool { false }
    pub fn is_windows_terminal(_program: &str) -> bool { false }
    /// The commands that hand a file, a folder or an address to the program the desktop chose for it, in the order tried:
    /// xdg-open on every desktop (it asks GNOME, KDE, Xfce and the others in their own way), GNOME's gio when xdg-utils is missing.
    const OPENERS: &[&[&str]] = &[&["xdg-open"], &["gio", "open"]];

    /// Opens a file, a folder or an address with what the desktop opens it with, as a double click in its own file manager does.
    /// Answers at once (many callers are on the interface thread): the opener runs on its own, and a failure it reports goes to the log.
    pub fn open(path: &Path) -> anyhow::Result<()> {
        let opener = OPENERS
            .iter()
            .find(|o| crate::on_path(o[0]))
            .ok_or_else(|| anyhow::anyhow!("nothing opens files here: neither xdg-open nor gio is installed (install xdg-utils)"))?;
        let args = opener[1..].iter().map(std::ffi::OsStr::new).chain(std::iter::once(path.as_os_str()));
        spawn_detached(Path::new(opener[0]), args, None)
    }
    pub fn open_with(_path: &Path) -> anyhow::Result<()> { anyhow::bail!("open_with not implemented on Linux yet") }
    pub fn open_with_dialog(_owner: isize, _path: &Path) -> anyhow::Result<()> {
        anyhow::bail!("open_with_dialog not implemented on Linux yet")
    }
    pub fn properties(_path: &Path) -> anyhow::Result<()> { Ok(()) }
    /// Starts a program with a command line of its own (split as a shell would, quotes kept together) in `dir`.
    pub fn run_program(program: &Path, args: &str, dir: Option<&Path>) -> anyhow::Result<()> {
        spawn_detached(program, crate::thumbnails::split_args(args), dir)
    }

    /// Starts `program` with `args` and answers at once. The child gets a process group of its own, so a Ctrl+C in the terminal
    /// rustyfiles was started from does not close what it opened, and no handle to our terminal; a thread waits for it, so an
    /// ended program is no zombie, and logs an exit that says it failed.
    pub(crate) fn spawn_detached<I, S>(program: &Path, args: I, dir: Option<&Path>) -> anyhow::Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;
        let mut cmd = std::process::Command::new(program);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        if let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
            cmd.current_dir(d);
        }
        let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("{}: {e}", program.display()))?;
        let name = program.display().to_string();
        std::thread::spawn(move || {
            if let Ok(status) = child.wait()
                && !status.success()
            {
                log::warn!("{name} ended with {status}");
            }
        });
        Ok(())
    }
    /// The terminal programs tried when `$TERMINAL` names none, in the order they are preferred: the desktop's own first,
    /// then the common ones.
    const TERMINALS: &[&str] = &["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "alacritty", "kitty", "wezterm", "foot", "xterm"];

    /// The terminal to start: `$TERMINAL` when it is set and installed (the user's own choice), else the first of
    /// [`TERMINALS`] that is. `installed` says whether a program is there (the tests give their own answer).
    pub fn terminal_program(wanted: Option<&str>, installed: &dyn Fn(&str) -> bool) -> Option<String> {
        let wanted = wanted.map(str::trim).filter(|w| !w.is_empty());
        if let Some(w) = wanted
            && installed(w)
        {
            return Some(w.to_string());
        }
        TERMINALS.iter().find(|t| installed(t)).map(|t| t.to_string())
    }

    /// How a terminal is told to open in `dir`: the arguments that name the folder, for the ones that do not keep the
    /// working directory they are started in (a running GNOME Terminal or Konsole reuses its own window and ignores it).
    /// A program we know nothing special about gets none: it is started in the folder and opens there.
    pub fn terminal_args(program: &str, dir: &Path) -> Vec<String> {
        let d = dir.to_string_lossy().into_owned();
        match Path::new(program).file_name().and_then(|n| n.to_str()).unwrap_or(program) {
            "gnome-terminal" | "xfce4-terminal" => vec!["--working-directory".into(), d],
            "konsole" => vec!["--workdir".into(), d],
            "wezterm" => vec!["start".into(), "--cwd".into(), d],
            "kitty" => vec!["--directory".into(), d],
            "alacritty" => vec!["--working-directory".into(), d],
            "foot" => vec!["--working-directory".into(), d],
            _ => Vec::new(),
        }
    }

    pub fn open_terminal(dir: &Path) -> anyhow::Result<()> {
        let wanted = std::env::var("TERMINAL").ok();
        let installed = |p: &str| if p.contains('/') { Path::new(p).is_file() } else { crate::on_path(p) };
        let program = terminal_program(wanted.as_deref(), &installed).ok_or_else(|| anyhow::anyhow!("no terminal found (set $TERMINAL)"))?;
        let mut child = std::process::Command::new(&program)
            .args(terminal_args(&program, dir))
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow::anyhow!("{program}: {e}"))?;
        // reaped on a thread of its own, so a terminal that stays open is no zombie of this window
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    pub fn open_terminal_admin(_dir: &Path) -> anyhow::Result<()> {
        anyhow::bail!("open_terminal_admin not implemented on Linux yet")
    }
    pub fn resolve_shell_path(_s: &str) -> Option<PathBuf> { None }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-shell-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// A script that writes its arguments, one per line, and the folder it runs in to `out`.
        fn recorder(dir: &Path, out: &Path) -> PathBuf {
            let p = dir.join("recorder");
            std::fs::write(&p, format!("#!/bin/sh\npwd > '{}'\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\n", out.display(), out.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        }

        fn wait_for(p: &Path) -> String {
            for _ in 0..250 {
                if let Ok(s) = std::fs::read_to_string(p)
                    && s.lines().count() > 1
                {
                    return s;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("{} was not written", p.display());
        }

        #[test]
        fn a_program_runs_with_its_quoted_arguments_in_the_folder() {
            let d = scratch("run");
            let out = d.join("out.txt");
            let prog = recorder(&d, &out);
            let work = d.join("work dir");
            std::fs::create_dir_all(&work).unwrap();
            run_program(&prog, r#"one "two words" 'three'"#, Some(&work)).unwrap();
            let got = wait_for(&out);
            let lines: Vec<&str> = got.lines().collect();
            assert_eq!(lines, [work.to_str().unwrap(), "one", "two words", "three"]);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_file_with_quotes_in_its_name_reaches_the_program_whole() {
            let d = scratch("openin");
            let out = d.join("out.txt");
            let prog = recorder(&d, &out);
            let file = d.join(r#"a "quoted" name's.txt"#);
            std::fs::write(&file, b"x").unwrap();
            crate::openrules::open_in(prog.to_str().unwrap(), &file).unwrap();
            let got = wait_for(&out);
            let lines: Vec<&str> = got.lines().collect();
            assert_eq!(lines, [d.to_str().unwrap(), file.to_str().unwrap()]);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_missing_program_is_an_error_at_once() {
            let err = run_program(Path::new("/nonexistent/rf-no-such-program"), "", None).unwrap_err();
            assert!(err.to_string().contains("rf-no-such-program"), "{err}");
        }


        #[test]
        fn the_users_terminal_wins_and_then_the_desktops() {
            let there = |p: &str| ["my-term", "konsole", "xterm"].contains(&p);
            assert_eq!(terminal_program(Some("my-term"), &there).as_deref(), Some("my-term"));
            // one that is not installed is passed over
            assert_eq!(terminal_program(Some("gone"), &there).as_deref(), Some("konsole"));
            assert_eq!(terminal_program(Some("  "), &there).as_deref(), Some("konsole"));
            assert_eq!(terminal_program(None, &there).as_deref(), Some("konsole"));
            // the desktop's own comes before the rest of the list
            assert_eq!(terminal_program(None, &|p| p == "xterm" || p == "x-terminal-emulator").as_deref(), Some("x-terminal-emulator"));
            assert_eq!(terminal_program(Some("konsole"), &|_| false), None);
        }

        #[test]
        fn the_folder_is_named_the_way_each_terminal_takes_it() {
            let d = Path::new("/tmp/a folder");
            assert_eq!(terminal_args("gnome-terminal", d), ["--working-directory", "/tmp/a folder"]);
            assert_eq!(terminal_args("/usr/bin/konsole", d), ["--workdir", "/tmp/a folder"]);
            assert_eq!(terminal_args("wezterm", d), ["start", "--cwd", "/tmp/a folder"]);
            assert_eq!(terminal_args("alacritty", d), ["--working-directory", "/tmp/a folder"]);
            // a terminal we know nothing special about opens where it is started
            assert_eq!(terminal_args("xterm", d), Vec::<String>::new());
        }

        #[test]
        fn open_terminal_starts_it_in_the_folder() {
            let d = scratch("terminal");
            let dir = d.join("work");
            std::fs::create_dir_all(&dir).unwrap();
            let mark = d.join("mark");
            let script = d.join("gnome-terminal");
            std::fs::write(&script, format!("#!/bin/sh\nprintf \"%s|%s\\n\" \"$PWD\" \"$*\" > {}\n", mark.display())).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let old = std::env::var_os("TERMINAL");
            // SAFETY: this test is the only one that sets TERMINAL, and it puts back what was there before it ends
            unsafe { std::env::set_var("TERMINAL", &script) };
            open_terminal(&dir).unwrap();
            let mut text = String::new();
            for _ in 0..200 {
                if let Ok(t) = std::fs::read_to_string(&mark) {
                    text = t;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            unsafe {
                match old {
                    Some(v) => std::env::set_var("TERMINAL", v),
                    None => std::env::remove_var("TERMINAL"),
                }
            }
            let (pwd, args) = text.trim().split_once('|').unwrap();
            assert_eq!(std::fs::canonicalize(pwd).unwrap(), std::fs::canonicalize(&dir).unwrap());
            assert_eq!(args, format!("--working-directory {}", dir.display()));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    pub fn is_inalterm(_program: &str) -> bool { false }
    pub fn is_inalterm_selected() -> bool { false }
    pub fn run_elevated(_program: &std::path::Path, _args: &[String], _dir: &std::path::Path) -> anyhow::Result<()> {
        anyhow::bail!("starting a program as administrator is not supported on Linux")
    }
}

pub mod single_instance {
    use std::time::Duration;

    pub enum Role {
        Primary(InstanceGuard),
        Forwarded,
    }

    pub struct InstanceGuard;
    pub struct Presence;

    pub fn session_id() -> u32 { 0 }
    pub fn instance_name() -> String { "rustyfiles".into() }
    pub fn announce(_what: &str) -> Option<Presence> { Some(Presence) }
    pub fn is_announced(_what: &str) -> bool { false }
    pub fn wait_until_gone(_what: &str) -> bool { true }
    pub fn acquire(_message: &str) -> Role { Role::Primary(InstanceGuard) }
    // The other programs (DirectLook, the dock's search) talk over the same kind of socket as the file manager's own launches
    // (`handover`): one per program and user in $XDG_RUNTIME_DIR, a line over and "ok" back. Issue 2: as stubs, Space in rustyfiles
    // never reached DirectLook, and a second DirectLook started for every file.

    /// The first copy of `app` takes its socket; a later one hands `message` to it and is told to end.
    pub fn acquire_app(app: &str, message: &str) -> Role {
        match crate::handover::send_line(app, message, Duration::from_secs(2)) {
            Some(true) => Role::Forwarded,
            _ => {
                crate::handover::bind(app);
                Role::Primary(InstanceGuard)
            }
        }
    }
    /// Whether a running `app` took the line.
    pub fn send_to(app: &str, message: &str) -> bool { crate::handover::send_line(app, message, Duration::from_secs(2)) == Some(true) }
    pub fn serve(on_message: impl Fn(String) + Send + Sync + 'static) { serve_app(&instance_name(), on_message) }
    /// Every line that comes to `app`'s socket, on a thread of its own; the socket is made here when `acquire_app` did not.
    pub fn serve_app(app: &str, on_message: impl Fn(String) + Send + Sync + 'static) {
        crate::handover::serve_with(app, &crate::handover::OPEN, move |m, ack| {
            on_message(m);
            ack.done();
        });
    }
    pub fn runs_elevated_elsewhere(_app: &str) -> bool { false }
    pub fn elevated_copy_runs() -> bool { false }
    pub fn notice(_title: &str, _text: &str) {}

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_line_reaches_the_program_that_serves_it() {
            let app = format!("rf-test-look-{}", std::process::id());
            assert!(!send_to(&app, "x"), "nobody serves it yet");
            assert!(matches!(acquire_app(&app, "first"), Role::Primary(_)));
            let (tx, rx) = std::sync::mpsc::channel();
            serve_app(&app, move |m| {
                let _ = tx.send(m);
            });
            assert!(send_to(&app, "hello"));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "hello");
            assert!(matches!(acquire_app(&app, "second"), Role::Forwarded));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "second");
            crate::handover::unbind(&app);
        }
    }

    pub fn wait_for_process(_pid: u32) -> bool { false }
}

pub mod sta {
    pub fn run(f: impl FnOnce(isize) + Send + 'static) { std::thread::spawn(move || f(0)); }
    pub fn run_drag(f: impl FnOnce(isize) + Send + 'static) { std::thread::spawn(move || f(0)); }
    pub fn run_preview(f: impl FnOnce(isize) + Send + 'static) { std::thread::spawn(move || f(0)); }
    pub fn run_clipboard(f: impl FnOnce(isize) + Send + 'static) { std::thread::spawn(move || f(0)); }
    pub fn run_menu(f: impl FnOnce(isize) + Send + 'static) { std::thread::spawn(move || f(0)); }
    pub fn call<R: Send + 'static>(limit: std::time::Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(f()); });
        rx.recv_timeout(limit).ok()
    }
}

pub mod thumbs {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    #[derive(Clone)]
    pub struct Bgra {
        pub width: u32,
        pub height: u32,
        pub data: Vec<u8>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind { Icon, Thumbnail, ThumbnailOnly }

    pub fn has_provider(ext: &str) -> bool { crate::thumbnails::has_provider(ext) }
    pub fn stand_in(_is_dir: bool, _ext: &str) -> PathBuf { PathBuf::new() }
    pub fn keep_gdiplus_alive() {}
    // (Windows keeps a program's old icon after it is replaced; nothing of the kind is kept here)
    pub fn refresh_pictures_of(_dir: &Path) {}
    pub fn has_own_picture(_name: &str) -> bool { false }
    pub fn folder_has_own_icon(_attrs: u32) -> bool { false }
    pub fn has_unique_icon(_ext: &str) -> bool { false }
    pub fn picture_only(path: &Path, size: u32) -> Option<Bgra> { crate::thumbnails::thumbnail(path, size) }
    pub fn get_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
        // (a file type's icon is the app's own on Linux, from its icon set: only a file's own picture is made here)
        if kind == Kind::Icon {
            anyhow::bail!("no file icons from the system on Linux");
        }
        crate::thumbnails::thumbnail(path, size).ok_or_else(|| anyhow::anyhow!("no thumbnail"))
    }

    #[derive(Clone)]
    pub struct Request {
        pub key: u64,
        pub path: PathBuf,
        pub size: u32,
        pub kind: Kind,
        pub urgent: bool,
        pub fit: Option<u32>,
        pub keep_icon: bool,
    }

    impl Request {
        pub fn new(key: u64, path: PathBuf, size: u32, kind: Kind) -> Self {
            Self { key, path, size, kind, urgent: false, fit: None, keep_icon: false }
        }
    }

    pub struct Response {
        pub key: u64,
        pub image: Option<Arc<Bgra>>,
        pub dropped: bool,
        pub waited: Duration,
        pub took: Duration,
        pub urgent: bool,
    }

    type Queue = Arc<(parking_lot::Mutex<Vec<(Request, std::time::Instant)>>, parking_lot::Condvar)>;

    /// Workers for thumbnails. The newest requests go first (they are the rows the user looks at now), an `urgent` one (the
    /// preview of the file just selected) before them all; the workers run at a lower priority (nice 10), so a folder of large
    /// pictures never slows the window down.
    pub struct ThumbPool {
        queue: Queue,
        on_done: Arc<dyn Fn(Response) + Send + Sync>,
    }

    /// Requests waiting past this many: the oldest half (scrolled away) is dropped and told, to be asked again when seen.
    const BACKLOG: usize = 512;

    impl ThumbPool {
        pub fn with_priority(workers: usize, _foreground: bool, on_done: impl Fn(Response) + Send + Sync + 'static) -> Self {
            Self::new(workers, on_done)
        }
        pub fn new(workers: usize, on_done: impl Fn(Response) + Send + Sync + 'static) -> Self {
            let queue: Queue = Arc::new(Default::default());
            let on_done: Arc<dyn Fn(Response) + Send + Sync> = Arc::new(on_done);
            for i in 0..workers.max(1) {
                let (queue, on_done) = (queue.clone(), on_done.clone());
                let _ = std::thread::Builder::new().name(format!("rf-thumb-{i}")).spawn(move || {
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
                    loop {
                        let (req, queued) = {
                            let mut q = queue.0.lock();
                            loop {
                                if let Some(i) = q.iter().rposition(|(r, _)| r.urgent) {
                                    break q.remove(i);
                                }
                                if let Some(x) = q.pop() {
                                    break x;
                                }
                                queue.1.wait(&mut q);
                            }
                        };
                        let started = std::time::Instant::now();
                        let image = get_image(&req.path, req.fit.unwrap_or(req.size), req.kind).ok().map(Arc::new);
                        on_done(Response { key: req.key, image, dropped: false, waited: started - queued, took: started.elapsed(), urgent: req.urgent });
                    }
                });
            }
            Self { queue, on_done }
        }
        pub fn request(&self, req: Request) {
            let mut q = self.queue.0.lock();
            let dropped: Vec<(Request, std::time::Instant)> = if q.len() >= BACKLOG { q.drain(0..BACKLOG / 2).collect() } else { Vec::new() };
            q.push((req, std::time::Instant::now()));
            drop(q);
            self.queue.1.notify_one();
            for (d, at) in dropped {
                (self.on_done)(Response { key: d.key, image: None, dropped: true, waited: at.elapsed(), took: Duration::ZERO, urgent: d.urgent });
            }
        }
        pub fn clear(&self) { self.queue.0.lock().clear(); }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_pool_answers_every_request() {
            let d = std::env::temp_dir().join(format!("rf-thumbpool-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join("a.txt-not-a-picture");
            std::fs::write(&p, b"x").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let tx = parking_lot::Mutex::new(tx);
            let pool = ThumbPool::new(2, move |r| {
                let _ = tx.lock().send(r.key);
            });
            for k in 0..5 {
                pool.request(Request::new(k, p.clone(), 96, Kind::Thumbnail));
            }
            let mut got: Vec<u64> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
            got.sort();
            assert_eq!(got, vec![0, 1, 2, 3, 4]);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

pub mod toast_post {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    pub struct Button {
        pub label: String,
        pub argument: String,
    }

    pub struct Toast<'a> {
        pub tag: &'a str,
        pub title: &'a str,
        pub lines: &'a [&'a str],
        pub launch: &'a str,
        pub buttons: &'a [Button],
        pub stays: bool,
    }

    // The desktop's own notifications (any freedesktop notification daemon: mako, dunst, swaync, GNOME's, KDE's) through
    // notify-send, which waits for a click and prints the chosen action. Issue 2: as a stub Ferry's "Accept?" question and its
    // "received" note never showed on Linux. notify-send rather than a D-Bus crate: no new dependency, and libnotify is on
    // practically every desktop.

    /// The notifications on screen, by tag, with the id the daemon gave them (to close or replace them).
    static SHOWN: parking_lot::Mutex<Vec<(String, u32)>> = parking_lot::Mutex::new(Vec::new());

    pub fn available() -> bool { crate::on_path("notify-send") }

    pub fn show(_app_id: &str, toast: &Toast<'_>, on_activate: impl Fn(String) + Send + Sync + 'static) -> anyhow::Result<()> {
        let mut cmd = Command::new("notify-send");
        cmd.args(["--app-name=rustyfiles", "--icon=rustyfiles", "--print-id"]);
        // (one that asks stays until answered, as the Windows toast with scenario "reminder" does)
        cmd.arg(if toast.stays { "--expire-time=0" } else { "--expire-time=8000" });
        if let Some(id) = id_of(toast.tag) {
            cmd.arg(format!("--replace-id={id}"));
        }
        let mut arguments = Vec::new();
        if !toast.launch.is_empty() {
            // ("default" is the click on the notification itself)
            cmd.arg("--action=default=Open");
            arguments.push(("default".to_string(), toast.launch.to_string()));
        }
        for (i, b) in toast.buttons.iter().enumerate() {
            cmd.arg(format!("--action=b{i}={}", b.label));
            arguments.push((format!("b{i}"), b.argument.clone()));
        }
        cmd.arg(toast.title).arg(toast.lines.join("\n"));
        let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let out = child.stdout.take().ok_or_else(|| anyhow::anyhow!("notify-send: no output"))?;
        let tag = toast.tag.to_string();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(out).lines();
            // first the id, then (after a click) the action's name
            if let Some(Ok(id)) = lines.next()
                && let Ok(id) = id.trim().parse::<u32>()
            {
                let mut shown = SHOWN.lock();
                shown.retain(|(t, _)| *t != tag);
                shown.push((tag.clone(), id));
            }
            let chosen = lines.next().and_then(Result::ok);
            let _ = child.wait();
            SHOWN.lock().retain(|(t, _)| *t != tag);
            if let Some(argument) = chosen.and_then(|c| arguments.into_iter().find(|(n, _)| *n == c.trim()).map(|(_, a)| a)) {
                on_activate(argument);
            }
        });
        Ok(())
    }

    fn id_of(tag: &str) -> Option<u32> { SHOWN.lock().iter().find(|(t, _)| t == tag).map(|(_, id)| *id) }

    /// Takes the notification away (the question was answered in the window, or the other side stopped waiting).
    pub fn remove(_app_id: &str, tag: &str) {
        let Some(id) = id_of(tag) else { return };
        let _ = Command::new("gdbus")
            .args([
                "call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications",
                "--method", "org.freedesktop.Notifications.CloseNotification",
            ])
            .arg(id.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub mod tree_watch {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct TreeWatch;
    #[derive(Debug, Clone, Default)]
    pub struct TreeChanges {
        pub paths: Vec<PathBuf>,
        pub rescan: bool,
    }

    pub fn watch_tree(_dir: &Path, _debounce: Duration, _on_change: impl Fn(TreeChanges) + Send + Sync + 'static) -> anyhow::Result<TreeWatch> {
        Ok(TreeWatch)
    }
}

pub mod volume {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Default)]
    pub struct VolumeInfo {
        pub root: PathBuf,
        pub label: String,
        pub filesystem: String,
        pub serial: u32,
        pub total: u64,
        pub free: u64,
        pub drive_type: String,
    }

    impl VolumeInfo {
        pub fn serial_string(&self) -> String { format!("{:08X}", self.serial) }
    }

    pub fn drive_type_name(_t: u32) -> &'static str { "Fixed" }
    pub fn volume_info(root: &Path) -> anyhow::Result<VolumeInfo> {
        let v = crate::devices::scan().into_iter().filter(|v| v.mount.as_ref().is_some_and(|m| root.starts_with(m))).max_by_key(|v| v.mount.as_ref().map_or(0, |m| m.as_os_str().len()));
        let (free, total) = crate::devices::free_and_total(root).unwrap_or((0, 0));
        let serial = v.as_ref().map_or(0, |v| u32::from_str_radix(&v.uuid.replace('-', "").chars().take(8).collect::<String>(), 16).unwrap_or(0));
        let drive_type = match &v { Some(v) if v.network => "Network", Some(v) if v.removable => "Removable", _ => "Fixed" };
        Ok(VolumeInfo { root: root.to_path_buf(), label: v.as_ref().map(|v| v.label.clone()).unwrap_or_default(), filesystem: v.map(|v| v.fs).unwrap_or_default(), serial, total, free, drive_type: drive_type.into() })
    }
    pub fn set_label(_root: &Path, _label: &str) -> std::io::Result<()> { Ok(()) }
    pub fn bitlocker_state(_letter: char) -> Option<u32> { None }
    pub fn bitlocker_locked(_letter: char) -> bool { false }
    pub fn bitlocker_unlock_prompt(_letter: char) -> std::io::Result<()> { Ok(()) }
    pub fn removable_drives() -> Vec<(char, String)> {
        crate::drives::list_drives().into_iter().filter(|d| d.kind == crate::drives::DriveKind::Removable).map(|d| (d.letter, d.display_name())).collect()
    }
    pub fn eject(drive_letter: char) -> anyhow::Result<()> { crate::devices::eject(drive_letter) }
}

pub mod watch {
    use std::path::Path;
    use std::time::Duration;

    /// Keeps the watch alive (crate::inotify); drop to stop.
    pub struct DirWatch(#[allow(dead_code)] crate::inotify::Watch);
    #[derive(Debug, Clone, Default)]
    pub struct Changes {
        pub names: Vec<String>,
        pub rescan: bool,
    }

    pub fn watch_dir(dir: &Path, debounce: Duration, on_change: impl Fn() + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
        Ok(DirWatch(crate::inotify::watch(dir, debounce, move |_| on_change())?))
    }
    pub fn watch_dir_tree(dir: &Path, debounce: Duration, on_change: impl Fn() + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
        watch_dir(dir, debounce, on_change)
    }
    pub fn watch_dir_changes(dir: &Path, debounce: Duration, on_change: impl Fn(Changes) + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
        Ok(DirWatch(crate::inotify::watch(dir, debounce, move |b| on_change(Changes { names: b.names, rescan: b.rescan }))?))
    }
}

pub mod wide {
    use std::ffi::OsStr;
    use std::path::Path;

    pub fn wide<S: AsRef<OsStr>>(s: S) -> Vec<u16> {
        s.as_ref().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect()
    }
    pub fn from_wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
    pub fn long_path(p: &Path) -> Vec<u16> { wide(p) }
    pub fn shell_name<S: AsRef<OsStr>>(s: S) -> Vec<u16> { wide(s) }
}

pub mod window {
    pub fn hide(_hwnd: isize) {}
    // (no window queue to look into: a close is never seen as pending, PR 3709)
    pub fn close_pending(_hwnd: isize) -> bool { false }
    pub fn set_topmost(_hwnd: isize, _on: bool) -> anyhow::Result<()> { Ok(()) }
    pub fn is_topmost(_hwnd: isize) -> bool { false }
    pub fn app_in_front() -> bool { true }
    pub fn rect(_hwnd: isize) -> Option<([i32; 4], bool)> { None }
    pub fn place(_hwnd: isize, _r: [i32; 4]) {}
    pub fn place_quietly(_hwnd: isize, _r: [i32; 4]) {}
    pub fn other_window_at_cursor(_own: isize) -> bool { false }
    pub fn root_window_at(_own: isize, _x: i32, _y: i32) -> Option<(isize, (i32, i32))> { None }
    pub fn is_minimized(_hwnd: isize) -> bool { false }
    pub fn maximize(_hwnd: isize) {}
    pub fn set_min_size(_hwnd: isize, _size: Option<(u16, u16)>) {}
    pub fn set_app_id(_id: &str) {}
    pub fn set_rounded_no_border(_hwnd: isize) {}
    pub fn set_border_color(_hwnd: isize, _colorref: u32) {}
    pub fn set_dark_mode(_hwnd: isize, _dark: bool) {}
    // Linux stub for the Windows-only no-activate click handling; there is no activation to suppress here.
    pub fn answer_no_activate(_hwnd: isize) {}
    pub fn set_system_corners(_hwnd: isize) {}
    pub fn set_small_corners(_hwnd: isize) {}
    pub fn set_round_corners(_hwnd: isize) {}
    pub fn set_owner(_hwnd: isize, _owner: isize) {}
    pub fn raise_above_owner(_hwnd: isize) {}
    pub fn owner_chain_topmost(_hwnd: isize) -> bool { false }
    pub fn enable(_hwnd: isize) {}
    pub fn hand_foreground(_owner: isize) {}
    pub fn bring_to_front(_hwnd: isize) {}
    pub fn bring_to_front_quietly(_hwnd: isize) {}
    pub fn is_foreground(_hwnd: isize) -> bool { true }
    pub fn screen_color(_hwnd: isize, _x: i32, _y0: i32, _y1: i32) -> Option<[u8; 3]> { None }
    pub fn describe(_hwnd: isize) -> String { String::new() }
    pub fn owner_of(_hwnd: isize) -> isize { 0 }
    pub fn is_above(_a: isize, _b: isize) -> Option<bool> { None }
    pub fn exists(_hwnd: isize) -> bool { false }
    pub fn foreground() -> isize { 0 }
    pub fn set_cloaked(_hwnd: isize, _cloaked: bool) {}
    pub fn set_click_through(_hwnd: isize) {}
    pub fn rect_of(_hwnd: isize) -> Option<[i32; 4]> { None }
    pub fn look_active(_hwnd: isize) {}
    pub fn reveal_workspace(_hwnd: isize) {}
    pub fn scale_at_screen(_x: i32, _y: i32) -> f32 { 1.0 }
    pub fn raise_no_activate(_hwnd: isize) {}
    pub fn root_window_at_screen_excluding(_x: i32, _y: i32, _skip: isize) -> isize { 0 }
}
