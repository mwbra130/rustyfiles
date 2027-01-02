//! rustyfiles' side of HyperDownload, the download manager add-on (`addons.rs` installs it; its own repository is
//! `gelenmedya/hyperdownload`). The add-on is a program of its own: rustyfiles starts it when a download is asked for (`serve`,
//! with its data in rustyfiles' local data, so a portable copy or a test copy keeps it apart), finds its port and secret in its
//! `rpc.json`, and speaks aria2's JSON-RPC to it on 127.0.0.1. A download is a card of the Status Center, like a copy: its bytes, its
//! speed, pause and cancel.

use crate::settings::SettingsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const ID: &str = "hyperdownload";

/// The message a second launch (`rustyfiles.exe --hd-follow=<gid>`, started by the add-on's browser host) sends to the running
/// rustyfiles: show this download as a card of the Status Center.
pub const FOLLOW_PREFIX: &str = "hd-follow:";

/// The browser extension's ids: while it is loaded unpacked (from the key in its manifest), and as the Chrome Web Store's item
/// (made 2026-12-05; the store signs it with a key of its own, which gives it another id). The host talks to these only.
const EXTENSION_IDS: &[&str] = &["pbnficneolckhnkmpagjimjbhjahcepa", "leelanjmdoobhhnljlciednenkgkbjjd"];
const HOST_NAME: &str = "com.gelenmedya.hyperdownload";

/// Where the browsers look for native messaging hosts (current user only).
#[cfg(windows)]
const HOST_KEYS: &[&str] = &[
    r"Software\Google\Chrome\NativeMessagingHosts",
    r"Software\Microsoft\Edge\NativeMessagingHosts",
    r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts",
    r"Software\Chromium\NativeMessagingHosts",
];

/// After the add-on is installed (and at each start of it): the browser host's files beside the program (`host.json`: this
/// rustyfiles' data folder, the Downloads folder and its own exe, so that the host started by a browser finds the same running
/// program and shows its downloads here) and the browsers' registration of the host (current user's registry, its own keys only).
pub fn register_host() {
    // (read only: `load` also moves the base that this process's next save is compared with, and this runs on a worker thread)
    register_host_with(&crate::settings::Settings::load_readonly().unwrap_or_default())
}

/// What `host.json` says: the add-on's data folder, the folder downloads go to (`settings`' own, else Windows' Downloads) and
/// the rustyfiles that shows them.
fn host_file(settings: &crate::settings::Settings, data: &Path, me: Option<&Path>) -> Value {
    let downloads = download_folder(settings).unwrap_or_else(|| data.to_path_buf());
    json!({ "data": data, "downloads": downloads, "rustyfiles": me })
}

/// Waits for `child` up to `limit`; past it the child is killed and waited for, so it cannot act late.
fn wait_or_kill(mut child: std::process::Child, limit: Duration) {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// [`register_host`] with the settings as they are NOW.
///
/// WHY (HyperDownload issue 1: "Files get downloaded in the default download folder even after changing the download folder
/// destination"). A change in Settings is saved on a thread of its own, and the registration made right after it read the
/// settings back from the file: mostly the file as it was BEFORE the change, so `host.json` kept the old folder until some later
/// start of the add-on wrote it again. The page now hands over the settings it has just changed.
pub fn register_host_with(settings: &crate::settings::Settings) {
    let (Some(exe), Some(data)) = (crate::addons::program(ID), data_dir()) else { return };
    let Some(dir) = exe.parent() else { return };
    let me = std::env::current_exe().ok().map(|e| rf_win::package::launch_path(&e));
    let host = host_file(settings, &data, me.as_deref());
    let _ = std::fs::write(dir.join("host.json"), serde_json::to_vec_pretty(&host).unwrap_or_default());
    let origins: Vec<String> = EXTENSION_IDS.iter().map(|id| format!("chrome-extension://{id}/")).collect();
    let manifest = json!({ "name": HOST_NAME, "description": "hyperdownload, the download manager of rustyfiles", "path": exe, "type": "stdio", "allowed_origins": origins });
    let manifest_path = dir.join("native-host.json");
    // a copy with settings of its own (a test copy) never points the user's browsers at its add-on
    let test_copy = std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some_and(|d| !d.is_empty());
    if !test_copy {
        // The add-on's own registration FIRST, and waited for: Firefox's host, "Open with" for .torrent files and magnet links
        // when nothing else takes them (HyperDownload issues 6 and 7). It also writes the browsers' manifest, with the extension
        // ids IT knows: an add-on older than a new id (the Chrome Web Store's, added 2026-12-05) would put the manifest back to its
        // own list if it ran after ours, and the store's extension would say "Not connected". So ours is written after it, below.
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--register");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if let Ok(child) = cmd.spawn() {
            // (a few registry writes and one small file: done long before this; a stuck one is stopped, so
            // it cannot finish late and write its own manifest over ours)
            wait_or_kill(child, Duration::from_secs(3));
        }
    }
    if std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).unwrap_or_default()).is_err() || test_copy {
        return;
    }
    #[cfg(windows)]
    for key in HOST_KEYS {
        if let Ok(k) = windows_registry::CURRENT_USER.create(format!("{key}\\{HOST_NAME}")) {
            let _ = k.set_string("", manifest_path.to_string_lossy().as_ref());
        }
    }
}

/// Whether the browsers' manifest beside the add-on allows every extension id this rustyfiles knows. Pure.
fn manifest_allows_all(manifest: &Value) -> bool {
    let allowed: Vec<&str> = manifest["allowed_origins"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    EXTENSION_IDS.iter().all(|id| allowed.iter().any(|o| o.trim_end_matches('/') == format!("chrome-extension://{id}")))
}

/// At a start of rustyfiles: when the add-on is installed and its browsers' manifest does not allow an extension id this version
/// knows (the manifest was written by an older rustyfiles, before the extension was in a store), it is written again. Without
/// this an updated rustyfiles would only do so the next time IT starts the add-on, which someone who only downloads from the
/// browser never does. Blocking (see [`register_host_with`]): call it off the interface thread.
pub fn refresh_host_if_stale() {
    let Some(exe) = crate::addons::program(ID) else { return };
    let Some(dir) = exe.parent() else { return };
    let current = std::fs::read(dir.join("native-host.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if !current.is_some_and(|m| manifest_allows_all(&m)) {
        register_host();
    }
}

/// Before the add-on is removed: the browsers forget the host.
pub fn unregister_host() {
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some_and(|d| !d.is_empty()) {
        return;
    }
    // the add-on's own entries first, while its program is still there (Firefox's host, "Open with", the magnet handler it set)
    if let Some(exe) = crate::addons::program(ID) {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--unregister");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if let Ok(child) = cmd.spawn() {
            // (a few registry writes: it is done long before this, and a stuck one is stopped, so it
            // cannot finish late and put its entries back after they are removed)
            wait_or_kill(child, std::time::Duration::from_secs(3));
        }
    }
    #[cfg(windows)]
    for key in HOST_KEYS {
        // (opened for writing: `open` alone gives a read-only key, and removing under it failed quietly)
        if let Ok(k) = windows_registry::CURRENT_USER.options().read().write().open(key) {
            let _ = k.remove_tree(HOST_NAME);
        }
    }
}

/// A browser the extension can be loaded into by hand: its name and its program.
#[derive(Clone)]
pub struct Browser {
    pub name: &'static str,
    pub exe: PathBuf,
}

/// The Chromium browsers installed here (the ones the host is registered for and Windows knows a program path of). Firefox is
/// not among them: it takes the extension as a package of its own, another way (the add-on's README).
pub fn browsers() -> Vec<Browser> {
    // (name, program, a folder its path must have, for a program name that is not the browser's own)
    // Yandex Browser, Vivaldi, Opera and Opera GX read the hosts from Chromium's and Chrome's keys (both in [`HOST_KEYS`]; their
    // DLLs name those two, and each one's extension said "Connected" in a profile of its own), so they only lacked a button here.
    // Yandex Browser's program is plain `browser.exe`.
    // The last one is where the browser's own setup puts it, under one of [`install_roots`].
    const KNOWN: [(&str, &str, Option<&str>, &str); 6] = [
        ("Chrome", "chrome.exe", None, r"Google\Chrome\Application"),
        ("Edge", "msedge.exe", None, r"Microsoft\Edge\Application"),
        ("Brave", "brave.exe", None, r"BraveSoftware\Brave-Browser\Application"),
        ("Yandex Browser", "browser.exe", Some("yandex"), r"Yandex\YandexBrowser\Application"),
        ("Vivaldi", "vivaldi.exe", None, r"Vivaldi\Application"),
        ("Opera", "opera.exe", None, r"Programs\Opera"),
    ];
    let roots = install_roots();
    KNOWN
        .iter()
        .filter_map(|&(name, exe, folder, home)| {
            let places = app_paths(exe).into_iter().chain(roots.iter().map(|r| r.join(home).join(exe)));
            first_program(places, folder, |p| p.is_file()).map(|exe| Browser { name: opera_name(name, &exe), exe })
        })
        .collect()
}

/// The first of `places` that is there and is the browser meant (see `folder` in [`browsers`]). Pure.
///
/// WHY not simply the first entry: a browser installed for the user and later for the whole PC leaves the user's old "App Paths"
/// entry behind, and it hid the one that works (Discord, 2026-12-26: Brave in Program Files was "not found").
fn first_program(places: impl IntoIterator<Item = PathBuf>, folder: Option<&str>, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    places.into_iter().find(|p| in_folder(p, folder) && is_file(p))
}

/// The folders programs are installed into: the PC's two and the user's own.
fn install_roots() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect()
}

/// Opera GX is `opera.exe` too, and Windows keeps one entry for the name: the one installed last. Its folder tells which. Pure.
fn opera_name(name: &'static str, exe: &Path) -> &'static str {
    if name == "Opera" && (in_folder(exe, Some("opera gx")) || in_folder(exe, Some("operagx"))) { "Opera GX" } else { name }
}

/// Whether a program's path has a folder named like `folder` (any case), or `folder` is none. Pure.
fn in_folder(path: &Path, folder: Option<&str>) -> bool {
    folder.is_none_or(|f| path.components().any(|c| c.as_os_str().to_string_lossy().to_lowercase().starts_with(f)))
}

/// A program's paths from Windows' "App Paths": the user's entry first, then the machine's. Not looked at whether they are there.
#[cfg(windows)]
fn app_paths(exe: &str) -> Vec<PathBuf> {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
    [windows_registry::CURRENT_USER, windows_registry::LOCAL_MACHINE]
        .iter()
        .filter_map(|root| root.open(&key).ok()?.get_string("").ok())
        .map(|p| PathBuf::from(p.trim().trim_matches('"')))
        .collect()
}

#[cfg(not(windows))]
fn app_paths(_exe: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// hyperdownload's own window program, beside its engine, when the installed version has one (0.3 and later).
pub fn window_exe() -> Option<PathBuf> {
    crate::addons::program(ID).map(|e| e.with_file_name("hyperdownload-window.exe")).filter(|p| p.is_file())
}

/// Starts hyperdownload's window with `args` (none: its list; `--settings`; `--watch <gid> <file from 1>`), with rustyfiles'
/// theme, language and look. False when the installed hyperdownload has no window (an older version): the caller does what it
/// did before (the owner's choice, 2026-12-24: hyperdownload's own window, inalterm-like, with rustyfiles' page kept behind a switch).
pub fn open_window(args: Vec<String>, cx: &mut gpui::App) -> bool {
    let Some(exe) = window_exe() else { return false };
    crate::addons_page::start_program_with(exe, args, cx);
    true
}

/// Watch a torrent's file: hyperdownload's own player when it has one (buffering, tracks, subtitles, resume), else DirectLook on
/// the engine's stream.
pub fn watch(gid: &str, file: usize, stream: PathBuf, cx: &mut gpui::App) {
    if open_window(vec!["--watch".into(), gid.to_string(), file.to_string()], cx) {
        return;
    }
    crate::look::ipc::send(crate::look::ipc::Msg::Show(stream, crate::look::ShowOpts::default()), true);
}

/// A torrent's start or end as a Windows notification (when `hd_torrent_notices` is on): Watch for a video while it downloads, Show
/// in folder once it is done; a click on the notification itself does the same. The start and the end share one tag, so the end
/// replaces the start. Called on the download's own thread; the notification is posted on a thread of its own (toast_post::show).
/// (the owner, 2026-12-24: "torrent indirmesi başlayınca bir de bildirim versin, bitince vs.")
#[cfg(windows)]
fn torrent_notice(gid: &str, title: &str, name: &str, watch: Option<(PathBuf, String, usize)>, done: Option<PathBuf>) {
    let tag = format!("hd-{gid}");
    let mut buttons = Vec::new();
    if watch.is_some() {
        buttons.push(rf_win::toast_post::Button { label: crate::t!("İzle").to_string(), argument: "watch".into() });
    }
    if done.is_some() {
        buttons.push(rf_win::toast_post::Button { label: crate::t!("Klasörde göster").to_string(), argument: "show".into() });
    }
    let launch = if watch.is_some() { "watch" } else if done.is_some() { "show" } else { "" };
    let toast = rf_win::toast_post::Toast { tag: &tag, title, lines: &[name], launch, buttons: &buttons, stays: false };
    let r = rf_win::toast_post::show(crate::installer::APP_ID, &toast, move |arg| match arg.as_str() {
        "watch" => {
            if let Some((p, live, file)) = &watch {
                // hyperdownload's own player when it has one, else DirectLook (this runs on Windows' thread: no app context here)
                match window_exe() {
                    Some(exe) => {
                        let _ = std::process::Command::new(exe).arg("--watch").arg(live).arg(file.to_string()).spawn();
                    }
                    None => crate::look::ipc::send(crate::look::ipc::Msg::Show(p.clone(), crate::look::ShowOpts::default()), true),
                }
            }
        }
        "show" => {
            if let Some(p) = &done {
                crate::dock::actions::run_rustyfiles(crate::dock::actions::show_in_folder_args(p));
            }
        }
        _ => {}
    });
    if let Err(e) = r {
        log::debug!("hyperdownload: the torrent notification was not shown: {e}");
    }
}

#[cfg(not(windows))]
fn torrent_notice(_gid: &str, _title: &str, _name: &str, _watch: Option<(PathBuf, String, usize)>, _done: Option<PathBuf>) {}

/// Shows a download HyperDownload already has (handed over by the browser) as a card, into the Downloads folder.
pub fn follow(gid: String, cx: &mut gpui::App) {
    let dir = download_folder(cx.global::<crate::settings::Settings>()).unwrap_or_default();
    download_source(Source::Follow(gid), dir, cx)
}

/// Where the browsers' downloads go: the folder chosen in Settings › Add-ons, else the Downloads folder.
pub fn download_folder(s: &crate::settings::Settings) -> Option<PathBuf> {
    let chosen = s.hd_downloads.trim();
    if !chosen.is_empty() {
        return Some(PathBuf::from(chosen));
    }
    dirs::download_dir()
}

/// Where the add-on keeps its lists, its torrent session and `rpc.json`.
fn data_dir() -> Option<PathBuf> {
    crate::settings::local_data_dir().map(|d| d.join("hyperdownload"))
}

/// A running HyperDownload: its address and secret.
#[derive(Clone)]
pub struct Rpc {
    port: u16,
    token: String,
}

/// Why nothing can be downloaded.
#[derive(Debug)]
pub enum Unavailable {
    /// The add-on is not installed (Settings > Eklentiler).
    NotInstalled,
    /// It was started but did not answer.
    NoAnswer(String),
}

impl Rpc {
    /// One JSON-RPC call; the secret goes first, as aria2 wants it.
    pub fn call(&self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        let mut p = vec![json!(format!("token:{}", self.token))];
        p.extend(params);
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": p });
        // (never through a proxy: with HTTP_PROXY or ALL_PROXY set, a call to this PC went to the proxy and the add-on "did not start")
        let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).timeout_global(Some(Duration::from_secs(10))).http_status_as_error(false).build().into();
        let resp = agent
            .post(&format!("http://127.0.0.1:{}/jsonrpc", self.port))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|e| e.to_string())?;
        let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        match v.get("error") {
            Some(e) => Err(e.get("message").and_then(Value::as_str).unwrap_or("error").to_string()),
            None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
        }
    }
}

fn read_rpc(dir: &Path) -> Option<Rpc> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir.join("rpc.json")).ok()?).ok()?;
    Some(Rpc { port: u16::try_from(v.get("port")?.as_u64()?).ok()?, token: v.get("token")?.as_str()?.to_string() })
}

fn answers(r: &Rpc) -> bool {
    is_there(&r.call("aria2.getVersion", vec![]))
}

/// One too busy to answer in time is there too: taken for a dead one, its `rpc.json` was removed and nobody found it any more.
fn is_there(answer: &Result<Value, String>) -> bool {
    answer.as_ref().map_or_else(|e| e.starts_with("timeout"), |_| true)
}

/// Whether the add-on's answer says that it knows no download of that id (any more).
fn is_forgotten(error: &str) -> bool {
    error.eq_ignore_ascii_case("no such download")
}

/// How long an add-on that does not answer is asked before it is looked for anew.
const GONE_AFTER: Duration = Duration::from_secs(5);

/// The running add-on, if it is running (it is not started: a page that only looks must not start it). Blocking: off the UI thread.
pub fn running() -> Option<Rpc> {
    read_rpc(&data_dir()?).filter(answers)
}

/// "Bağlantıdan indir…": asks for a link (one on the clipboard is filled in) and downloads it into `dir` with HyperDownload.
pub fn ask_link(dir: PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
    use crate::prompt::{Button, Kind};
    let initial = cx.read_from_clipboard().and_then(|c| c.text()).map(|t| t.trim().to_string()).filter(|t| is_link(t)).unwrap_or_default();
    crate::prompt::show(
        crate::t!("Bağlantıdan indir"),
        Some(format!("{} {}", crate::t!("Dosya bu klasöre indirilir:"), dir.display())),
        Some((initial, "https://… / magnet:?…".to_string())),
        vec![
            Button::new(crate::t!("İndir"), Kind::Primary, move |text, _, cx| {
                let url = text.unwrap_or_default().trim().to_string();
                if !is_link(&url) {
                    return Err(crate::t!("Bir http, https ya da magnet bağlantısı yazın").to_string());
                }
                download(url, dir.clone(), cx);
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// The running add-on, started first when it is not running. Blocking (up to ~15 s the first time): call it off the UI thread.
pub fn connect() -> Result<Rpc, Unavailable> {
    let dir = data_dir().ok_or(Unavailable::NoAnswer("no data folder".into()))?;
    if let Some(r) = read_rpc(&dir).filter(answers) {
        return Ok(r);
    }
    let exe = crate::addons::program(ID).ok_or(Unavailable::NotInstalled)?;
    register_host();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::remove_file(dir.join("rpc.json"));
    let downloads = download_folder(&crate::settings::Settings::load_readonly().unwrap_or_default()).unwrap_or_else(|| dir.clone());
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("serve").arg("--data").arg(&dir).arg("--downloads").arg(&downloads);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // no console window; not tied to this process (it goes on with the downloads when rustyfiles closes)
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // (the variables of a test copy are not handed on: the add-on has its own folders by its arguments)
    cmd.env_remove("RUSTYFILES_CONFIG_DIR");
    cmd.spawn().map_err(|e| Unavailable::NoAnswer(format!("{}: {e}", exe.display())))?;
    let until = Instant::now() + Duration::from_secs(15);
    let mut refused = None;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(150));
        if let Some(r) = read_rpc(&dir) {
            let answer = r.call("aria2.getVersion", vec![]);
            if is_there(&answer) {
                return Ok(r);
            }
            refused = answer.err();
        }
    }
    Err(Unavailable::NoAnswer(not_reached(refused.as_deref())))
}

/// What is said after the wait. The add-on writes `rpc.json` once it listens, so with a `refused` answer it did start and something on
/// this PC stands between (a program that changes connections did, Discord 2026-12-28): "did not start" alone sent people looking for
/// the wrong thing. Pure.
fn not_reached(refused: Option<&str>) -> String {
    match refused {
        Some(e) => format!("hyperdownload started, but rustyfiles cannot reach it on 127.0.0.1 ({e}). A VPN, a proxy or a DPI bypass program may be in the way."),
        None => "hyperdownload did not start".into(),
    }
}

/// Downloads in progress by their unfinished file (`<file>.hdpart`): the share done, for that file's icon in its folder.
static PART_PROGRESS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, f32>>> = std::sync::LazyLock::new(Default::default);

/// How far the download behind this unfinished file (`<file>.hdpart`) is, 0 to 1, while rustyfiles follows it.
pub fn part_progress(part: &Path) -> Option<f32> {
    // (a debug build can be shown one without a download: `RUSTYFILES_TRY_PART=<file>.hdpart|0.4`)
    #[cfg(debug_assertions)]
    if let Some((p, f)) = std::env::var("RUSTYFILES_TRY_PART").ok().as_deref().and_then(|v| v.rsplit_once('|'))
        && Path::new(p) == part
    {
        return f.parse().ok();
    }
    PART_PROGRESS.lock().ok()?.get(part).copied()
}

/// The unfinished file a following loop has marked, taken off when the loop ends, however it ends.
struct PartMark(Option<PathBuf>);

impl PartMark {
    fn set(&mut self, file: &Path, done: u64, total: u64) {
        let mut part = file.as_os_str().to_os_string();
        part.push(".hdpart");
        let part = PathBuf::from(part);
        if let Ok(mut m) = PART_PROGRESS.lock() {
            m.insert(part.clone(), (done as f64 / total.max(1) as f64).clamp(0., 1.) as f32);
        }
        self.0 = Some(part);
    }
}

impl Drop for PartMark {
    fn drop(&mut self) {
        if let (Some(p), Ok(mut m)) = (self.0.take(), PART_PROGRESS.lock()) {
            m.remove(&p);
        }
    }
}

/// What a download's status says, read from aria2's `tellStatus`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub status: String,
    pub total: u64,
    pub done: u64,
    pub speed: u64,
    pub error: String,
    /// The file (an HTTP download's), once known.
    pub path: Option<PathBuf>,
}

pub fn seen(v: &Value) -> Seen {
    let num = |k: &str| v.get(k).and_then(Value::as_str).and_then(|s| s.parse().ok()).unwrap_or(0);
    let path = v.get("files").and_then(Value::as_array).and_then(|f| f.first()).and_then(|f| f.get("path")).and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from);
    Seen {
        status: v.get("status").and_then(Value::as_str).unwrap_or_default().to_string(),
        total: num("totalLength"),
        done: num("completedLength"),
        speed: num("downloadSpeed"),
        error: v.get("errorMessage").and_then(Value::as_str).unwrap_or_default().to_string(),
        path,
    }
}

/// The name a link's download is shown under before the server has said (the URL's last part, or the magnet's name).
pub fn label_of(url: &str) -> String {
    if url.starts_with("magnet:") {
        if let Some(dn) = url.split(['?', '&']).find_map(|kv| kv.strip_prefix("dn=")) {
            return crate::bookmarks::percent_decode(&dn.replace('+', " "));
        }
        return "magnet".into();
    }
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    crate::bookmarks::percent_decode(no_query.rsplit('/').find(|s| !s.is_empty()).unwrap_or(url))
}

/// Whether a text is a link HyperDownload takes (http, https, magnet).
pub fn is_link(text: &str) -> bool {
    // Check the first bytes first: pasting a large block of text into a folder must not copy and scan all of it
    // just to learn it does not start with a link scheme.
    let t = text.trim();
    let b = t.as_bytes();
    let prefix = |p: &str| b.len() >= p.len() && b[..p.len()].eq_ignore_ascii_case(p.as_bytes());
    (prefix("http://") || prefix("https://") || prefix("magnet:?")) && !t.contains(char::is_whitespace)
}

/// Downloads `url` into `dir` as a card of the Status Center. When the add-on is missing, says so and offers its page.
/// A torrent's file list, sent from the download's thread to the window to be chosen from: its name, the files (path, bytes), the
/// ones suggested, and where the answer goes (`None`: cancelled).
type Ask = (String, Vec<(String, u64)>, Vec<usize>, std::sync::mpsc::Sender<Option<Vec<usize>>>);

/// Shows the torrent's files as a folder tree with check boxes over a main window (the one in front when it is one); "İndir" sends
/// the ticked ones (`torrent_choice`). Without a main window the suggested files are taken.
fn ask_files(name: String, files: Vec<(String, u64)>, suggested: Vec<usize>, reply: std::sync::mpsc::Sender<Option<Vec<usize>>>, cx: &mut gpui::App) {
    let mains = crate::workspace::main_windows(cx);
    // (only a main window paints the choice: one in front that is Settings or DirectLook would leave the download waiting)
    let win = cx.active_window().filter(|w| mains.iter().any(|m| m.window_id() == w.window_id())).or_else(|| mains.first().copied());
    let Some(win) = win else {
        let _ = reply.send(Some(suggested));
        return;
    };
    let fallback = reply.clone();
    let shown = win.update(cx, move |_, window, cx| crate::torrent_choice::open(name, files, suggested, reply, window, cx));
    if shown.is_err() {
        let _ = fallback.send(None);
    }
}

/// What is downloaded: a link (http, https, magnet) or a `.torrent` file.
#[derive(Clone, Debug)]
pub enum Source {
    Link(String),
    TorrentFile(PathBuf),
    /// A download HyperDownload already has (one the browser extension handed it), by its GID.
    Follow(String),
}

/// Where a finished download came from, kept for the Downloads page's tooltip. A download the browser extension handed over is
/// followed by its GID, so its address is the one the add-on's status names; the GID itself was kept before, and the tooltip
/// showed `0000000000000006` (hyperdownload issue 8). Pure.
fn history_source(source: &Source, url: &str, status: &Value) -> String {
    match source {
        Source::Follow(_) => status.pointer("/files/0/uris/0/uri").and_then(Value::as_str).unwrap_or_default().to_string(),
        _ => url.to_string(),
    }
}

/// Standard base64 (with padding), as aria2's `addTorrent` takes the torrent file.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// A link pasted into a folder (Ctrl+V with a link and no files on the clipboard): asks whether to download it there.
pub fn offer_pasted_link(url: String, dir: PathBuf, cx: &mut gpui::App) {
    use crate::prompt::{Button, Kind};
    let Some(win) = cx.active_window() else { return };
    let _ = win.update(cx, move |_, window, cx| {
        crate::prompt::show(
            crate::t!("Bağlantı bu klasöre indirilsin mi?"),
            Some(url.clone()),
            None,
            vec![
                Button::new(crate::t!("İndir"), Kind::Primary, move |_, _, cx| {
                    download(url.clone(), dir.clone(), cx);
                    Ok(())
                }),
                Button::cancel(),
            ],
            window,
            cx,
        );
    });
}

/// Downloads `url` into `dir` as a card of the Status Center. When the add-on is missing, says so and offers its page.
pub fn download(url: String, dir: PathBuf, cx: &mut gpui::App) {
    download_source(Source::Link(url), dir, cx)
}

/// A `.torrent` file's download, into `dir`.
pub fn download_torrent(file: PathBuf, dir: PathBuf, cx: &mut gpui::App) {
    download_source(Source::TorrentFile(file), dir, cx)
}

/// Whether a download was paused (`true`) or resumed elsewhere, from what the add-on said the last time and says now. Only a change
/// counts: right after the card's own button the answer can still be the old one. Pure.
fn changed_elsewhere(last: &str, now: &str, paused: bool) -> Option<bool> {
    match now {
        "paused" if !paused && last != now => Some(true),
        "active" | "waiting" if paused && last == "paused" => Some(false),
        _ => None,
    }
}

pub fn download_source(source: Source, dir: PathBuf, cx: &mut gpui::App) {
    let label = match &source {
        Source::Link(u) => label_of(u),
        Source::TorrentFile(p) => p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        Source::Follow(_) => crate::t!("tarayıcıdan").to_string(),
    };
    let url = match &source {
        Source::Link(u) => u.clone(),
        Source::TorrentFile(p) => p.display().to_string(),
        Source::Follow(g) => g.clone(),
    };
    let title = format!("{} {}", crate::t!("İndiriliyor:"), label);
    let shown_dir = dir.clone();
    // a torrent's file list is chosen in a window: the download's thread asks the window through this
    let (ask_tx, mut ask_rx) = futures::channel::mpsc::unbounded::<Ask>();
    // a video of a torrent can be watched while it downloads: the card gets an "İzle" button (its id is known once it is made)
    let card = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (watch_tx, mut watch_rx) = futures::channel::mpsc::unbounded::<(PathBuf, String, usize)>();
    {
        let card = card.clone();
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some((path, live, file)) = watch_rx.next().await {
                let id = card.load(std::sync::atomic::Ordering::Relaxed);
                let _ = cx.update(|cx| {
                    let p = path.clone();
                    let run: std::rc::Rc<dyn Fn(&mut gpui::App)> = std::rc::Rc::new(move |cx| watch(&live, file, p.clone(), cx));
                    crate::status_center::set_live_action(cx, id, (crate::t!("İzle").to_string(), run));
                });
            }
        })
        .detach();
    }
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some((name, files, suggested, reply)) = ask_rx.next().await {
            let _ = cx.update(|cx| ask_files(name, files, suggested, reply, cx));
        }
    })
    .detach();
    let card_of_thread = card.clone();
    // (read here, on the interface thread: the download's own thread has no settings of its own)
    let notices = cx.global::<crate::settings::Settings>().hd_torrent_notices;
    let id = crate::status_center::start_with_id(
        cx,
        title,
        move |t: Arc<rf_win::fileops::Tracker>| {
            let card = card_of_thread;
            let mut rpc = match connect() {
                Ok(r) => r,
                Err(Unavailable::NotInstalled) => anyhow::bail!("{}", crate::t!("hyperdownload kurulu değil: Ayarlar › Eklentiler'den kurabilirsiniz")),
                Err(Unavailable::NoAnswer(e)) => anyhow::bail!("{e}"),
            };
            let options = json!({ "dir": dir.display().to_string() });
            let gid = match &source {
                Source::Link(u) => rpc.call("aria2.addUri", vec![json!([u]), options]),
                Source::TorrentFile(p) => {
                    let bytes = std::fs::read(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
                    rpc.call("aria2.addTorrent", vec![json!(base64(&bytes)), json!([]), options])
                }
                Source::Follow(g) => Ok(json!(g)),
            }
            .map_err(anyhow::Error::msg)?;
            let gid = gid.as_str().unwrap_or_default().to_string();
            let mut paused = false;
            let mut last_status = String::new();
            let mut asked = false;
            let mut offered = false;
            let mut told_start = false;
            let mut watch_path: Option<(PathBuf, String, usize)> = None;
            let mut mark = PartMark(None);
            // since when the add-on has not answered
            let mut silent: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(300));
                if t.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = rpc.call("aria2.remove", vec![json!(gid)]);
                    let _ = rpc.call("aria2.removeDownloadResult", vec![json!(gid)]);
                    return Ok(false);
                }
                let want_pause = t.paused.load(std::sync::atomic::Ordering::Relaxed);
                if want_pause != paused {
                    // (asked again the next time round when it did not get through)
                    if rpc.call(if want_pause { "aria2.pause" } else { "aria2.unpause" }, vec![json!(gid)]).is_ok() {
                        paused = want_pause;
                    }
                }
                let v = match rpc.call("aria2.tellStatus", vec![json!(gid)]) {
                    Ok(v) => v,
                    // taken off its list elsewhere (its own window, another rustyfiles): the card went on "downloading" for ever
                    // (issue 7580)
                    Err(e) if is_forgotten(&e) => return Ok(false),
                    Err(_) => {
                        // It ended, or was started again with another port and secret: the card asked the old one for ever.
                        let since = *silent.get_or_insert_with(Instant::now);
                        if since.elapsed() >= GONE_AFTER {
                            match running() {
                                Some(r) => rpc = r,
                                None => anyhow::bail!("{}", crate::t!("hyperdownload kapandı")),
                            }
                            silent = None;
                        }
                        continue;
                    }
                };
                silent = None;
                let s = seen(&v);
                // paused or resumed on the Downloads page or in the add-on's own window: the card says so too, and its button does the
                // right thing (it went on showing "downloading", and its first click paused what was paused)
                if let Some(now) = changed_elsewhere(&last_status, &s.status, paused) {
                    let _ = t.paused.compare_exchange(paused, now, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
                    paused = now;
                }
                last_status.clone_from(&s.status);
                t.bytes.set(s.done, s.total.max(s.done));
                // the card shows this same speed as the Downloads page (issue 5687)
                t.bytes.report_speed(s.speed);
                // the unfinished file's icon in its folder shows how far it is (an HTTP download's, whose size is known)
                if let Some(p) = s.path.as_ref().filter(|_| s.total > 0 && v.get("hdKind").and_then(Value::as_str) != Some("torrent")) {
                    mark.set(p, s.done, s.total);
                }
                // the card's molten bar (the connections' pieces, or a torrent's piece map)
                let card_id = card.load(std::sync::atomic::Ordering::Relaxed);
                if card_id != 0 {
                    let shape = (s.status == "active" || s.status == "paused").then(|| crate::downloads_view::shape_of(&v));
                    crate::downloads_view::set_shape(card_id, shape);
                }
                let name = s
                    .path
                    .as_ref()
                    .filter(|_| v.get("hdKind").and_then(Value::as_str) != Some("torrent"))
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .or_else(|| v.pointer("/bittorrent/info/name").and_then(Value::as_str).map(str::to_string));
                // a magnet still getting its file list says so, instead of standing at 0 with nothing going on
                let name = if crate::downloads_view::is_searching(&v) {
                    Some(match name {
                        Some(n) if !n.is_empty() => format!("{n} · {}", crate::t!("Eşler aranıyor…")),
                        _ => crate::t!("Eşler aranıyor…").to_string(),
                    })
                } else {
                    name
                };
                (t.on_progress)(1, 0, name);
                // a torrent whose file list waits for the user's choice
                if s.status == "waiting" && v.get("hdChoice").and_then(Value::as_bool) == Some(true) && !asked {
                    asked = true;
                    let choices = rpc.call("hd.choices", vec![]).unwrap_or(Value::Null);
                    let mine = choices.as_array().and_then(|a| a.iter().find(|c| c.get("gid").and_then(Value::as_str) == Some(gid.as_str()))).cloned();
                    if let Some(c) = mine {
                        let n = |v: &Value| v.as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                        let files: Vec<(String, u64)> = c["files"].as_array().map(|a| a.iter().map(|f| (f["path"].as_str().unwrap_or_default().to_string(), n(&f["length"]))).collect()).unwrap_or_default();
                        let suggested: Vec<usize> = c["suggested"].as_array().map(|a| a.iter().map(|i| n(i) as usize).filter(|i| *i > 0).map(|i| i - 1).collect()).unwrap_or_default();
                        let (tx, rx) = std::sync::mpsc::channel();
                        let name = c["name"].as_str().unwrap_or_default().to_string();
                        let _ = ask_tx.unbounded_send((name, files, suggested, tx));
                        let answer = loop {
                            if t.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                break None;
                            }
                            match rx.recv_timeout(Duration::from_millis(300)) {
                                Ok(a) => break a,
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(_) => break None,
                            }
                        };
                        match answer {
                            Some(files) => {
                                let list: Vec<Value> = files.iter().map(|i| json!((i + 1).to_string())).collect();
                                rpc.call("hd.choose", vec![json!(gid), json!(list)]).map_err(anyhow::Error::msg)?;
                            }
                            None => {
                                let _ = rpc.call("aria2.remove", vec![json!(gid)]);
                                return Ok(false);
                            }
                        }
                    }
                    continue;
                }
                // a torrent's video: offered for watching while it downloads (from the add-on's local stream)
                if !offered && s.status == "active" && v.get("hdKind").and_then(Value::as_str) == Some("torrent") {
                    let main = v.get("hdMainFile").and_then(Value::as_str).and_then(|m| m.parse::<usize>().ok());
                    let file = main.and_then(|m| v["files"].as_array().and_then(|f| f.get(m - 1)).and_then(|f| f["path"].as_str()).map(str::to_string));
                    // (a magnet, or a torrent whose files were chosen, gets a GID of its own once it runs: `tellStatus` names it and
                    // `hd.streamUrl` takes only that one; with the GID it was added under it said "only a torrent's files stream" and
                    // Watch never came. Seen on the Mac with HyperDownload 0.2.0, the add-on's rpc.rs works the same way here.)
                    let live = v.get("gid").and_then(Value::as_str).unwrap_or(gid.as_str());
                    if let (Some(m), Some(file)) = (main, file)
                        && rf_player::can_open(Path::new(&file))
                        && let Ok(url) = rpc.call("hd.streamUrl", vec![json!(live), json!(m.to_string())])
                        && let Some(url) = url.as_str()
                    {
                        let name = Path::new(&file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let _ = watch_tx.unbounded_send((crate::look::stream::path(url, &name), live.to_string(), m));
                        offered = true;
                        watch_path = Some((crate::look::stream::path(url, &name), live.to_string(), m));
                    }
                }
                // a torrent says it started, once, as a Windows notification (with Watch when its main file plays)
                if notices && !told_start && s.status == "active" && v.get("hdKind").and_then(Value::as_str) == Some("torrent") && !crate::downloads_view::is_searching(&v) {
                    told_start = true;
                    let tname = v.get("hdTitle").and_then(Value::as_str).filter(|n| !n.is_empty()).or_else(|| v.pointer("/bittorrent/info/name").and_then(Value::as_str)).unwrap_or_default().to_string();
                    torrent_notice(&gid, crate::t!("Torrent indiriliyor"), &tname, watch_path.clone(), None);
                }
                match s.status.as_str() {
                    "complete" => {
                        // the Downloads page's "Finished" list (keep the result in the add-on so hyperdownload-window's Finished list keeps browser downloads)
                        let torrent = v.get("hdKind").and_then(Value::as_str) == Some("torrent");
                        let tname = v.pointer("/bittorrent/info/name").and_then(Value::as_str).map(str::to_string);
                        let tdir = v.get("dir").and_then(Value::as_str).map(PathBuf::from);
                        let place = match (torrent, &tname, &tdir) {
                            (true, Some(n), Some(d)) => Some(d.join(n)),
                            _ => s.path.clone(),
                        };
                        if notices && torrent && let Some(place) = &place {
                            torrent_notice(&gid, crate::t!("Torrent indirildi"), tname.as_deref().unwrap_or_default(), None, Some(place.clone()));
                        }
                        if let Some(place) = place {
                            let name = if torrent { tname.unwrap_or_default() } else { place.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() };
                            crate::hd_history::record(crate::hd_history::Entry {
                                name,
                                path: place,
                                size: s.total.max(s.done),
                                source: history_source(&source, &url, &v),
                                torrent,
                                finished_ms: crate::hd_history::now_ms(),
                            });
                        }
                        if let Some(p) = s.path {
                            t.results.lock().unwrap().push((PathBuf::from(&url), p));
                        }
                        (t.on_progress)(1, 1, None);
                        return Ok(true);
                    }
                    "error" => anyhow::bail!("{}", s.error),
                    "removed" => return Ok(false),
                    _ => {}
                }
            }
        },
        Some(Box::new(move |_ok, cx| {
            // (the folder the file came into shows it at once: it is watched, as after a copy)
            let _ = (&shown_dir, cx);
        })),
    );
    card.store(id, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_registration_is_stopped_not_left_to_finish_late() {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        let child = cmd.stdout(std::process::Stdio::null()).spawn().expect("a sleeping child");
        let started = Instant::now();
        wait_or_kill(child, Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5), "the stuck child was stopped, not waited out");
    }

    /// A download taken from the browser keeps its address, not its GID; a link or a torrent file keeps what it was started with.
    #[test]
    fn a_browsers_old_entry_does_not_hide_the_one_that_is_there() {
        let (old, new) = (PathBuf::from("/user/BraveSoftware/brave.exe"), PathBuf::from("/pc/BraveSoftware/brave.exe"));
        let there = |p: &std::path::Path| p.starts_with("/pc");
        assert_eq!(super::first_program([old.clone(), new.clone()], None, there), Some(new.clone()));
        assert_eq!(super::first_program([old.clone()], None, there), None);
        // `browser.exe` of another program is not Yandex Browser, and the next place is still looked at
        let yandex = PathBuf::from("/pc/Yandex/YandexBrowser/browser.exe");
        assert_eq!(super::first_program([PathBuf::from("/pc/Other/browser.exe"), yandex.clone()], Some("yandex"), there), Some(yandex));
    }

    #[test]
    fn a_download_from_the_browser_keeps_its_address_not_its_id() {
        let status = json!({ "files": [{ "uris": [{ "uri": "https://example.com/a/photo.jpg", "status": "used" }] }] });
        let follow = Source::Follow("0000000000000006".into());
        assert_eq!(history_source(&follow, "0000000000000006", &status), "https://example.com/a/photo.jpg");
        assert_eq!(history_source(&follow, "0000000000000006", &json!({ "hdKind": "torrent" })), "");
        let link = Source::Link("https://example.com/b.zip".into());
        assert_eq!(history_source(&link, "https://example.com/b.zip", &status), "https://example.com/b.zip");
    }

    /// The store's extension can only talk to the program when the manifest names its id: a manifest an older rustyfiles wrote
    /// (the unpacked id alone) is found wanting, one with every id is not.
    #[test]
    fn a_manifest_without_a_known_extension_id_is_written_again() {
        let old = json!({ "allowed_origins": ["chrome-extension://pbnficneolckhnkmpagjimjbhjahcepa/"] });
        assert!(!manifest_allows_all(&old));
        let all: Vec<String> = EXTENSION_IDS.iter().map(|id| format!("chrome-extension://{id}/")).collect();
        assert!(manifest_allows_all(&json!({ "allowed_origins": all })));
        assert!(!manifest_allows_all(&json!({})));
        assert!(EXTENSION_IDS.iter().all(|id| id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))), "an extension id is 32 letters a to p");
    }

    /// HyperDownload issue 1: the host file says the folder the settings HAVE, not the one a file read back a moment later had.
    #[test]
    fn the_host_file_names_the_folder_chosen_in_settings() {
        let data = Path::new("data-folder");
        let mut s = crate::settings::Settings::default();
        s.hd_downloads = "chosen-folder".into();
        let host = host_file(&s, data, Some(Path::new("rustyfiles.exe")));
        assert_eq!(host["downloads"], json!("chosen-folder"));
        assert_eq!(host["data"], json!("data-folder"));
        assert_eq!(host["rustyfiles"], json!("rustyfiles.exe"));
        // none chosen: Windows' Downloads folder (or the data folder where Windows names none), never an empty text
        s.hd_downloads = "  ".into();
        let host = host_file(&s, data, None);
        assert!(host["downloads"].as_str().is_some_and(|d| !d.trim().is_empty()));
        assert_ne!(host["downloads"], json!("chosen-folder"));
    }

    #[test]
    fn a_status_is_read_from_arias_strings() {
        let v = json!({ "status": "active", "totalLength": "1000", "completedLength": "250", "downloadSpeed": "50",
                        "files": [{ "path": "C:\\d\\a.zip" }], "errorMessage": "" });
        let s = seen(&v);
        assert_eq!((s.status.as_str(), s.total, s.done, s.speed), ("active", 1000, 250, 50));
        assert_eq!(s.path, Some(PathBuf::from("C:\\d\\a.zip")));
        assert_eq!(seen(&json!({ "files": [{ "path": "" }] })).path, None);
    }

    #[test]
    fn an_add_on_that_started_but_cannot_be_reached_says_so() {
        assert_eq!(not_reached(None), "hyperdownload did not start");
        let text = not_reached(Some("io: Connection refused"));
        assert!(text.contains("started, but") && text.contains("io: Connection refused"), "{text}");
    }

    #[test]
    fn a_busy_add_on_is_not_taken_for_a_dead_one() {
        assert!(super::is_there(&Ok(serde_json::json!({ "version": "1.37.0" }))));
        assert!(super::is_there(&Err(ureq::Error::Timeout(ureq::Timeout::Global).to_string())));
        assert!(!super::is_there(&Err(ureq::Error::ConnectionFailed.to_string())));
    }

    #[test]
    fn a_download_the_add_on_forgot_is_told_from_one_that_cannot_be_asked_about_now() {
        assert!(super::is_forgotten("no such download"));
        assert!(!super::is_forgotten(&ureq::Error::Timeout(ureq::Timeout::Global).to_string()));
        assert!(!super::is_forgotten(&ureq::Error::ConnectionFailed.to_string()));
    }

    #[test]
    fn base64_is_the_standard_one() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn a_plain_browser_exe_counts_only_from_yandex_s_folder() {
        use std::path::Path;
        assert!(super::in_folder(Path::new(r"C:\Program Files\Yandex\YandexBrowser\Application\browser.exe"), Some("yandex")));
        assert!(super::in_folder(Path::new(r"C:\Users\a\AppData\Local\Yandex\YandexBrowser\Application\browser.exe"), Some("yandex")));
        assert!(!super::in_folder(Path::new(r"C:\Program Files\Other\browser.exe"), Some("yandex")), "another program called browser.exe");
        assert!(super::in_folder(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), None));
    }

    #[test]
    fn opera_gx_is_told_from_opera_by_its_folder() {
        use std::path::Path;
        assert_eq!(super::opera_name("Opera", Path::new(r"C:\Users\a\AppData\Local\Programs\Opera GX\opera.exe")), "Opera GX");
        assert_eq!(super::opera_name("Opera", Path::new(r"D:\Browsers\OperaGX\opera.exe")), "Opera GX");
        assert_eq!(super::opera_name("Opera", Path::new(r"C:\Users\a\AppData\Local\Programs\Opera\opera.exe")), "Opera");
        assert_eq!(super::opera_name("Vivaldi", Path::new(r"D:\Opera GX\vivaldi.exe")), "Vivaldi");
    }

    #[test]
    fn links_and_their_names() {
        assert!(is_link("https://example.com/a.zip"));
        assert!(is_link(" magnet:?xt=urn:btih:abc&dn=Big+Buck+Bunny "));
        assert!(!is_link("C:\\folder"));
        assert!(!is_link("https://a b"));
        assert!(is_link("HTTPS://example.com/a.zip"));
        assert!(is_link("Magnet:?xt=urn:btih:abc"));
        assert!(!is_link("https://example.com/a b.zip"));
        assert!(!is_link(&"word ".repeat(20_000)));
        assert_eq!(label_of("https://example.com/files/a.zip?x=1"), "a.zip");
        assert_eq!(label_of("magnet:?xt=urn:btih:abc&dn=Big+Buck+Bunny"), "Big Buck Bunny");
    }

    /// A link writes a space or a letter outside English as `%xx`: the card said "My%20Report%20%C3%BC.pdf".
    #[test]
    fn a_links_name_is_shown_with_its_letters_not_their_codes() {
        assert_eq!(label_of("https://example.com/files/My%20Report%20%C3%BC.pdf?x=1"), "My Report ü.pdf");
        assert_eq!(label_of("magnet:?xt=urn:btih:abc&dn=Big%20Buck%20Bunny%202%2B"), "Big Buck Bunny 2+");
        assert_eq!(label_of("magnet:?xt=urn:btih:abc&dn=%D0%A4%D0%B8%D0%BB%D1%8C%D0%BC"), "Фильм");
        // a `+` in a file's address is a plus, and a lone `%` is itself
        assert_eq!(label_of("https://example.com/C++%20notes%20100%.txt"), "C++ notes 100%.txt");
    }
}

/// Manual, end to end: the add-on installed from a zip (`HD_TEST_ZIP`, a zip with hyperdownload.exe), started by `connect`, a file
/// downloaded from a server of the test's own through the JSON-RPC, then the add-on asked to end.
/// `HD_TEST_ZIP=<zip> cargo test -p rf-app --lib hyperdownload::e2e -- --ignored --nocapture`
#[cfg(test)]
mod e2e {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    #[ignore]
    fn a_link_is_downloaded_through_the_installed_add_on() {
        let zip = PathBuf::from(std::env::var("HD_TEST_ZIP").expect("HD_TEST_ZIP"));
        let tmp = std::env::temp_dir().join(format!("rf-hd-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("out")).unwrap();
        unsafe { std::env::set_var("RUSTYFILES_CONFIG_DIR", tmp.join("cfg")) };
        // the add-on, installed as the Add-ons page does it
        use sha2::Digest;
        let sha: String = sha2::Sha256::digest(std::fs::read(&zip).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        let mut info = crate::addons::AddonInfo { id: ID.into(), name: "hyperdownload".into(), version: "0.1.0".into(), license: "MIT".into(), source: String::new(), extension: None, files: Default::default(), experimental: false, by: None, author: None, icon: None, summary: None, description: None, usage: None, locales: Default::default(), screenshots: Vec::new(), uninstall: None, uninstall_from: None };
        info.files.insert(crate::addons::arch().into(), crate::addons::FileRef { url: zip.display().to_string(), sha256: sha, size: 0 });
        crate::addons::install(&info, &|_, _| {}, &|| false).unwrap();
        // a server: 3 MB with ranges
        let body: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::sync::Arc::new(body.clone());
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                let b = served.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let (mut range, mut line) = (None, String::new());
                    loop {
                        line.clear();
                        if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                            let (a, z) = v.trim().split_once('-').unwrap();
                            range = Some((a.parse::<usize>().unwrap(), z.parse::<usize>().ok()));
                        }
                    }
                    let mut c = c;
                    let n = b.len();
                    let (a, z) = range.map_or((0, n - 1), |(a, z)| (a, z.unwrap_or(n - 1).min(n - 1)));
                    let head = if range.is_some() {
                        format!("HTTP/1.1 206 P\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{z}/{n}\r\nConnection: close\r\n\r\n", z + 1 - a)
                    } else {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n")
                    };
                    let _ = c.write_all(head.as_bytes());
                    let _ = c.write_all(&b[a..=z]);
                });
            }
        });
        let started = Instant::now();
        let rpc = connect().unwrap_or_else(|e| panic!("{e:?}"));
        eprintln!("the add-on answered after {:?}", started.elapsed());
        let gid = rpc.call("aria2.addUri", vec![json!([format!("http://127.0.0.1:{port}/e2e.bin")]), json!({ "dir": tmp.join("out").display().to_string() })]).unwrap();
        let mut last = Seen::default();
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(100));
            last = seen(&rpc.call("aria2.tellStatus", vec![gid.clone()]).unwrap());
            if last.status == "complete" || last.status == "error" {
                break;
            }
        }
        assert_eq!(last.status, "complete", "{last:?}");
        assert_eq!(std::fs::read(tmp.join("out").join("e2e.bin")).unwrap(), body);
        // a second connect finds the running one
        assert!(connect().is_ok());
        let _ = rpc.call("aria2.shutdown", vec![]);
        std::thread::sleep(Duration::from_millis(800));
        unsafe { std::env::remove_var("RUSTYFILES_CONFIG_DIR") };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_card_follows_a_pause_made_elsewhere_and_not_its_own() {
        // paused and resumed on the page
        assert_eq!(changed_elsewhere("active", "paused", false), Some(true));
        assert_eq!(changed_elsewhere("paused", "active", true), Some(false));
        assert_eq!(changed_elsewhere("paused", "waiting", true), Some(false));
        // it was paused before the card was made
        assert_eq!(changed_elsewhere("", "paused", false), Some(true));
        // the card's own button, before and after the add-on says so
        assert_eq!(changed_elsewhere("active", "active", true), None);
        assert_eq!(changed_elsewhere("active", "paused", true), None);
        assert_eq!(changed_elsewhere("paused", "paused", false), None);
        assert_eq!(changed_elsewhere("active", "complete", false), None);
    }
}
