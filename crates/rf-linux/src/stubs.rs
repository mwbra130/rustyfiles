//! Clean no-op / data-only Linux stubs for Windows-specific shell, registry, COM, and Explorer modules.
#![allow(dead_code, unused_variables)]

pub mod activate {
    use std::time::Duration;
    pub const ACTIVATION_WAIT: Duration = Duration::from_millis(600);
    pub fn packaged(_aumid: &str, _args: &str) -> anyhow::Result<()> { Ok(()) }
}

pub mod app_icon {
    use std::path::PathBuf;
    pub fn candidates() -> Vec<PathBuf> { Vec::new() }
    pub fn apply(_wanted: Option<&str>) -> usize { 0 }
    pub fn points_at_us(_target: &str) -> bool { false }
    pub fn apply_to_windows(_wanted: Option<&str>) -> usize { 0 }
}

pub mod apps_direct {}

pub mod appvolume {
    pub fn wheel_lines() -> u32 { 3 }
    pub fn notches_of_lines(lines: f32, lines_per_notch: u32) -> f32 {
        lines / lines_per_notch.max(1) as f32
    }
}

pub mod bench {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub enum AppKind {
        Rustyfiles,
        Explorer,
        Files,
        FilePilot,
        Arke,
        ExplorerPlusPlus,
        DoubleCommander,
        Sigma,
        WinRust,
    }
    impl AppKind {
        pub fn name(self) -> &'static str {
            match self {
                AppKind::Rustyfiles => "rustyfiles",
                AppKind::Explorer => "Explorer",
                AppKind::Files => "Files",
                AppKind::FilePilot => "File Pilot",
                AppKind::Arke => "Arke",
                AppKind::ExplorerPlusPlus => "Explorer++",
                AppKind::DoubleCommander => "Double Commander",
                AppKind::Sigma => "Sigma",
                AppKind::WinRust => "WinRust",
            }
        }
        pub fn titles_its_folder(self) -> bool { true }
        pub fn opens_a_folder(self) -> bool { !matches!(self, AppKind::Sigma) }
    }

    #[derive(Debug, Clone)]
    pub struct App {
        pub kind: AppKind,
        pub exe: PathBuf,
        pub env: Vec<(String, String)>,
    }

    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    pub struct OpenResult {
        pub settled_ms: f64,
        pub window_ms: f64,
        pub cpu_ms: f64,
        pub ram: u64,
        pub peak_ram: u64,
        #[serde(default)]
        pub private: u64,
        #[serde(default)]
        pub private_ws: u64,
        pub shared: bool,
        pub timed_out: bool,
        pub changes: Vec<f64>,
        pub process: String,
        #[serde(default, skip_serializing)]
        pub pid: u32,
    }

    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    pub struct Machine {
        pub cpu: String,
        pub cores: u32,
        pub ram_gb: u32,
        pub windows: String,
        pub disk: String,
    }

    #[derive(Debug, Clone)]
    pub struct Picture {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
        pub png: Vec<u8>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct InProcess {
        pub ms: f64,
        pub cpu_ms: f64,
        pub extra_mb: f64,
    }

    pub fn detect() -> Vec<App> { Vec::new() }
    pub fn machine(_test_dir: &Path) -> Machine {
        Machine {
            cpu: String::new(),
            cores: std::thread::available_parallelism().map_or(4, |n| n.get() as u32),
            ram_gb: 0,
            windows: "Linux".into(),
            disk: String::new(),
        }
    }
    pub fn measure_open(_app: &App, _folder: &Path, _timeout: Duration, _cancel: &AtomicBool) -> anyhow::Result<OpenResult> {
        anyhow::bail!("benchmark not supported on Linux")
    }
    pub fn shell_copy_quiet(sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<()> {
        crate::fileops::shell_copy(sources, dest_dir, 0)
    }
    pub fn shell_delete_quiet(_paths: &[PathBuf], _recycle: bool) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
        anyhow::bail!("not supported on Linux")
    }
    pub fn shell_move_quiet(_sources: &[PathBuf], _dest_dir: &Path) -> anyhow::Result<()> {
        anyhow::bail!("not supported on Linux")
    }
    pub fn render_card(_svg: &str, _scale: f32, _fonts: &'static [&'static [u8]]) -> anyhow::Result<Picture> {
        anyhow::bail!("not supported")
    }
    pub fn close_test_windows() -> usize { 0 }
    pub fn end_process(_pid: u32, _exe: &Path) -> bool { false }
    pub fn exe_version(_exe: &Path) -> Option<String> { None }
    pub fn measure_in_process<T>(f: impl FnOnce() -> T) -> (T, InProcess) {
        let t0 = std::time::Instant::now();
        let v = f();
        (v, InProcess { ms: t0.elapsed().as_secs_f64() * 1000.0, cpu_ms: 0.0, extra_mb: 0.0 })
    }
}

pub mod cert {
    use std::path::Path;
    #[derive(Debug, Clone, Default)]
    pub struct CertInfo {
        pub subject: String,
        pub issuer: String,
        pub not_before: i64,
        pub not_after: i64,
    }
    pub fn info(_path: &Path) -> Option<CertInfo> { None }
}

pub mod compat {
    use std::path::Path;
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Mode { Win95, Win98, WinXpSp2, WinXpSp3, Vista, VistaSp1, VistaSp2, Win7, Win8 }
    impl Mode {
        pub const ALL: [Mode; 9] = [Mode::Win95, Mode::Win98, Mode::WinXpSp2, Mode::WinXpSp3, Mode::Vista, Mode::VistaSp1, Mode::VistaSp2, Mode::Win7, Mode::Win8];
        pub fn layer(self) -> &'static str { "" }
        pub fn label(self) -> &'static str { "" }
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Color { C256, C16Bit }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Dpi { Application, System, SystemEnhanced }
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Compat {
        pub mode: Option<Mode>,
        pub color: Option<Color>,
        pub res_640: bool,
        pub disable_fso: bool,
        pub run_as_admin: bool,
        pub register_restart: bool,
        pub legacy_icc: bool,
        pub dpi: Option<Dpi>,
        pub other: Vec<String>,
    }
    pub fn read(_exe: &Path) -> Compat { Compat::default() }
    pub fn read_all_users(_exe: &Path) -> Compat { Compat::default() }
    pub fn write(_exe: &Path, _c: &Compat) -> anyhow::Result<()> { Ok(()) }
}

pub mod ctxmenu {
    use std::path::{Path, PathBuf};
    pub const MAX_DEFERRED: usize = 4;

    #[derive(Clone)]
    pub struct ShellIcon {
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
        pub monochrome: bool,
    }

    #[derive(Clone)]
    pub struct ShellItem {
        pub id: u32,
        pub label: String,
        pub hint: Option<String>,
        pub mnemonic: Option<char>,
        pub verb: String,
        pub icon: Option<ShellIcon>,
        pub enabled: bool,
        pub checked: bool,
        pub separator: bool,
        pub children: Vec<ShellItem>,
        pub deferred: Option<u8>,
    }

    pub const MENU_NEW_FOLDER: u32 = 5;
    pub const MENU_NEW_TEXT: u32 = 6;

    #[derive(Clone)]
    pub struct ExtraItem {
        pub id: u32,
        pub label: String,
        pub enabled: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MenuOutcome {
        Dismissed,
        Rename,
        Invoked(String),
        Custom(u32),
        OpenLocation(PathBuf),
        NewFolder,
        NewFile(PathBuf),
    }

    #[derive(Clone)]
    pub enum ShellTarget {
        Items(Vec<PathBuf>),
        One(PathBuf),
        Background(PathBuf),
        Desktop(PathBuf),
    }

    pub fn parse_label(s: &str) -> (String, Option<String>, Option<char>) {
        (s.replace('&', ""), None, None)
    }
    pub fn readable_label(label: &str) -> &str {
        label
    }
    pub fn build(_owner: isize, _target: &ShellTarget, _extended: bool) -> anyhow::Result<(u64, Vec<ShellItem>)> {
        Ok((0, Vec::new()))
    }
    pub fn build_deferring(_owner: isize, _target: &ShellTarget) -> anyhow::Result<(u64, Vec<ShellItem>)> {
        Ok((0, Vec::new()))
    }
    pub fn fill_deferred(_session: u64) -> anyhow::Result<Vec<(u8, Vec<ShellItem>)>> {
        Ok(Vec::new())
    }
    pub fn invoke(_owner: isize, _session: u64, _id: u32, _screen: (i32, i32)) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn release(_session: u64) {}
    pub fn invoke_verb(_owner: isize, _target: &ShellTarget, _verb: &str, _screen: (i32, i32)) -> anyhow::Result<()> {
        Ok(())
    }
    pub type HiddenLabelFilter = dyn Fn(&str) -> bool + Send;
    pub fn show_for_items(_owner: isize, _paths: &[PathBuf], _pt: (i32, i32), _extended: bool, _extras: &[ExtraItem], _hidden: Option<&HiddenLabelFilter>) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn show_for_one(_owner: isize, _path: &Path, _pt: (i32, i32), _extended: bool, _extras: &[ExtraItem], _hidden: Option<&HiddenLabelFilter>) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn show_for_background(_owner: isize, _dir: &Path, _pt: (i32, i32), _extended: bool, _extras: &[ExtraItem], _hidden: Option<&HiddenLabelFilter>) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn show_simple(_owner: isize, _pt: (i32, i32), _extras: &[ExtraItem]) -> Option<u32> {
        None
    }
}

pub mod default_fm {
    use std::path::PathBuf;

    pub const APP_NAME: &str = "rustyfiles";
    pub const CLASSES: &str = "";

    #[derive(Debug, Clone)]
    pub struct OtherHandler {
        pub command: String,
        pub program: Option<PathBuf>,
        pub program_exists: bool,
    }

    // The default file manager on Linux is the program of `inode/directory` in mimeapps.list, set with `xdg-mime` (issue 2).
    pub const DESKTOP_ID: &str = "com.rustyfiles.linux.desktop";

    /// What the entries written for one user used to say as well; see [`entry_text`].
    const WINDOW_CLASS_LINE: &str = "StartupWMClass=com.rustyfiles.linux\n";

    fn query() -> Option<String> {
        let out = std::process::Command::new("xdg-mime").args(["query", "default", "inode/directory"]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
    pub fn is_enabled(_classes: &str) -> bool { query().is_some_and(|d| d == DESKTOP_ID) }

    fn installed_entry() -> bool {
        let mut roots = vec![dirs::data_dir().unwrap_or_default()];
        let sys = crate::openwith::xdg_list("XDG_DATA_DIRS", "/usr/local/share:/usr/share");
        roots.extend(sys.split(':').map(PathBuf::from));
        roots.iter().any(|d| d.join("applications").join(DESKTOP_ID).is_file())
    }

    /// `exe` as the program of an `Exec` key: in quotes only when the path has a character the Desktop Entry Specification reserves.
    /// `xdg-mime` takes the quotes for a part of the name (xdg-utils issue 151), finds no such program and answers with another file
    /// manager, so the switch in Settings went back to off. A path with a space still meets that: without quotes nothing could start it.
    fn exec_program(exe: &str) -> String {
        if exe.contains(|c: char| c.is_whitespace() || "\"'\\><~|&;$*?#()`".contains(c)) { format!("\"{exe}\"") } else { exe.to_string() }
    }

    /// The desktop entry, written for this user when no package installed one (a build run from its folder).
    /// It names no `StartupWMClass`: the package's own `rustyfiles.desktop` names it, and with two entries claiming the window GNOME
    /// took this one, so a pinned rustyfiles got a second icon in the dock. Alone, this entry is found by its file name, which is the
    /// window's app id.
    pub fn entry_text(exe: &str) -> String {
        let program = exec_program(exe);
        format!(
            "[Desktop Entry]\nType=Application\nName=RustyFiles\nGenericName=File Manager\nExec={program} %U\nIcon=rustyfiles\nTerminal=false\nCategories=System;FileTools;FileManager;Utility;Core;\nMimeType=inode/directory;\n"
        )
    }

    pub fn enable(exe: &str, _classes: &str) -> anyhow::Result<()> {
        let appimage = std::env::var("APPIMAGE").ok().filter(|v| !v.is_empty());
        let launch = appimage.as_deref().unwrap_or(exe);
        if appimage.is_some() || !installed_entry() {
            let dir = dirs::data_dir().ok_or_else(|| anyhow::anyhow!("no data folder"))?.join("applications");
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(DESKTOP_ID), entry_text(launch))?;
        }
        let ok = std::process::Command::new("xdg-mime")
            .args(["default", DESKTOP_ID, "inode/directory"])
            .status()
            .map_err(|e| anyhow::anyhow!("xdg-mime (xdg-utils) could not be started: {e}"))?
            .success();
        anyhow::ensure!(ok, "xdg-mime could not set the default file manager");
        let _ = crate::dbus::filemanager1::install_service(launch);
        crate::dbus::filemanager1::sync_registration(true);
        Ok(())
    }

    /// mimeapps.list without us as the program of `inode/directory`: our name leaves the line, another program's stays, and a
    /// line left empty goes.
    pub fn without_us(text: &str) -> String {
        let mut out = String::new();
        for line in text.lines() {
            if let Some(list) = line.trim().strip_prefix("inode/directory=").filter(|l| l.split(';').any(|d| d == DESKTOP_ID)) {
                let rest: Vec<&str> = list.split(';').filter(|d| !d.is_empty() && *d != DESKTOP_ID).collect();
                if rest.is_empty() {
                    continue;
                }
                out.push_str(&format!("inode/directory={};\n", rest.join(";")));
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    pub fn disable(_classes: &str) -> anyhow::Result<()> {
        crate::dbus::filemanager1::remove_service();
        crate::dbus::filemanager1::sync_registration(false);
        let Some(path) = dirs::config_dir().map(|d| d.join("mimeapps.list")) else { return Ok(()) };
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
        let new = without_us(&text);
        if new != text {
            std::fs::write(&path, new)?;
        }
        Ok(())
    }
    /// At a start: an entry an older version wrote for this user still claims the window (see [`entry_text`]) or has its program in
    /// quotes it does not need (see [`exec_program`]). Only those change.
    pub fn heal(_exe: &str, _classes: &str) -> bool {
        let Some(entry) = dirs::data_dir().map(|d| d.join("applications").join(DESKTOP_ID)) else { return false };
        drop_window_class(&entry) | drop_exec_quotes(&entry)
    }
    pub(crate) fn drop_window_class(entry: &std::path::Path) -> bool {
        let Ok(text) = std::fs::read_to_string(entry) else { return false };
        text.contains(WINDOW_CLASS_LINE) && std::fs::write(entry, text.replace(WINDOW_CLASS_LINE, "")).is_ok()
    }
    pub(crate) fn drop_exec_quotes(entry: &std::path::Path) -> bool {
        let Ok(text) = std::fs::read_to_string(entry) else { return false };
        let Some(exe) = text.lines().find_map(|l| l.strip_prefix("Exec=\"")?.strip_suffix("\" %U")) else { return false };
        let new = text.replace(&format!("Exec=\"{exe}\" %U"), &format!("Exec={} %U", exec_program(exe)));
        new != text && std::fs::write(entry, new).is_ok()
    }
    pub fn add_archives(_exe: &str, _classes: &str) -> bool { false }
    pub fn set_app_icon(_icon: Option<&str>, _classes: &str) -> bool { false }
    pub fn set_menu_icon(_icon: Option<&str>, _classes: &str) -> bool { false }
    pub fn forwarded_recently(_arg: &str) -> bool { false }
    pub fn note_forward(_arg: &str) {}
    pub fn other_folder_handler(_classes: &str) -> Option<OtherHandler> { None }
    pub fn other_copy(_exe: &str, _classes: &str) -> Option<OtherHandler> { None }
    pub fn take_over_folders(exe: &str, classes: &str) -> anyhow::Result<()> { enable(exe, classes) }
    pub fn is_shell_place(_arg: &str) -> bool { false }
    pub fn open_place_in_explorer(_arg: &str) -> bool { false }
}

pub mod desktop {
    pub mod cover {
        pub fn is_cover(_hwnd: isize) -> bool { false }
        pub fn activate(_hwnd: isize) {}
    }
    pub mod binwatch {
        use std::path::PathBuf;
        pub fn existing_bin_dirs() -> Vec<PathBuf> { Vec::new() }
    }
    pub mod explorer_icons {
        use std::path::Path;
        pub fn show_back_now() -> bool { false }
        pub fn recover(_record: &Path) {}
        pub fn opacity() -> f32 { 1.0 }
    }
    pub mod regnotify {
        use std::sync::Arc;
        pub struct RegWatch;
        pub fn watch_keys_with(_keys: &[&'static str], _subtree: bool, _on_change: Arc<dyn Fn(&'static str) + Send + Sync>) -> RegWatch {
            RegWatch
        }
    }
    pub mod shared_delete {
        pub const ARG: &str = "--delete-shared-desktop";
        pub fn helper_main(_args: &[String]) -> i32 { 0 }
    }
}

pub mod desktop_colour {
    use std::path::Path;
    pub fn give_back(_dir: &Path) -> bool { false }
}

pub mod dialog_reg {
    pub const CLASSES: &str = "";
    pub const DLL_NAME: &str = "rustyfiles_dialog.so";
    pub fn is_enabled(_classes: &str) -> bool { false }
    pub fn any_ours(_classes: &str) -> bool { false }
    pub fn enable(_dll: &str, _classes: &str) -> anyhow::Result<()> { Ok(()) }
    pub fn disable(_classes: &str) -> anyhow::Result<()> { Ok(()) }
    pub fn point_to(_dll: &str, _classes: &str) -> bool { false }
    pub fn drop_dangling(_classes: &str) -> bool { false }
    pub fn registered_paths(_classes: &str) -> Vec<String> { Vec::new() }
}

pub mod dnd {
    use std::path::{Path, PathBuf};
    use crate::fileops::Transfer;
    pub fn default_transfer(sources: &[PathBuf], dest_dir: &Path, ctrl: bool, shift: bool) -> Transfer {
        if ctrl && !shift {
            return Transfer::Copy;
        }
        if shift && !ctrl {
            return Transfer::Move;
        }
        use std::os::unix::fs::MetadataExt;
        let same_dev = sources.first().and_then(|s| std::fs::metadata(s).ok()).zip(std::fs::metadata(dest_dir).ok())
            .is_some_and(|(a, b)| a.dev() == b.dev());
        if same_dev { Transfer::Move } else { Transfer::Copy }
    }
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct DropEffect(pub u32);
    pub fn drag_asked() {}
    pub fn our_drag_running() -> bool { false }
    pub fn drag_out(_owner: isize, _ui_thread: u32, _paths: &[PathBuf]) -> anyhow::Result<DropEffect> { Ok(DropEffect(0)) }
    pub fn drag_out_with_picture(_owner: isize, _ui_thread: u32, _paths: &[PathBuf], _picture: Option<(crate::thumbs::Bgra, (i32, i32))>, _copy_only: bool) -> anyhow::Result<DropEffect> { Ok(DropEffect(0)) }
    pub fn drag_out_copy_only(_owner: isize, _ui_thread: u32, _paths: &[PathBuf]) -> anyhow::Result<DropEffect> { Ok(DropEffect(0)) }
    pub fn mark_copy_only(_items: &[PathBuf], _for_how_long: std::time::Duration) {}
    pub fn drag_out_deferred(
        _owner: isize,
        _ui_thread: u32,
        _members: Vec<PathBuf>,
        _ready: std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>,
        _cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> anyhow::Result<DropEffect> {
        Ok(DropEffect(0))
    }
    pub fn drag_out_large(_owner: isize, _ui_thread: u32, _members: Vec<PathBuf>) -> anyhow::Result<DropEffect> { Ok(DropEffect(0)) }
    pub fn is_invalid_drop(sources: &[PathBuf], dest: &Path) -> bool {
        if sources.is_empty() {
            return true;
        }
        sources.iter().any(|s| dest == s || dest.starts_with(s) || s.parent() == Some(dest))
    }
    pub fn is_invalid_drop_as(sources: &[PathBuf], dest: &Path, kind: Transfer) -> bool {
        if sources.is_empty() {
            return true;
        }
        if sources.iter().any(|s| dest == s || dest.starts_with(s)) {
            return true;
        }
        kind == Transfer::Move && sources.iter().all(|s| s.parent() == Some(dest))
    }
    pub fn set_plain_drag(_mode: u8) {}
    pub fn sweep_drag_images() {}
}

pub mod dock {
    pub fn foreground_root() -> isize { 0 }

    pub mod island {
        use super::layout::Rect;
        pub fn make_island(_hwnd: isize) -> anyhow::Result<()> { Ok(()) }
        pub fn make_popup(_hwnd: isize) -> anyhow::Result<()> { Ok(()) }
        pub fn place(_hwnd: isize, _r: Rect) -> bool { false }
        pub fn raise(_hwnd: isize) {}
        pub fn is_above(_above: isize, _below: isize) -> bool { false }
        pub fn set_visible(_hwnd: isize, _visible: bool) {}
        pub fn rect(_hwnd: isize) -> Option<Rect> { None }
    }

    pub mod startlist {
        use std::cmp::Ordering;
        pub fn compare(a: &str, b: &str, _turkish: bool) -> Ordering {
            a.to_lowercase().cmp(&b.to_lowercase())
        }
    }

    pub mod layout {
        pub const LEFT_CENTRE_SPACE: f32 = 34.0;
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum DockEdge { #[default] Bottom, Top, Left, Right }
        impl DockEdge {
            pub fn is_vertical(self) -> bool { matches!(self, DockEdge::Left | DockEdge::Right) }
        }
        #[derive(Debug, Clone, Copy, Default)]
        pub struct Rect { pub left: i32, pub top: i32, pub right: i32, pub bottom: i32 }
        impl Rect {
            pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
                Self { left, top, right, bottom }
            }
            pub fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
                Self { left: x, top: y, right: x + w, bottom: y + h }
            }
            pub fn width(&self) -> i32 { self.right - self.left }
            pub fn height(&self) -> i32 { self.bottom - self.top }
            pub fn contains(&self, x: i32, y: i32) -> bool {
                x >= self.left && x < self.right && y >= self.top && y < self.bottom
            }
        }
        pub fn set_radius(_r: f32) {}
        pub fn set_panel_radius(_r: f32) {}
        pub fn set_field_radius(_r: u8) {}
        pub fn set_edge_gap(_g: f32) {}
        pub fn set_icon_gap(_g: f32) {}
        pub fn margin_bottom() -> f32 { 4.0 }
    }
    pub mod magnify {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum Strength { Off, Subtle, #[default] Full }
    }
    pub mod monitors {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum AppsWhere { #[default] Everywhere, WindowMonitor }
        pub fn monitor_of_window(_hwnd: isize) -> Option<isize> { None }
    }
    pub mod panel {
        use super::layout::Rect;
        pub fn any_button_down() -> bool { false }
        pub fn cursor() -> Option<(i32, i32)> { None }
        pub fn menu_orphaned(_outside: bool, _front_is_ours: bool, _ms: u64) -> bool { false }
        pub fn show_at(_hwnd: isize, _r: Rect) -> bool { false }
        pub fn hide(_hwnd: isize) {}
    }
    pub mod preview {
        pub fn set_size(_scale: f32) {}
    }
    pub mod spring {
        pub fn curve_with(t: f32, _bounce: f32) -> f32 {
            let x = t.clamp(0.0, 1.0);
            1.0 - (1.0 - x).powi(3)
        }
    }
    pub mod startrecent {
        use std::path::PathBuf;
        // (Linux: the folder of the desktop's recently-used.xbel, watched so Home's Recent follows it)
        pub fn recent_dir() -> Option<PathBuf> { crate::recent::dir() }
        /// Whether the system keeps a list of recent items. Home's note for "off" sends the user to Windows Settings, which is
        /// no advice on Linux, where the desktop's programs write `recently-used.xbel` themselves: the note stays away.
        pub fn recent_tracking_on() -> bool { true }
    }
    pub mod startuser {
        pub fn current_sid() -> Option<String> { None }
    }
    pub mod status_order {
        pub const DEFAULT: &[&str] = &[];
    }
    pub mod fullscreen {
        pub fn on_monitor(_monitor: super::layout::Rect) -> bool { false }
        pub fn set_ignored_apps(_list: &str) {}
        pub fn is_capture_overlay(_hwnd: isize) -> bool { false }
        pub fn is_capture_window(_hwnd: isize) -> bool { false }
        pub fn foreground_is_fullscreen() -> bool { false }
    }
    pub mod startapps {
        use std::path::{Path, PathBuf};
        pub fn launch(_app: &crate::apps::App) -> anyhow::Result<()> {
            anyhow::bail!("not supported on Linux")
        }
        pub fn location(_app: &crate::apps::App) -> Option<PathBuf> { None }
        pub fn launch_as_admin(_app: &crate::apps::App) -> anyhow::Result<()> {
            anyhow::bail!("not supported on Linux")
        }
        pub fn can_run_as_admin(_aumid: &str) -> bool { true }
        pub fn can_run_as_admin_known(_aumid: &str) -> Option<bool> { None }
        pub fn launch_file_as_admin(_path: &Path) -> anyhow::Result<()> {
            anyhow::bail!("not supported on Linux")
        }
        pub fn is_cancelled(_e: &anyhow::Error) -> bool { false }
    }
    pub mod dragkeys {
        pub fn escape_down() -> bool { false }
    }
    pub mod thin {
        pub const INTENT_SLACK: f32 = 5.0;
        pub const INTENT_MS: u64 = 50;
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct Intent {
            rest: Option<(i32, i32, u64)>,
        }
        impl Intent {
            pub fn inside(&mut self, now: u64, x: i32, y: i32, slack: i32) -> bool {
                match self.rest {
                    Some((rx, ry, since)) if (x - rx).abs() <= slack && (y - ry).abs() <= slack => {
                        now.saturating_sub(since) >= INTENT_MS
                    }
                    _ => {
                        self.rest = Some((x, y, now));
                        false
                    }
                }
            }
            pub fn outside(&mut self) {
                self.rest = None;
            }
        }
    }
}

pub mod engine_guard {
    pub fn shell_present() -> bool { true }
    pub fn not_run_without_shell(_name: &str) -> bool { false }
}

pub mod ethernet {}

pub mod everything {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    pub fn available() -> bool { false }
    pub fn folder_sizes(_dirs: &[PathBuf]) -> HashMap<PathBuf, u64> { HashMap::new() }
    pub fn forget(_parent: &Path) {}
    pub fn search(_pattern: &str, _dirs_only: bool, _max: usize) -> Vec<(PathBuf, bool)> { Vec::new() }
}

/// "Continue" on a folder that answers "Access denied" goes through icacls and Windows' prompt (issue 2723): never offered here.
pub mod grant_access {
    use std::path::Path;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Outcome { Done, Declined, Failed }
    pub fn offered_for(_dir: &Path) -> bool { false }
    pub fn grant_read(_dir: &Path) -> Outcome { Outcome::Failed }
}

pub mod explorer_catch {
    use std::path::PathBuf;
    use std::time::Duration;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Caught {
        pub folder: PathBuf,
        pub selected: Option<PathBuf>,
    }

    pub fn set(_on: bool, _cb: impl Fn(Caught) + Send + 'static) {}
    pub fn quiet_for(_d: Duration) {}
    pub fn args_for(_c: &Caught) -> Vec<String> { Vec::new() }
}

pub mod extpin {}

pub mod folder_custom {
    use std::path::Path;
    #[derive(Debug, Clone, Default)]
    pub struct FolderIcon {
        pub file: String,
        pub index: i32,
    }
    pub fn expand_env(s: &str) -> String { s.to_string() }
    pub fn folder_icon(_dir: &Path) -> Option<(String, i32)> { None }
    pub fn folder_icon_info(_dir: &Path) -> Option<FolderIcon> { None }
    pub fn pick_icon(_owner: isize, _file: &str, _index: i32) -> Option<(String, i32)> { None }
    pub fn set_folder_icon(_dir: &Path, _icon: Option<(&str, i32)>) -> anyhow::Result<()> { Ok(()) }
    pub fn folder_tags(_dir: &Path) -> Vec<String> { Vec::new() }
    pub fn set_folder_tags(_dir: &Path, _tags: &[String]) -> anyhow::Result<()> { Ok(()) }
    pub fn icon_on_another_computer(_icon: &Path, _from: Option<&Path>) -> bool { false }
}

pub mod ftp {
    use std::path::Path;
    pub fn is_ftp(p: &Path) -> bool {
        let s = p.to_string_lossy().to_ascii_lowercase();
        s.starts_with("ftp://") || s.starts_with("ftps://")
    }
    pub fn is_remote(p: &Path) -> bool {
        is_ftp(p) || crate::sftp::is_sftp(p)
    }
    pub fn list(_url: &str) -> anyhow::Result<Vec<rf_core::Entry>> { anyhow::bail!("FTP not enabled yet") }
    pub fn list_or_ask(url: &str) -> anyhow::Result<Vec<rf_core::Entry>> { list(url) }
    #[derive(Debug, Clone)]
    pub struct Question {
        pub url: String,
        pub server: String,
        pub user: Option<String>,
        pub refused: Option<String>,
    }
    impl Question {
        pub fn decode(_error: &str, _url: &str) -> Option<Question> { None }
    }
    pub fn set_login(_url: &str, _user: String, _password: String) {}
    pub fn download(_url: &str, _dest: &Path) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn download_into(_url: &str, _is_dir: bool, _dest_dir: &Path) -> std::io::Result<std::path::PathBuf> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP not enabled yet"))
    }
    pub fn upload(_src: &Path, _url: &str) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn upload_tree(_src: &Path, _url: &str) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn delete(_url: &str, _is_dir: bool) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn make_dir(_url: &str, _name: &str) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn rename(_url: &str, _new_name: &str) -> anyhow::Result<()> { anyhow::bail!("FTP not enabled yet") }
    pub fn wininet_message(e: &anyhow::Error) -> String { e.to_string() }
}

pub mod glass {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum CaptureMode { #[default] Off, Affinity, Legacy }
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub enum GlassState { #[default] Off, Starting, Running, Failed(String) }
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct LookParams {
        pub frost: f32,
        pub tint: f32,
        pub refraction: f32,
        pub saturation: f32,
    }
    impl LookParams {
        pub const DEFAULT: Self = Self { frost: 0.0, tint: 0.0, refraction: 0.0, saturation: 1.0 };
    }
    pub fn capture_mode() -> CaptureMode { CaptureMode::Off }
    pub fn state(_hwnd: isize) -> GlassState { GlassState::Off }
    pub fn attach(_hwnd: isize, _dark: bool) -> bool { false }
    pub fn detach(_hwnd: isize) {}
    pub fn set_opening(_hwnd: isize, _on: bool) {}
    pub fn warm() {}
    pub fn set_dark(_hwnd: isize, _dark: bool) {}
    pub fn set_look(_look: LookParams) {}
    pub fn set_freezable(_hwnd: isize, _on: bool) {}
    pub fn set_freeze_when_behind(_on: bool) {}
    pub fn set_flat_maximized(_on: bool) {}
    pub fn set_tint_opacity_override(_opacity: Option<f32>) {}
    pub fn pointer_over(_hwnd: isize) {}
}

pub mod hotkey {
    pub const DOUBLE_CTRL: &str = "ctrl ctrl";
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum HotkeyError {
        Invalid,
        Taken,
    }
    impl std::fmt::Display for HotkeyError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{self:?}")
        }
    }
    impl std::error::Error for HotkeyError {}
    pub fn set_handler(_f: impl Fn() + Send + 'static) {}
    pub fn set(_keys: Option<&str>) -> Result<(), HotkeyError> { Ok(()) }
    pub fn set_second_handler(_f: impl Fn() + Send + 'static) {}
    pub fn set_second(_keys: Option<&str>) -> Result<(), HotkeyError> { Ok(()) }
}

pub mod inputlang {
    pub const SETTINGS_ARG: &str = "--ime-settings";
    pub fn settings_helper_main(_args: &[String]) -> i32 { 0 }
}

pub mod internet_shortcut {
    use std::path::Path;
    #[derive(Debug, Clone, Default)]
    pub struct InternetShortcut {
        pub url: String,
        pub icon: Option<(String, i32)>,
    }
    pub fn read(path: &Path) -> Result<InternetShortcut, String> {
        let txt = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut url = String::new();
        let mut icon_file = None;
        let mut icon_index = 0;
        for line in txt.lines() {
            let trimmed = line.trim();
            if let Some(u) = trimmed.strip_prefix("URL=") {
                url = u.trim().to_string();
            } else if let Some(f) = trimmed.strip_prefix("IconFile=") {
                let f = f.trim();
                if !f.is_empty() {
                    icon_file = Some(f.to_string());
                }
            } else if let Some(i) = trimmed.strip_prefix("IconIndex=") {
                icon_index = i.trim().parse::<i32>().unwrap_or(0);
            }
        }
        Ok(InternetShortcut { url, icon: icon_file.map(|f| (f, icon_index)) })
    }
    pub fn save(path: &Path, _shortcut: &InternetShortcut, url: &str, icon: Option<(&str, i32)>) -> Result<InternetShortcut, String> {
        let mut body = format!("[InternetShortcut]\nURL={url}\n");
        if let Some((file, index)) = icon {
            body.push_str(&format!("IconFile={file}\nIconIndex={index}\n"));
        }
        std::fs::write(path, body).map_err(|e| e.to_string())?;
        Ok(InternetShortcut { url: url.to_string(), icon: icon.map(|(f, i)| (f.to_string(), i)) })
    }
}

pub mod journal {}

pub mod jumplist {
    use std::path::{Path, PathBuf};
    pub const NEW_WINDOW_ARG: &str = "--new-window";
    pub type Category = (String, Vec<(String, PathBuf)>);
    pub fn set(_exe: &Path, _tasks: &[(&str, &str)], _categories: &[Category]) -> anyhow::Result<()> { Ok(()) }
}

pub mod jumplists {}

pub mod keys {
    pub fn shift_down() -> bool { false }
    pub fn left_button_down() -> bool { false }
    pub fn let_go_of_stale_modifiers() -> bool { false }
    pub fn shifted_char(_vk: u16) -> Option<String> { None }
    pub fn unshifted_char(_vk: u16) -> Option<String> { None }
}

pub mod libraries {
    use std::path::PathBuf;
    #[derive(Debug, Clone)]
    pub struct Library {
        pub file: PathBuf,
        pub name: String,
        pub folders: Vec<PathBuf>,
        pub default_save: Option<PathBuf>,
    }
    pub fn list() -> Vec<Library> { Vec::new() }
    pub fn load(_path: &std::path::Path) -> Option<Library> { None }
}

pub mod localized {
    use std::path::{Path, PathBuf};
    pub fn expand_env(s: &str) -> String { s.to_string() }
    pub fn is_network(p: &Path) -> bool { crate::drives::is_network_path(p) }
    pub fn is_known(_p: &Path) -> bool { false }
    // (a network place GVfs connected is "docs on nas" in the breadcrumb and the tab title, not its mount folder's
    // "smb-share:server=nas,share=docs")
    pub fn folder_label(p: &Path, _attrs: Option<u32>) -> Option<std::sync::Arc<str>> { crate::gvfs::mount_label(p).or_else(|| crate::kio::mount_label(p)).map(Into::into) }
    pub fn label_if_known(p: &Path) -> Option<std::sync::Arc<str>> { crate::gvfs::mount_label(p).or_else(|| crate::kio::mount_label(p)).map(Into::into) }
    pub fn warm<I: IntoIterator<Item = PathBuf>>(_dirs: I) -> usize { 0 }
}

pub mod menu_theme {
    pub fn set_wanted(_dark: Option<bool>) {}
    pub fn follow(_hwnd: isize) {}
}

pub mod mft {}

pub mod nameindex {
    use std::path::PathBuf;
    pub fn default_excluded_names() -> &'static [&'static str] {
        &[".git", "node_modules", "target", ".cache", "__pycache__"]
    }
    pub fn set_excluded(dirs: &[PathBuf]) { crate::indexer::set_excluded(dirs); }
    /// (none to switch off: what else is left out is KDE's setting)
    pub fn optional_excluded_names() -> &'static [&'static str] { &[] }
    pub fn set_let_in(_names: &[String]) {}
}

pub mod neighbours {
    pub const ARG: &str = "--open-with-folder";
    pub fn helper_main() -> i32 { 0 }
    pub fn opens_in_packaged_app(_p: &std::path::Path) -> bool { false }
    pub fn sort_property(_k: rf_core::sort::SortKey) -> &'static str { "" }
    pub fn launch(_file: &std::path::Path, _prop: &str, _all: bool) -> anyhow::Result<()> { Ok(()) }
}

pub mod netprobe {}

pub mod network {
    use std::path::{Path, PathBuf};
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LinkType { Wifi, Ethernet, Other }
    #[derive(Debug, Clone)]
    pub struct Share {
        pub name: String,
        pub remark: String,
        pub printer: bool,
    }
    pub fn server_root(p: &Path) -> Option<String> { crate::gvfs::server_root(p) }
    pub fn shares(server: &str) -> std::io::Result<Vec<Share>> {
        crate::gvfs::shares(server, None, std::time::Duration::from_secs(30))
            .map(|shares| shares.into_iter().map(|name| Share { name, remark: String::new(), printer: false }).collect())
    }
    /// The link toward the outside and its rate in Mbit/s, as on Windows: the interface of the default route
    /// (/proc/net/route), Wi-Fi when it has a `wireless` folder in sysfs (its transmit rate from `iw`), else Ethernet's
    /// `speed`. Issue 2: Ferry's speed estimate had no link to start from on Linux.
    pub fn lan_link() -> Option<(LinkType, u32)> {
        let routes = std::fs::read_to_string("/proc/net/route").ok()?;
        let iface = default_route(&routes)?;
        let sys = Path::new("/sys/class/net").join(&iface);
        if sys.join("wireless").exists() {
            let out = std::process::Command::new("iw").args(["dev", &iface, "link"]).output().ok()?;
            return wifi_rate(&String::from_utf8_lossy(&out.stdout)).map(|m| (LinkType::Wifi, m));
        }
        let mbps = std::fs::read_to_string(sys.join("speed")).ok()?.trim().parse::<i64>().ok().filter(|m| *m > 0)?;
        let kind = if sys.join("device").exists() { LinkType::Ethernet } else { LinkType::Other };
        Some((kind, mbps.min(i64::from(u32::MAX)) as u32))
    }
    /// The interface of the first default route (destination 0.0.0.0) in /proc/net/route's text.
    fn default_route(table: &str) -> Option<String> {
        table.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>()).find(|f| f.len() > 2 && f[1] == "00000000").map(|f| f[0].to_string())
    }
    /// "tx bitrate: 135.0 MBit/s ..." in `iw dev <if> link`'s text, in whole Mbit/s.
    fn wifi_rate(text: &str) -> Option<u32> {
        let rest = text.lines().find_map(|l| l.trim().strip_prefix("tx bitrate:"))?;
        let m = rest.split_whitespace().next()?.parse::<f32>().ok()?;
        (m >= 1.).then_some(m as u32)
    }
    #[cfg(test)]
    #[test]
    fn the_link_is_read_from_the_route_table_and_iw() {
        let table = "Iface\tDestination\tGateway\tFlags\nwlp3s0\t0044A8C0\t00000000\t0001\nwlp3s0\t00000000\t0144A8C0\t0003\n";
        assert_eq!(default_route(table).as_deref(), Some("wlp3s0"));
        assert_eq!(default_route("Iface\tDestination\n"), None);
        assert_eq!(wifi_rate("Connected to x\n\trx bitrate: 150.0 MBit/s\n\ttx bitrate: 135.0 MBit/s MCS 6\n"), Some(135));
        assert_eq!(wifi_rate("Not connected.\n"), None);
    }
    /// Linux: the network places GVfs has connected ("docs on nas"), in the sidebar's Network section.
    pub fn network_shortcuts() -> Vec<(String, PathBuf)> { [crate::gvfs::mounts(), crate::kio::mounts()].concat() }
    pub fn map_drive_dialog(_owner: isize) {}
    pub fn map_share_dialog(_owner: isize, _share: &str) {}
    /// Windows' `\\server\share`: a path here is never one.
    pub fn share_root(_p: &Path) -> Option<String> { None }
    pub fn disconnect_drive_dialog(_owner: isize) {}
    /// The Windows windows the Network menu starts. Linux has none of them: the menu's items do nothing here.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum NetCmd { SharingCenter, Adapters, Settings, AdvancedSharing, AddLocation }
    pub fn run_net_command(_c: NetCmd) {}
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum SignInPlace {
        Drive(char),
        Share(String),
    }
    pub fn sign_in_place(_path: &std::path::Path) -> Option<SignInPlace> { None }
    pub fn sign_in_error(_text: &str) -> bool { false }
    pub fn sign_in_wanted(_path: &std::path::Path, _text: &str) -> bool { false }
    pub fn sign_in(_place: &SignInPlace) -> bool { false }
}

pub mod overlays {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    pub fn indexes(_dir: &Path, _names: Vec<String>, _cancel: Arc<AtomicBool>) -> Vec<(String, i32)> { Vec::new() }
    pub fn is_shortcut_arrow(_index: i32) -> bool { false }
    pub fn picture(_index: i32, _size: u32) -> Option<crate::thumbs::Bgra> { None }
}

pub mod syncstatus {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    pub fn read(_dir: &Path, _names: Vec<String>, _cancel: Arc<AtomicBool>) -> Vec<(String, rf_core::syncstate::SyncStatus)> { Vec::new() }
}

pub mod pkgverbs {
    use std::path::PathBuf;
    #[derive(Debug, Clone)]
    pub struct IconSpec {
        pub path: PathBuf,
        pub index: Option<i32>,
    }
    #[derive(Debug, Clone)]
    pub struct Shown {
        pub id: usize,
        pub title: String,
        pub icon: Option<IconSpec>,
        pub enabled: bool,
        pub sub: Vec<Shown>,
        pub family: String,
    }
    pub fn is_windows_terminal_family(_family: &str) -> bool { false }
    pub fn for_items(_paths: &[PathBuf], _background: bool) -> Vec<Shown> { Vec::new() }
    pub fn invoke(_id: usize) -> anyhow::Result<()> { Ok(()) }
    pub fn load_icon(_spec: &IconSpec, _size: u32) -> Option<crate::thumbs::Bgra> { None }
}

pub mod press_activate {
    pub fn install(_hwnd: isize) {}
    pub fn press_on_item() {}
}

pub mod preview_host {
    use std::path::Path;
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Colors { pub background: u32, pub text: u32 }
    #[derive(Debug, Clone, Copy, PartialEq, Default)]
    pub struct MediaState {
        pub playing: bool,
        pub position: f64,
        pub duration: f64,
    }
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MediaEvent { Playing(bool), DoubleClick, Failed(std::path::PathBuf) }
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum HandlerLookup {
        Found(u32),
        None,
        EmptyKey { ext: String },
        Unregistered { ext: String, clsid: String },
    }
    pub fn handler_for(_path: &Path) -> Option<u32> { None }
    pub fn from_the_internet(_path: &Path) -> bool { false }
    pub fn lookup_handler(_path: &Path) -> HandlerLookup { HandlerLookup::None }
    pub fn is_playable(_path: &Path) -> bool { false }
    pub fn mf_decodes(_codec: &str) -> bool { false }
    pub fn begin_show(_hwnd: isize) -> u64 { 0 }
    pub fn show_gen(_epoch: u64, _hwnd: isize, _path: &Path, _rect: [i32; 4], _colors: &Colors) -> bool { false }
    pub fn reposition(_rect: [i32; 4]) {}
    pub fn hide() {}
    pub fn release_paths(_paths: &[std::path::PathBuf], _limit: std::time::Duration) -> bool { true }
    pub fn keep_off(_paths: &[std::path::PathBuf]) {}
    pub fn detach_for_hide() {}
    pub fn hide_for_owner(_hwnd: isize) {}
    pub fn detach_from(_hwnd: isize) {}
    pub fn set_media_events(_cb: impl Fn(MediaEvent) + Send + 'static) {}
    pub fn media_play(_hwnd: isize, _path: &Path, _rect: Option<[i32; 4]>) {}
    pub fn media_play_from(_hwnd: isize, _path: &Path, _rect: Option<[i32; 4]>, _from: Option<f64>) {}
    pub fn media_pause() {}
    pub fn media_toggle() -> Option<bool> { None }
    pub fn media_seek(_fraction: f64) {}
    pub fn media_reposition(_rect: [i32; 4]) {}
    pub fn media_state() -> Option<MediaState> { None }
    pub fn media_set_sound(_volume: f32, _muted: bool) {}
}

pub mod recycle_settings {
    // (Linux's trash asks nothing of its own: rustyfiles' setting decides)
    pub fn windows_asks_before_recycling() -> bool { false }
    pub struct SystemBinSettings;
    impl rf_core::recycle_bin::BinSettingsStore for SystemBinSettings {
        fn read(&self) -> anyhow::Result<rf_core::recycle_bin::BinSettings> {
            Ok(rf_core::recycle_bin::BinSettings {
                volumes: Vec::new(),
                confirm_delete: false,
                confirm_locked: true,
            })
        }
        fn write(&self, _changes: &rf_core::recycle_bin::Changes) -> anyhow::Result<()> {
            Ok(())
        }
    }
}

pub mod removal {
    pub fn start(_on_eject: impl Fn(char, std::sync::mpsc::Sender<()>) + Send + 'static) {}
    pub fn on_stayed(_f: impl Fn(char) + Send + Sync + 'static) {}
}

pub mod scrollbars {
    pub fn always_shown() -> bool { false }
}

pub mod security {
    use std::ffi::CStr;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Right { Full, Modify, ReadExecute, List, Read, Write, Special }
    pub const RIGHTS: [Right; 7] = [Right::Full, Right::Modify, Right::ReadExecute, Right::List, Right::Read, Right::Write, Right::Special];
    #[derive(Debug, Clone, Default)]
    pub struct Entry {
        pub name: String,
        pub sid: String,
        pub allow: u32,
        pub deny: u32,
    }
    #[derive(Debug, Clone, Default)]
    pub struct Security {
        pub owner: Option<String>,
        pub group: Option<String>,
        pub uid: u32,
        pub gid: u32,
        pub mode: u32,
        pub entries: Vec<Entry>,
        pub null_dacl: bool,
        pub protected: bool,
    }

    fn user_name(uid: u32) -> String {
        unsafe {
            let pw = libc::getpwuid(uid as libc::uid_t);
            if !pw.is_null() && !(*pw).pw_name.is_null() {
                if let Ok(s) = CStr::from_ptr((*pw).pw_name).to_str() {
                    return format!("{s} ({uid})");
                }
            }
        }
        format!("uid:{uid}")
    }

    fn group_name(gid: u32) -> String {
        unsafe {
            let gr = libc::getgrgid(gid as libc::gid_t);
            if !gr.is_null() && !(*gr).gr_name.is_null() {
                if let Ok(s) = CStr::from_ptr((*gr).gr_name).to_str() {
                    return format!("{s} ({gid})");
                }
            }
        }
        format!("gid:{gid}")
    }

    /// Formats a POSIX mode bitmask as e.g. `rwxr-xr-x (0755)`. The setuid, setgid and sticky bits show the way `ls -l` writes
    /// them: an `s` or `t` in the place of the `x` they sit on, a capital letter when that `x` is not set (`rwsr-xr-x`, `rwxrwxrwt`).
    pub fn format_mode(mode: u32) -> String {
        let bits = mode & 0o7777;
        let mut s = String::with_capacity(9);
        // (the shift of the class's three bits, the special bit that takes the place of its `x`, the letter when `x` is set)
        for (shift, special, letter) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
            s.push(if bits & (4 << shift) != 0 { 'r' } else { '-' });
            s.push(if bits & (2 << shift) != 0 { 'w' } else { '-' });
            let x = bits & (1 << shift) != 0;
            s.push(match (bits & special != 0, x) {
                (true, true) => letter,
                (true, false) => letter.to_ascii_uppercase(),
                (false, true) => 'x',
                (false, false) => '-',
            });
        }
        format!("{s} ({bits:04o})")
    }

    #[cfg(test)]
    mod tests {
        use super::format_mode;

        #[test]
        fn the_nine_permission_bits_read_like_ls() {
            assert_eq!(format_mode(0o755), "rwxr-xr-x (0755)");
            assert_eq!(format_mode(0o644), "rw-r--r-- (0644)");
            assert_eq!(format_mode(0), "--------- (0000)");
            // the file type bits of st_mode are not part of the permissions
            assert_eq!(format_mode(0o100644), "rw-r--r-- (0644)");
        }

        #[test]
        fn setuid_setgid_and_sticky_take_the_place_of_x() {
            assert_eq!(format_mode(0o4755), "rwsr-xr-x (4755)", "passwd: setuid with x");
            assert_eq!(format_mode(0o4644), "rwSr--r-- (4644)", "setuid without x is a capital S");
            assert_eq!(format_mode(0o2755), "rwxr-sr-x (2755)");
            assert_eq!(format_mode(0o2745), "rwxr-Sr-x (2745)");
            assert_eq!(format_mode(0o1777), "rwxrwxrwt (1777)", "/tmp");
            assert_eq!(format_mode(0o1776), "rwxrwxrwT (1776)");
            assert_eq!(format_mode(0o7777), "rwsrwsrwt (7777)");
        }
    }

    /// Whether any execute bit is set (issue 4512).
    pub fn is_executable(mode: u32) -> bool {
        mode & 0o111 != 0
    }

    /// The mode to write for the executable checkbox. Turning it on adds execute for the owner and for everyone who can
    /// already read the file, so a private 0600 script stays private (0700) and no other bit changes; off takes the
    /// execute bits off the rest.
    pub fn executable_mode(current: u32, on: bool) -> u32 {
        if on {
            current | ((current & 0o444) >> 2) | 0o100
        } else {
            current & !0o111
        }
    }

    pub fn read(path: &Path) -> anyhow::Result<Security> {
        let m = std::fs::metadata(path)?;
        let uid = m.uid();
        let gid = m.gid();
        let mode = m.mode() & 0o7777;
        Ok(Security {
            owner: Some(user_name(uid)),
            group: Some(group_name(gid)),
            uid,
            gid,
            mode,
            entries: Vec::new(),
            null_dacl: false,
            protected: false,
        })
    }

    pub fn set_mode(path: &Path, mode: u32) -> anyhow::Result<()> {
        let perms = std::fs::Permissions::from_mode(mode & 0o7777);
        std::fs::set_permissions(path, perms)?;
        Ok(())
    }

    pub fn ticks(_mask: u32, _is_dir: bool) -> Vec<Right> { Vec::new() }

    #[cfg(test)]
    mod executable_tests {
        use super::*;

        #[test]
        fn executable_mode_adds_and_clears_only_the_execute_bits() {
            assert!(!is_executable(0o644));
            assert!(is_executable(0o755));
            assert_eq!(executable_mode(0o644, true), 0o755);
            assert_eq!(executable_mode(0o600, true), 0o700);
            assert_eq!(executable_mode(0o666, true), 0o777);
            assert_eq!(executable_mode(0o640, true), 0o750);
            assert_eq!(executable_mode(0o200, true), 0o300);
            assert_eq!(executable_mode(0o4644, true), 0o4755);
            assert_eq!(executable_mode(0o775, false), 0o664);
            let p = std::env::temp_dir().join(format!("rf-exec-mode-{}", std::process::id()));
            let _ = std::fs::remove_file(&p);
            std::fs::write(&p, b"x").unwrap();
            set_mode(&p, executable_mode(read(&p).unwrap().mode, true)).unwrap();
            assert_eq!(read(&p).unwrap().mode & 0o777, 0o755);
            assert_eq!(format_mode(read(&p).unwrap().mode), "rwxr-xr-x (0755)");
            set_mode(&p, executable_mode(read(&p).unwrap().mode, false)).unwrap();
            assert_eq!(read(&p).unwrap().mode & 0o777, 0o644);
            std::fs::remove_file(&p).unwrap();
        }
    }
}

pub mod sendto {
    use std::path::PathBuf;
    #[derive(Debug, Clone)]
    pub struct Target {
        pub name: String,
        pub path: PathBuf,
    }
    pub fn folder() -> Option<PathBuf> { None }
    pub fn targets() -> Vec<Target> { Vec::new() }
    /// Linux has no SendTo folder ([`targets`] is empty): what the menu's "Send to" offers here are the removable and network
    /// drives, folders, and the items are copied into the one clicked. A name that is taken there keeps both (Windows' drop asks
    /// first; with no one to ask, nothing on the stick is replaced). It did nothing and said nothing before.
    pub fn send(_owner: isize, target: &std::path::Path, paths: &[PathBuf]) -> anyhow::Result<()> {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        anyhow::ensure!(target.is_dir(), "{} is no folder to copy into", target.display());
        let mut tracker = crate::fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false)));
        tracker.ask = Some(Box::new(|conflicts| Some(vec![crate::fastcopy::Resolve::KeepBoth; conflicts.len()])));
        crate::ops::transfer(crate::fileops::Transfer::Copy, paths, target, &tracker)?;
        Ok(())
    }
    pub fn drop_on(_owner: isize, _target: &std::path::Path, _paths: &[PathBuf]) -> anyhow::Result<()> {
        anyhow::bail!("drop_on not implemented on Linux yet")
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn sending_copies_into_the_drive_and_a_taken_name_keeps_both() {
            let root = std::env::temp_dir().join(format!("rf-sendto-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (here, stick) = (root.join("here"), root.join("stick"));
            std::fs::create_dir_all(here.join("folder")).unwrap();
            std::fs::create_dir_all(&stick).unwrap();
            std::fs::write(here.join("a.txt"), b"new").unwrap();
            std::fs::write(here.join("folder/inner.txt"), b"x").unwrap();
            std::fs::write(stick.join("a.txt"), b"old").unwrap();
            super::send(0, &stick, &[here.join("a.txt"), here.join("folder")]).unwrap();
            // the stick's own a.txt is kept, the sent one is beside it; the originals stay
            assert_eq!(std::fs::read(stick.join("a.txt")).unwrap(), b"old");
            let names: Vec<String> = std::fs::read_dir(&stick).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(names.len(), 3, "{names:?}");
            assert!(stick.join("folder/inner.txt").exists() && here.join("a.txt").exists());
            assert!(super::send(0, &stick.join("a.txt"), &[here.join("a.txt")]).is_err());
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
}

pub mod settingscat {
    use std::path::Path;
    use std::sync::Arc;
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Launch {
        Page(String),
        Control(String),
        Command(String),
        Shell(String),
    }
    impl Launch {
        pub fn encode(&self) -> String { String::new() }
        pub fn decode(_s: &str) -> Option<Launch> { None }
        pub fn is_classic(&self) -> bool { false }
    }
    #[derive(Debug, Clone)]
    pub struct Entry {
        pub name: String,
        pub place: String,
        pub keywords: String,
        pub launch: Launch,
    }
    pub fn get_or_start(_cache_dir: &Path) -> Option<Arc<Vec<Entry>>> { None }
    pub fn open(_l: &Launch) -> anyhow::Result<()> { Ok(()) }
}

pub mod share {
    use std::path::PathBuf;
    pub struct Prepared;
    pub fn prepare(_paths: &[PathBuf]) -> anyhow::Result<Prepared> {
        anyhow::bail!("Windows share sheet is not available on Linux")
    }
    pub fn show(_hwnd: isize, _items: Prepared, _title: &str) -> anyhow::Result<()> { Ok(()) }
}

pub mod shell_switch {
    use std::path::{Path, PathBuf};
    pub fn is_on(_guard: &Path) -> bool { false }
    pub fn set(_guard: &Path, _on: bool) -> anyhow::Result<()> { Ok(()) }
    pub fn guard_next_to(_exe: &Path) -> Option<PathBuf> { None }
    pub fn has_shell_app_runtime() -> bool { false }
}

pub mod shell_window {
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    pub fn wait_for_select(_dir: &Path, _timeout: Duration) -> Option<PathBuf> { None }
}

pub mod shellfolder {
    use std::path::PathBuf;
    pub const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
    pub const NETWORK: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Place {
        pub parsing: String,
        pub name: String,
        pub fs_path: Option<PathBuf>,
    }
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ShellChild {
        pub name: String,
        pub parsing: String,
        pub is_folder: bool,
        pub fs_path: Option<PathBuf>,
        pub size: Option<u64>,
        pub modified_ms: Option<i64>,
        pub created_ms: Option<i64>,
    }
    pub fn is_namespace_name(_s: &str) -> bool { false }
    pub fn browsable(_s: &str) -> Option<Place> { None }
    pub fn is_folder(_s: &str) -> bool { false }
    pub fn display_name(_parsing: &str) -> Option<String> { None }
    pub fn parent(_parsing: &str) -> Option<Place> { None }
    pub fn devices() -> Vec<ShellChild> { Vec::new() }
    /// Linux has one shell folder: Network, the computers that announce themselves (discovery.rs). A computer's `parsing`
    /// is its `smb://` address, which the app connects when it is opened.
    pub fn list(parsing: &str, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<ShellChild>)) -> anyhow::Result<usize> {
        if !parsing.eq_ignore_ascii_case(NETWORK) {
            return Ok(0);
        }
        let child = |c: crate::discovery::Computer| ShellChild { name: c.name, parsing: c.uri, is_folder: true, fs_path: None, size: None, modified_ms: None, created_ms: None };
        crate::discovery::computers(cancel, &mut |found| on_batch(found.into_iter().map(child).collect()))
    }
    pub fn to_lines(_children: &[ShellChild]) -> String { String::new() }
    pub fn from_lines(_s: &str) -> Vec<ShellChild> { Vec::new() }
    pub fn copy_out(_sources: &[String], _dest: &std::path::Path) -> anyhow::Result<bool> { Ok(false) }
    pub fn open(_parsing: &str) -> anyhow::Result<()> { Ok(()) }
    pub fn last_segment(parsing: &str) -> &str { parsing.rsplit('/').next().unwrap_or(parsing) }
}

pub mod shellhost {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ShellMode {
        Explorer,
        Shell,
    }
    pub mod mode {
        use super::ShellMode;
        pub fn detect() -> ShellMode { ShellMode::Explorer }
        pub fn end_last() -> bool { true }
    }
    pub mod ready {
        pub const VAR: &str = "RUSTYFILES_SHELL_READY_EVENT";
    }
}

pub mod shortcut {
    use std::path::{Path, PathBuf};
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct ShortcutInfo {
        pub target: PathBuf,
        pub args: String,
        pub working_dir: PathBuf,
        pub icon: String,
        pub icon_index: i32,
    }
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Details {
        pub target: String,
        pub args: String,
        pub working_dir: String,
        pub comment: String,
        pub show: i32,
        pub hotkey: u16,
        pub icon: String,
        pub icon_index: i32,
        pub run_as_admin: bool,
    }
    pub fn resolve(path: &Path) -> anyhow::Result<ShortcutInfo> {
        let target = std::fs::read_link(path)?;
        Ok(ShortcutInfo { target, ..Default::default() })
    }
    pub fn create(link_path: &Path, target: &Path) -> anyhow::Result<()> {
        std::os::unix::fs::symlink(target, link_path)?;
        Ok(())
    }
    pub fn details(_path: &Path) -> anyhow::Result<Details> { Ok(Details::default()) }
    pub fn save(_path: &Path, _d: &Details) -> anyhow::Result<()> { Ok(()) }
    pub fn hotkey_text(_hotkey: u16) -> String { String::new() }
    pub fn is_access_denied(_err: &anyhow::Error) -> bool { false }
    pub fn create_asking(_refused: &[(PathBuf, PathBuf)]) -> (Vec<PathBuf>, Option<anyhow::Error>) { (Vec::new(), None) }
}

pub mod signature {
    use std::path::Path;
    #[derive(Debug, Clone, Default)]
    pub struct Signature {
        pub signer: String,
        pub issuer: String,
        pub digest: String,
        pub timestamp_ms: Option<i64>,
    }
    #[derive(Debug, Clone)]
    pub struct Signatures {
        pub list: Vec<Signature>,
        pub verdict: Result<(), String>,
    }
    impl Default for Signatures {
        fn default() -> Self { Self { list: Vec::new(), verdict: Ok(()) } }
    }
    pub fn read(_path: &Path) -> Option<Signatures> { None }
}

pub mod snip {}

/// Windows' Smart App Control (issue 4165); there is none on Linux.
pub mod smart_app_control {
    pub fn is_on() -> bool {
        false
    }
}

pub mod sound {
    pub fn notify() {}
    pub fn error() {}
}

pub mod startup {}

pub mod statepipe {
    use std::time::Duration;
    pub fn pipe_name() -> String { String::new() }
    pub fn serve(_answer: impl Fn() -> String + Send + 'static) -> bool { false }
    pub fn ask(_wait: Duration) -> Option<String> { None }
}

pub mod stayup {}

pub mod switcher {
    pub mod activate {
        pub trait ActivateOps {}
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Outcome { Done, Gone, Flashed }
        pub struct Win32Ops;
        impl ActivateOps for Win32Ops {}
        pub fn activate(_ops: &mut dyn ActivateOps, _hwnd: isize) -> Outcome { Outcome::Gone }
    }
    pub mod source {
        use std::path::PathBuf;
        pub fn exe_of(_pid: u32) -> Option<PathBuf> { None }
        pub fn launch_may_use(_h: isize) -> bool { true }
    }
}

pub mod syncroots {
    use std::path::PathBuf;
    #[derive(Debug, Clone)]
    pub struct SyncRoot {
        pub id: String,
        pub name: String,
        pub path: PathBuf,
    }
    impl SyncRoot {
        pub fn shell_item(&self) -> Option<String> { None }
    }
    pub fn list() -> Vec<SyncRoot> { Vec::new() }
    pub fn pinned_folders() -> Vec<SyncRoot> { Vec::new() }
    pub fn without_root_items(pinned: Vec<SyncRoot>, roots: &[SyncRoot]) -> Vec<SyncRoot> {
        pinned.into_iter().filter(|p| !roots.iter().any(|r| r.path == p.path)).collect()
    }
}

pub mod sysparams {
    pub fn client_area_animation() -> bool { true }
    pub fn snap_to_default_button() -> bool { false }
    pub fn put_pointer_in(_hwnd: isize, _x: i32, _y: i32) -> bool { false }
}

pub mod sysstatus {}
pub mod taskbar_autohide {
    pub const NOTE_FILE: &str = "taskbar-autohide-before";
    pub const RELEASE_ARG: &str = "--release-taskbar-autohide";
}
pub mod taskbar_hide {}

pub use crate::dbus::taskbar_progress;

pub mod tasklist {}
pub mod toasts {}

pub mod tray {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayEvent { Open, NewWindow, Settings, Quit }
    #[derive(Debug, Clone, Default)]
    pub struct Labels {
        pub tooltip: String,
        pub open: String,
        pub new_window: String,
        pub settings: String,
        pub quit: String,
    }
    pub fn set_handler(_f: impl Fn(TrayEvent) + Send + 'static) {}
    pub fn show(_labels: Labels) {}
    pub fn hide() {}
    pub fn leave() {}
    pub fn set_icon_file(_file: Option<&str>) {}
    pub fn set_icon_resource(_id: u16) {}
    pub fn notify(title: &str, body: &str) {
        let _ = std::process::Command::new("notify-send").args(["--app-name=RustyFiles", title, body]).spawn();
    }
}

pub mod tray_wire {}
pub mod trayhost {}

pub mod ui_watch {
    pub fn start(_what: &'static str) {}
}

pub mod usn {
    #[derive(Debug, Clone, Copy)]
    pub struct Gap;
}

pub mod vfiles {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Clash { KeepBoth, Skip, Replace }
    #[derive(Debug, Clone, Default)]
    pub struct Progress<'a> {
        pub bytes: (u64, u64),
        pub files: (usize, usize),
        pub current: Option<&'a str>,
    }
    #[derive(Debug, Clone, Default)]
    pub struct Pasted {
        pub arrived: Vec<PathBuf>,
        pub failed: usize,
        pub first_error: Option<String>,
        pub cancelled: bool,
    }
    pub fn clipboard_has() -> bool { false }
    pub fn clipboard_clashes(_dest: &Path) -> anyhow::Result<Vec<String>> { Ok(Vec::new()) }
    pub fn paste_clipboard_with(_dest: &Path, _clash: Clash, _progress: &mut dyn FnMut(Progress), _cancel: &AtomicBool) -> anyhow::Result<Pasted> {
        Ok(Pasted::default())
    }
    pub fn drag_paths(_data: *mut std::ffi::c_void, _fetch: bool) -> Option<Vec<PathBuf>> { None }
    pub fn keep_dropped(paths: Vec<PathBuf>) -> Vec<PathBuf> { paths }
}

pub mod weather {}

pub mod weather_location {
    pub fn windows_permission_cached() -> bool { false }
}

pub mod winkey {}
pub mod workfit {}

pub mod wsearch {
    use std::path::{Path, PathBuf};
    #[derive(Debug, Clone)]
    pub struct Hit {
        pub path: PathBuf,
        pub entry: rf_core::Entry,
    }
    pub fn is_indexed(_root: &Path) -> bool { false }
    pub fn search(
        _root: &Path,
        _query: &str,
        _max: usize,
        _cancel: &dyn Fn() -> bool,
        _on_batch: &mut dyn FnMut(Vec<Hit>),
    ) -> anyhow::Result<u64> {
        Ok(0)
    }
}

pub mod package {
    use std::path::{Path, PathBuf};
    pub fn full_name() -> Option<String> { None }
    pub fn store_update_available() -> anyhow::Result<bool> { Ok(false) }
    /// The program that starts this app from outside it (at sign-in, as the default file manager). For an AppImage it is the
    /// AppImage's own file, not the program inside it: that one lies in a mount that goes when the app quits. The AppImage runtime
    /// names the file in `APPIMAGE` and its mount in `APPDIR`; the mount is checked too, since a program started from another
    /// AppImage inherits both.
    pub fn launch_path(exe: &Path) -> PathBuf {
        appimage_of(exe, std::env::var_os("APPIMAGE").map(PathBuf::from), std::env::var_os("APPDIR").map(PathBuf::from))
            .unwrap_or_else(|| exe.to_path_buf())
    }

    fn appimage_of(exe: &Path, appimage: Option<PathBuf>, appdir: Option<PathBuf>) -> Option<PathBuf> {
        let (appimage, appdir) = (appimage?, appdir?);
        (exe.starts_with(&appdir) && appimage.is_absolute()).then_some(appimage)
    }

    #[cfg(test)]
    #[test]
    fn an_appimage_is_started_by_its_own_file() {
        let exe = Path::new("/tmp/.mount_rustyAbc/usr/bin/rustyfiles");
        let (image, dir) = (Some(PathBuf::from("/home/u/rustyfiles.AppImage")), Some(PathBuf::from("/tmp/.mount_rustyAbc")));
        assert_eq!(appimage_of(exe, image.clone(), dir.clone()), image);
        // (a program installed from a package, started from another AppImage: that AppImage is not ours)
        assert_eq!(appimage_of(Path::new("/usr/bin/rustyfiles"), image.clone(), dir), None);
        assert_eq!(appimage_of(exe, None, None), None);
    }
    pub fn is_packaged() -> bool { false }
    pub fn sync_uninstall_check(_needed: bool) {}
}

pub mod folder_procs {
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    pub fn lies_in(exe: &Path, dir: &Path) -> bool { exe.starts_with(dir) }
    pub fn running_in(_dir: &Path) -> Vec<(u32, PathBuf)> { Vec::new() }
    pub fn end_in(_dir: &Path, _wait: Duration) -> usize { 0 }
}

pub mod holders {
    pub fn own_handles_on(_letter: char) -> Vec<String> { Vec::new() }
    pub fn all_handles_on(_letter: char) -> (Vec<String>, Vec<String>) { (Vec::new(), Vec::new()) }
}

/// Pictures on Linux: the source is decoded here (the `image` crate covers the formats this
/// app opens) and `rf-convert` writes it in the asked format next to the original, as the
/// Windows layer does. Part of the Linux port (issue 1362).
pub mod convert {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    use rf_convert::{Frame, Picture, PictureFormat, PictureOptions};

    pub struct Outcome {
        pub source: PathBuf,
        pub result: anyhow::Result<PathBuf>,
    }

    /// The source's EXIF note as the result is to carry it, when the options ask for it and the format holds one (JPEG, PNG,
    /// WebP): the same rule as the Windows layer's converter.
    fn exif_for(source: &Path, format: PictureFormat, options: &PictureOptions) -> Option<Vec<u8>> {
        if options.metadata == rf_convert::Metadata::Remove || !matches!(format, PictureFormat::Jpeg | PictureFormat::Png | PictureFormat::Webp) {
            return None;
        }
        rf_convert::read_exif(source).and_then(|raw| rf_convert::prepare_exif(&raw, options.metadata))
    }

    /// The frames of an animated source (GIF, APNG, WebP), each a full canvas of the animation's size, or `None` when the source
    /// holds one frame or its decoder is not here. A frame is drawn at its own place on the canvas (`left`, `top`) over the one
    /// before it, which is what a GIF that does not clear its frames expects.
    fn animation(source: &Path) -> Option<Vec<Frame>> {
        use image::AnimationDecoder as _;
        let reader = image::ImageReader::open(source).ok()?.with_guessed_format().ok()?;
        let format = reader.format()?;
        let file = reader.into_inner();
        let frames = match format {
            image::ImageFormat::Gif => image::codecs::gif::GifDecoder::new(file).ok()?.into_frames().collect_frames().ok()?,
            image::ImageFormat::Png => image::codecs::png::PngDecoder::new(file).ok()?.apng().ok()?.into_frames().collect_frames().ok()?,
            image::ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(file).ok()?.into_frames().collect_frames().ok()?,
            _ => return None,
        };
        if frames.len() < 2 {
            return None;
        }
        let (w, h) = frames.iter().fold((0u32, 0u32), |(w, h), f| {
            (w.max(f.left().saturating_add(f.buffer().width())), h.max(f.top().saturating_add(f.buffer().height())))
        });
        if w == 0 || h == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(frames.len());
        let mut canvas = image::RgbaImage::new(w, h);
        for f in frames {
            let (num, den) = f.delay().numer_denom_ms();
            image::imageops::replace(&mut canvas, f.buffer(), i64::from(f.left()), i64::from(f.top()));
            out.push(Frame { width: w, height: h, rgba: canvas.clone().into_raw(), delay_ms: num / den.max(1) });
        }
        Some(out)
    }

    /// One picture: `source` decoded, written as `format` into the folder it is in. Gives the new file, which is never the
    /// original (`rf_convert::write_new` numbers a name that is taken). An animated source keeps its frames for a format that
    /// holds them, unless the options ask for the first frame only.
    pub fn picture(source: &Path, format: PictureFormat, options: &PictureOptions) -> anyhow::Result<PathBuf> {
        let dir = source.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", source.display()))?;
        let name = rf_convert::target_name(source, format.ext());
        let exif = exif_for(source, format, options);
        if !options.first_frame_only && rf_convert::holds_animation(format)
            && let Some(frames) = animation(source)
        {
            let bytes = rf_convert::encode_animation(&frames, format, options)?;
            return Ok(rf_convert::write_new(dir, &name, &bytes)?);
        }
        // (upright: the note that says how the camera was held is not kept, or says "not turned", see `prepare_exif`)
        let rgba = crate::thumbnails::open_oriented(source)?;
        let bytes = rf_convert::encode_picture_with(
            Picture { width: rgba.width(), height: rgba.height(), rgba: rgba.as_raw() },
            format,
            options,
            exif.as_deref(),
        )?;
        Ok(rf_convert::write_new(dir, &name, &bytes)?)
    }

    /// Converts a batch, one file after another: `progress(done, total, name)` as each file ends, and `cancel` stops the files not
    /// yet begun (one in work is finished, so no half-written file is left). The outcomes are in the order of `sources`, and a
    /// file that was not begun is not among them.
    pub fn pictures(
        sources: &[PathBuf],
        format: PictureFormat,
        options: &PictureOptions,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
    ) -> Vec<Outcome> {
        let total = sources.len() as u32;
        let mut out = Vec::with_capacity(sources.len());
        for (i, source) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let result = picture(source, format, options);
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            progress(i as u32 + 1, total, &name);
            out.push(Outcome { source: source.clone(), result });
        }
        out
    }

    pub fn pictures_with(
        sources: &[PathBuf],
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
        convert: &(dyn Fn(&Path) -> anyhow::Result<PathBuf> + Sync + std::panic::RefUnwindSafe),
    ) -> Vec<Outcome> {
        let total = sources.len() as u32;
        let mut out = Vec::with_capacity(sources.len());
        for (i, source) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let result = convert(source);
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            progress(i as u32 + 1, total, &name);
            out.push(Outcome { source: source.clone(), result });
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::AtomicBool;

        use rf_convert::{PictureFormat, PictureOptions};

        use super::{picture, pictures};

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rf-linux-convert-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        fn png(path: &Path, w: u32, h: u32) {
            image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 40, 255])).save(path).unwrap();
        }

        /// A two-frame animated GIF, 8x8.
        fn gif(path: &Path) {
            use image::codecs::gif::GifEncoder;
            let mut bytes = Vec::new();
            {
                let mut enc = GifEncoder::new(&mut bytes);
                for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba(color));
                    enc.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(100, 1))).unwrap();
                }
            }
            std::fs::write(path, bytes).unwrap();
        }

        #[test]
        fn a_picture_is_converted_next_to_its_original() {
            let d = scratch("one");
            let src = d.join("photo.png");
            png(&src, 40, 20);
            let out = picture(&src, PictureFormat::Jpeg, &PictureOptions::default()).unwrap();
            assert_eq!(out.parent(), Some(d.as_path()));
            assert_eq!(out.file_name().unwrap(), "photo.jpg");
            let back = image::open(&out).unwrap();
            assert_eq!((back.width(), back.height()), (40, 20));
            assert!(src.exists(), "the original stays");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// A phone keeps a photo as its sensor saw it, with a note how it was held.
        #[test]
        fn a_photo_taken_upright_is_not_converted_to_one_on_its_side() {
            use image::ImageEncoder as _;
            let d = scratch("turned");
            let src = d.join("phone.jpg");
            // (orientation 6: the red left half of the sensor's picture is the top of the photo)
            let stored = image::RgbImage::from_fn(40, 20, |x, _| image::Rgb(if x < 20 { [255, 0, 0] } else { [0, 0, 255] }));
            let mut jpeg = image::codecs::jpeg::JpegEncoder::new_with_quality(std::fs::File::create(&src).unwrap(), 95);
            jpeg.set_exif_metadata(b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec()).unwrap();
            jpeg.write_image(&stored, 40, 20, image::ExtendedColorType::Rgb8).unwrap();
            for format in [PictureFormat::Png, PictureFormat::Jpeg, PictureFormat::Bmp] {
                let out = picture(&src, format, &PictureOptions::default()).unwrap();
                let made = crate::thumbnails::open_oriented(&out).unwrap();
                assert_eq!(made.dimensions(), (20, 40), "{}", out.display());
                assert!(made.get_pixel(10, 5)[0] > 200 && made.get_pixel(10, 35)[2] > 200, "red above, blue below: {}", out.display());
            }
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn the_asked_longest_side_is_kept() {
            let d = scratch("side");
            let src = d.join("big.png");
            png(&src, 400, 200);
            let options = PictureOptions { max_side: Some(40), ..Default::default() };
            let out = picture(&src, PictureFormat::Png, &options).unwrap();
            let back = image::open(&out).unwrap();
            assert_eq!((back.width(), back.height()), (40, 20));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn an_icon_holds_the_usual_sizes() {
            let d = scratch("ico");
            let src = d.join("logo.png");
            png(&src, 300, 150);
            let out = picture(&src, PictureFormat::Ico, &PictureOptions::default()).unwrap();
            let bytes = std::fs::read(&out).unwrap();
            // ICONDIR: reserved 0, type 1, then the number of pictures inside
            assert_eq!(&bytes[..4], [0, 0, 1, 0]);
            let count = u16::from_le_bytes([bytes[4], bytes[5]]);
            assert!(count >= 4, "an icon of a 300 px picture holds several sizes, not {count}");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn an_animated_gif_keeps_its_frames() {
            use image::AnimationDecoder as _;
            let d = scratch("anim");
            let src = d.join("anim.gif");
            gif(&src);
            let out = picture(&src, PictureFormat::Gif, &PictureOptions::default()).unwrap();
            let bytes = std::fs::read(&out).unwrap();
            let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).unwrap().into_frames().collect_frames().unwrap();
            assert_eq!(frames.len(), 2);
            // and the first frame only, when asked
            let still = picture(&src, PictureFormat::Gif, &PictureOptions { first_frame_only: true, ..Default::default() }).unwrap();
            let bytes = std::fs::read(&still).unwrap();
            let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).unwrap().into_frames().collect_frames().unwrap();
            assert_eq!(frames.len(), 1);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_batch_reports_each_file_and_stops_when_cancelled() {
            let d = scratch("batch");
            for n in ["a.png", "b.png", "c.png"] {
                png(&d.join(n), 10, 10);
            }
            let sources = [d.join("a.png"), d.join("b.png"), d.join("c.png")];
            let seen = std::sync::Mutex::new(Vec::new());
            let progress = |done: u32, total: u32, name: &str| seen.lock().unwrap().push((done, total, name.to_string()));
            let out = pictures(&sources, PictureFormat::Jpeg, &PictureOptions::default(), &AtomicBool::new(false), &progress);
            assert_eq!(out.len(), 3);
            assert!(out.iter().all(|o| o.result.is_ok()));
            assert_eq!(seen.lock().unwrap().len(), 3);
            assert_eq!(seen.lock().unwrap().last().unwrap(), &(3, 3, "c.png".to_string()));
            // cancelled before it starts: nothing is begun, nothing is reported
            let seen = std::sync::Mutex::new(Vec::new());
            let progress = |done: u32, total: u32, name: &str| seen.lock().unwrap().push((done, total, name.to_string()));
            let out = pictures(&sources, PictureFormat::Jpeg, &PictureOptions::default(), &AtomicBool::new(true), &progress);
            assert!(out.is_empty());
            assert!(seen.lock().unwrap().is_empty());
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

pub mod convert_audio {
    // The conversion itself is ffmpeg's (ffmpeg_audio.rs).
    pub use crate::ffmpeg_audio::convert_file;
}

pub mod convert_video {
    pub use crate::ffmpeg_video::{Reporter, Stopped, available, run};
    pub fn encoders() -> rf_convert::Encoders { rf_convert::Encoders::default() }
    pub fn encoders_cached() -> rf_convert::Encoders { rf_convert::Encoders::default() }
}

pub mod thumb_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use crate::thumbs::Bgra;

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Key;
    pub struct Store;

    pub fn configure(_dir: Option<PathBuf>, _enabled: bool, _limit_mb: u64) {}
    pub fn store() -> Option<Arc<Store>> { None }
    pub fn usage() -> Option<(u64, u64)> { None }
    pub fn clear_async(_dir: Option<PathBuf>) {}
    pub fn key_for(_path: &Path, _px: u32, _fit: u32, _kind: u8) -> Option<(Arc<Store>, Key)> { None }
    pub fn get_safe(_store: &Store, _key: &Key) -> Option<Bgra> { None }
    pub fn put_safe(_store: &Store, _key: &Key, _b: &Bgra) {}
}

pub mod wt_profiles {
    use crate::thumbs::Bgra;
    #[derive(Clone)]
    pub struct Profile {
        pub name: String,
        pub id: String,
        pub unique_name: bool,
        pub icon: Option<Bgra>,
    }
    pub fn profiles(_px: u32) -> Vec<Profile> { Vec::new() }
}

pub mod cursor_blur {
    pub const ARG: &str = "--cursor-blur";
    pub const MIN_LENGTH: u8 = 10;
    pub const MAX_LENGTH: u8 = 150;
    pub const SHAKE_SIZE: u8 = 35;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Params {
        pub opacity: u8,
        pub length: u8,
        pub min_speed: u8,
        pub hide: bool,
        pub hide_speed: u8,
        pub blur: bool,
        pub shake: bool,
        pub shake_size: u8,
    }

    impl Default for Params {
        fn default() -> Self {
            Self {
                opacity: 50,
                length: 25,
                min_speed: 29,
                hide: true,
                hide_speed: 30,
                blur: true,
                shake: false,
                shake_size: SHAKE_SIZE,
            }
        }
    }
}

pub mod fp_guard {
    pub fn install() {}
    pub fn taken_away() -> u32 { 0 }
}

pub mod remote {
    use std::path::{Path, PathBuf};

    use crate::sftp;

    // (a server's items, as rf-win's remote.rs: SFTP is here, FTP is not yet)
    fn is_sftp(url: &str) -> bool { sftp::is_sftp(Path::new(url)) }
    fn unsupported() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP is not implemented on Linux yet")
    }

    pub fn delete(url: &str, is_dir: bool) -> std::io::Result<()> { if is_sftp(url) { sftp::delete(url, is_dir) } else { Err(unsupported()) } }
    pub fn delete_seen(url: &str, is_dir: bool, seen: &sftp::Seen) -> std::io::Result<Vec<String>> {
        if is_sftp(url) { sftp::delete_seen(url, is_dir, seen) } else { Err(unsupported()) }
    }
    pub fn rename(url: &str, new_name: &str) -> std::io::Result<()> { if is_sftp(url) { sftp::rename(url, new_name) } else { Err(unsupported()) } }
    pub fn make_dir(dir_url: &str, name: &str) -> std::io::Result<()> { if is_sftp(dir_url) { sftp::make_dir(dir_url, name) } else { Err(unsupported()) } }
    pub fn new_file(dir_url: &str, name: &str) -> std::io::Result<()> { if is_sftp(dir_url) { sftp::new_file(dir_url, name) } else { Err(unsupported()) } }
    pub fn download(url: &str, dest: &Path) -> std::io::Result<()> { if is_sftp(url) { sftp::download(url, dest) } else { Err(unsupported()) } }
    pub fn download_into(url: &str, is_dir: bool, dest_dir: &Path) -> std::io::Result<PathBuf> {
        if is_sftp(url) { sftp::download_into(url, is_dir, dest_dir) } else { Err(unsupported()) }
    }
    pub fn download_checked(url: &str, is_dir: bool, dest_dir: &Path, stop: &dyn Fn() -> bool) -> std::io::Result<sftp::Fetched> {
        if is_sftp(url) { sftp::download_checked(url, is_dir, dest_dir, stop) } else { Err(unsupported()) }
    }
    pub fn list(url: &str) -> std::io::Result<Vec<rf_core::Entry>> { if is_sftp(url) { sftp::list(url) } else { Err(unsupported()) } }
    pub fn upload_tree_as(local: &Path, dir_url: &str, name: &str) -> std::io::Result<()> {
        if is_sftp(dir_url) { sftp::upload_tree_as(local, dir_url, name) } else { Err(unsupported()) }
    }
    // (as rf-win's remote.rs: an SFTP server tells names apart by case, an FTP server does not)
    pub fn name_key(dir_url: &str, name: &str) -> String {
        if is_sftp(dir_url) { name.to_owned() } else { name.to_lowercase() }
    }
    pub fn same_name(dir_url: &str, a: &str, b: &str) -> bool {
        name_key(dir_url, a) == name_key(dir_url, b)
    }
    pub fn kept_name(name: &str, is_dir: bool, taken: &dyn Fn(&str) -> bool) -> String {
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 && !is_dir => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !taken(c)).expect("a free name")
    }
    pub fn upload(local: &Path, dir_url: &str) -> std::io::Result<()> { if is_sftp(dir_url) { sftp::upload(local, dir_url) } else { Err(unsupported()) } }
    pub fn upload_tree(local: &Path, dir_url: &str) -> std::io::Result<()> { if is_sftp(dir_url) { sftp::upload_tree(local, dir_url) } else { Err(unsupported()) } }
}
