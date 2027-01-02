//! Installing and updating through Velopack (see notes/design/2026-11-08-install-update-design.md):
//! the Setup.exe on GitHub Releases installs per user, updates come from the same Releases.
//! A copy that wasn't installed by Velopack (a dev build, scripts/install.ps1) runs without
//! updates.

use crate::settings::SettingsExt as _;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use velopack::download::{download_url_as_string, download_url_to_file};
use velopack::sources::UpdateSource;
use velopack::{VelopackAsset, VelopackAssetFeed};
use velopack::{UpdateCheck, UpdateInfo, UpdateManager, VelopackApp};

pub const REPO: &str = "https://github.com/gelenmedya/rustyfiles";
/// Where the nightly builds are published. A repository of their own: an installed copy reads only the ten newest releases of
/// [`REPO`], so a build a day there would push the stable release out of that list (and be announced everywhere a release is).
const NIGHTLY_REPO: &str = "https://github.com/gelenmedya/rustyfiles-nightly";
/// AppUserModelID of the installed app (Velopack names shortcuts "velopack.<pack id>").
pub const APP_ID: &str = "velopack.rustyfiles";

/// The id this copy's windows have on the taskbar: the portable copy's own, so that its windows neither group under the installed
/// copy's pinned button nor start the installed copy from it (discussion 1208). Notifications keep [`APP_ID`], which is the one
/// a shortcut is registered for.
pub fn window_app_id() -> &'static str {
    if rf_win::portable::data_dir().is_some() { "velopack.rustyfiles.portable" } else { APP_ID }
}

/// Whether a process started with this first argument may apply a waiting update as it starts. Velopack does that before any code
/// of ours runs, and it ends every running rustyfiles process to do it.
///
/// WHY NOT EVERY PROCESS (the updater's log: an update from 0.7.0 to 0.7.2 was applied by a process
/// started with `--pick`, that is by another program's Open dialog; the dock, the picker, the quick search and the main app in the
/// background are all started without the user asking for rustyfiles). Only a start the user means as "open rustyfiles" applies it:
/// no argument, a folder or file to open, or a Settings page. Everything that begins with `--` otherwise is a side process (and
/// the updater's own hooks, which never apply anything). The update is not lost: the next such start applies it, and so does the
/// button in Settings and in the status bar.
///
/// WHY NOT A SHELL PLACE (issue 6154, this PC, 2026-12-24, beside Explorer with the dock on): rustyfiles is the default folder handler, so
/// opening Fonts starts it with `::{CLSID}\1\Fonts`. That start applied the waiting 1.3.4 update, Velopack ended the dock and the
/// guard, then restarted rustyfiles with the same Fonts argument. The new process handed Fonts to Explorer and exited, and the
/// dock did not come back. A shell place is handed to Explorer and this process ends, so it must not apply an update.
///
/// WHY NOT A `packaged` ONE (the update of issue 1711): started by a program inside an MSIX package, we can run inside that package too
/// (an Open/Save dialog there starts us with `--pick`, and with no rustyfiles running yet that process stays as the main app). Windows
/// can send what it writes under %LOCALAPPDATA% to the package's private folder while what it deletes there is really deleted: the
/// update from 1.1.5 to 1.1.6 removed the installed `current` and put the new one where only that package sees it, and rustyfiles was
/// gone after the next restart.
pub fn applies_update_at_start(first_arg: Option<&str>, packaged: bool, pending: Option<&str>, dismissed: Option<&str>) -> bool {
    if packaged {
        return false;
    }
    // Later on the update card means this version waits for the Restart button (issue 2076): the card only hid itself, and
    // the next start applied the update anyway. A newer waiting version was never put off, so it is not held back.
    if pending.is_some() && pending == dismissed {
        return false;
    }
    match first_arg {
        None => true,
        Some(a) if a.starts_with("--settings=") => true,
        Some(a) if rf_win::default_fm::is_shell_place(a) => false,
        Some(a) => !a.starts_with("--"),
    }
}

/// First thing in `main`: Velopack's install / update / uninstall hooks run here and exit.
pub fn startup() {
    // Velopack could apply an update downloaded before Scoop took over, even with automatic checks off (discussion 7662).
    if rf_win::portable::is_scoop() {
        return;
    }
    let first = crate::args().nth(1);
    // one value only: the settings are loaded properly later, with their side effects (a full parse here also delayed every forwarded launch)
    let (dismissed, channel) = crate::settings::Settings::update_choices_only();
    set_update_channel(channel);
    // (a beta also asks: a nightly build from before it, downloaded earlier, must not be put over it, issue 6384; and so does any copy
    // with a test build waiting: it may be one from a channel the user has left since)
    let asks = dismissed.is_some() || (is_beta(env!("CARGO_PKG_VERSION")) && !is_nightly(env!("CARGO_PKG_VERSION"))) || test_build_waits();
    let pending = asks.then(manager).flatten().and_then(|um| um.get_update_pending_restart()).map(|asset| asset.Version);
    let refused = pending.as_deref().is_some_and(|v| !takes(v));
    VelopackApp::build()
        .set_auto_apply_on_startup(!refused && applies_update_at_start(first.as_deref(), rf_win::package::is_packaged(), pending.as_deref(), dismissed.as_deref()))
        // (an install registers nothing new by itself: what a new install may take over is asked in its first window, `ask_first_start`)
        .on_after_install_fast_callback(|_| after_install_or_update())
        .on_after_update_fast_callback(|_| {
            after_install_or_update();
            remember_dialogs_turned_off();
        })
        .on_before_uninstall_fast_callback(|_| before_uninstall())
        .run();
}

/// Registrations that are on follow this install: the default file manager, DirectLook's start
/// with Windows, and the Open/Save dialog DLL (a per-build copy).
fn after_install_or_update() {
    let Ok(me) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) else { return };
    if rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES) {
        let _ = rf_win::default_fm::enable(&me.display().to_string(), rf_win::default_fm::CLASSES);
    }
    // rustyfiles:// links (the add-ons on rustyfiles.com) open in this copy
    let _ = rf_win::link_scheme::register(&me.display().to_string(), rf_win::default_fm::CLASSES);
    // the start at sign-in written by an older version opened a window: it starts in the background now
    if rf_win::dialogs::starts_with_windows() {
        let _ = rf_win::dialogs::set_start_with_windows(&me, true);
    }
    if rf_win::dialogs::starts_with_windows_as("DirectLook") {
        let _ = rf_win::dialogs::set_start_with_windows_as("DirectLook", &me.with_file_name("directlook.exe"), &["--background"], true);
    }
    let _ = crate::dialog_registration(crate::DialogReg::Follow);
    // the icon the user chose for rustyfiles' shortcuts (the update wrote them with the default)
    if let Some(icon) = crate::settings::Settings::load().app_icon {
        rf_win::shell::ensure_com();
        rf_win::app_icon::apply(Some(&icon));
    }
}

/// Whether the first start's question has rustyfiles' Open/Save dialogs ticked: when they are off and it was not the user who
/// turned them off (the mark of `crate::set_file_dialogs`, issue 3007). Until 1.3.0 an install turned them on by itself in these
/// cases; see [`ask_first_start`] for why it asks now.
fn ticks_dialogs(already_on: bool, turned_off_by_hand: bool) -> bool {
    !already_on && !turned_off_by_hand
}

/// An update of an installed copy that finds the dialogs off: the user turned them off (or did not take them at the first start's
/// question), perhaps in a version that left no mark of that yet. The mark is written now (issue 3007).
fn remember_dialogs_turned_off() {
    if !rf_win::dialog_reg::is_enabled(rf_win::dialog_reg::CLASSES) {
        crate::mark_file_dialogs_off(true);
    }
}

/// Everything rustyfiles changed in Windows goes back (settings in %APPDATA% stay).
fn before_uninstall() {
    let classes = rf_win::default_fm::CLASSES;
    if rf_win::default_fm::is_enabled(classes) {
        let _ = rf_win::default_fm::disable(classes);
    }
    rf_win::default_fm::remove_menu_entry(classes);
    if let Ok(me) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) {
        rf_win::link_scheme::unregister(&me.display().to_string(), classes);
    }
    // (its DLL stays, outside the install folder: a packaged app can keep the registration in a hive of its own, and without the DLL
    // that app opens no file dialog any more; see `dialog_registration`)
    let _ = rf_win::dialog_reg::disable(rf_win::dialog_reg::CLASSES);
    // "rustyfiles as the Windows shell": the next sign-in starts Explorer again, and so does this session when we were its shell
    // (issue 1086: the value stayed and named a file the uninstall had deleted)
    if rf_win::shell_switch::undo_for_uninstall() {
        log::info!("uninstall: the Windows shell was given back to Explorer");
    }
    let none = Path::new("");
    let _ = rf_win::dialogs::set_start_with_windows_as("DirectLook", none, &[], false);
    let _ = rf_win::dialogs::set_start_with_windows(none, false);
    // Explorer's auto-hide, if the Dock turned it on, back to the user's own value
    if let Some(dir) = crate::settings::path().and_then(|p| p.parent().map(Path::to_path_buf)) {
        rf_win::taskbar_autohide::release(&dir);
    }
    // DirectLook holds its exe open
    rf_win::single_instance::send_to(&crate::look::ipc::app_name(), &crate::look::ipc::Msg::Quit.encode());
    std::thread::sleep(Duration::from_millis(500));
    // and so does a running dock (a process of its own that outlives rustyfiles' window)
    crate::dock::control::stop_for_update();
    // Pointer motion blur and the growing pointer hide Windows' own for moments. Ended right then by the uninstall, with rustyfiles
    // gone too, nobody put it back and the pointer stayed invisible until the next sign-in (issue 7085).
    rf_win::cursor_blur::restore_if_hidden();
    // The add-ons live beside rustyfiles' folder, so the uninstall would leave them (see `addons::root`): HyperDownload's browser
    // and "Open with" entries go first, while its program is there, then the folder (what a running add-on holds stays).
    crate::hyperdownload::unregister_host();
    if let Some(root) = crate::addons::root().filter(|r| !r.starts_with(crate::settings::local_data_dir().unwrap_or_default())) {
        rf_win::shell::ensure_com();
        crate::addons::remove_start_entries();
        let _ = std::fs::remove_dir_all(root);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Not installed by Velopack: no updates.
    NotInstalled,
    /// The Microsoft Store edition (an MSIX package): the Store updates it, Velopack never looks. Nothing waiting there, or the
    /// Store could not be asked.
    Store,
    /// The Store edition: the Store has a newer version; the About page and the Status Center lead to its page.
    StoreUpdate,
    Idle,
    Checking,
    UpToDate,
    /// Found by a check that was not to download it (auto-download is off): the About page offers to download it.
    Available(String),
    /// Version and percent downloaded.
    Downloading(String, u8),
    /// The delta packages have arrived and the full package is being built from them: no percent
    /// of its own, and it can take a minute (issue 3319: the card said "Downloading · 70%" for
    /// that whole time, so the update looked stuck).
    Preparing(String),
    /// Downloaded: applied on restart (or at the next start anyway).
    Ready(String),
    Failed(String),
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The downloaded version, when a release between this one and it is marked important (see [`IMPORTANT_MARK`]).
static IMPORTANT: Mutex<Option<String>> = Mutex::new(None);

/// The mark that makes a release an important one: a line in its release notes on GitHub, an HTML comment, so nobody reading the
/// notes sees it. WHY (0.8.6 left the dock empty): an update was always
/// announced the same quiet way, "ready, restart", which a fix for a broken dock should not be.
pub const IMPORTANT_MARK: &str = "<!-- rustyfiles: important -->";

/// Whether the downloaded `version` brings an important fix.
pub fn is_important(version: &str) -> bool {
    IMPORTANT.lock().unwrap_or_else(|p| p.into_inner()).as_deref() == Some(version)
}

/// "0.8.7", "v0.8.7", "0.8.7-beta.1" as numbers (a pre-release counts as its version).
fn version_parts(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|x| x.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// Whether one of `releases` (tag, notes) newer than `current` and not newer than `target` carries [`IMPORTANT_MARK`]: a copy that
/// skipped several releases is told when any of them was important.
fn any_important(releases: &[(String, String)], current: &str, target: &str) -> bool {
    let (Some(cur), Some(tgt)) = (version_parts(current), version_parts(target)) else { return false };
    releases.iter().any(|(tag, notes)| version_parts(tag).is_some_and(|v| v > cur && v <= tgt) && notes.contains(IMPORTANT_MARK))
}

/// The waiting version whose release notes were already read by [`learn_importance`].
static IMPORTANCE_LEARNED: Mutex<Option<String>> = Mutex::new(None);

/// The repository's newest releases as GitHub's API lists them. Without a token, also when the environment holds one: it is the
/// user's, and a check that is refused has the public feed ([`release_tags`]).
fn github_releases(repo: &str, count: usize, timeout: Duration) -> Result<Vec<serde_json::Value>, velopack::Error> {
    let api = repo.replace("https://github.com/", "https://api.github.com/repos/");
    let options = velopack::HttpOptions {
        Headers: vec![velopack::HttpHeader { Name: "Accept".into(), Value: "application/vnd.github+json".into() }],
        TimeoutMilliseconds: timeout.as_millis() as u64,
    };
    Ok(serde_json::from_str(&download_url_as_string(&format!("{api}/releases?per_page={count}"), Some(&options))?)?)
}

/// Reads the latest releases' notes from GitHub and remembers whether the update to `target` is an important one. One request, only
/// when an update was downloaded; on any failure the update is an ordinary one. Blocking. The same waiting version is asked about
/// once. Every check used to spend one more GitHub call on notes it had already read (issue 3701).
fn learn_importance(target: &str) {
    if IMPORTANCE_LEARNED.lock().unwrap_or_else(|p| p.into_inner()).as_deref() == Some(target) {
        return;
    }
    let answer = github_releases(REPO, 15, Duration::from_secs(8)).ok();
    let learned = answer.is_some();
    let releases: Vec<(String, String)> = answer
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter_map(|r| Some((r["tag_name"].as_str()?.to_string(), r["body"].as_str().unwrap_or("").to_string())))
        .collect();
    let important = any_important(&releases, &version(), target);
    if important {
        log::info!("update: {target} is an important update");
    }
    *IMPORTANT.lock().unwrap_or_else(|p| p.into_inner()) = important.then(|| target.to_string());
    if learned {
        *IMPORTANCE_LEARNED.lock().unwrap_or_else(|p| p.into_inner()) = Some(target.to_string());
    }
}
static PENDING: Mutex<Option<UpdateInfo>> = Mutex::new(None);
/// The update a check found and did not download (`State::Available`), for the About page's Download button.
static AVAILABLE: Mutex<Option<UpdateInfo>> = Mutex::new(None);

pub fn state() -> State {
    STATE.lock().unwrap().clone().unwrap_or(State::Idle)
}

fn set(s: State) {
    if matches!(s, State::Ready(_)) && !matches!(state(), State::Ready(_)) {
        *READY_SINCE.lock().unwrap() = Some(std::time::Instant::now());
    }
    *STATE.lock().unwrap() = Some(s);
}

static READY_SINCE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// When the downloaded update became ready (the Status Center button pulses for a few seconds).
pub fn ready_since() -> Option<std::time::Instant> {
    *READY_SINCE.lock().unwrap()
}

/// A check or download is running (the About page redraws while this is true).
pub fn busy() -> bool {
    matches!(state(), State::Checking | State::Downloading(..) | State::Preparing(_))
}

/// `RUSTYFILES_FAKE_UPDATE=1` (test copies): check, download 0→100 % and "ready" without a network,
/// to see the About page's states.
fn fake_check(download: bool) {
    use std::thread::sleep;
    set(State::Checking);
    sleep(Duration::from_millis(1500));
    if !download {
        set(State::Available("9.9.9".into()));
        return;
    }
    fake_download();
}

fn fake_download() {
    use std::thread::sleep;
    for pct in (0..=100).step_by(4) {
        set(State::Downloading("9.9.9".into(), pct));
        sleep(Duration::from_millis(120));
    }
    set(State::Preparing("9.9.9".into()));
    sleep(Duration::from_millis(1500));
    // (`RUSTYFILES_FAKE_UPDATE=important`: the look of an important one)
    if std::env::var("RUSTYFILES_FAKE_UPDATE").is_ok_and(|v| v.trim() == "important") {
        *IMPORTANT.lock().unwrap_or_else(|p| p.into_inner()) = Some("9.9.9".into());
    }
    set(State::Ready("9.9.9".into()));
}

/// The update channel of the settings (About page), as the update checks read it: they run off the UI thread and cannot ask
/// the settings themselves. Set at start and before every check. Stored as a number: 0 Stable, 1 Canary, 2 Nightly.
static CHANNEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_update_channel(channel: crate::settings::UpdateChannel) {
    use crate::settings::UpdateChannel;
    let n = match channel { UpdateChannel::Stable => 0, UpdateChannel::Canary => 1, UpdateChannel::Nightly => 2 };
    CHANNEL.store(n, std::sync::atomic::Ordering::Relaxed);
}

fn update_channel() -> crate::settings::UpdateChannel {
    use crate::settings::UpdateChannel;
    match CHANNEL.load(std::sync::atomic::Ordering::Relaxed) {
        1 => UpdateChannel::Canary,
        2 => UpdateChannel::Nightly,
        _ => UpdateChannel::Stable,
    }
}

/// The update channel chooses versions. Velopack's channel (win or win-arm64) chooses the package for this machine.
struct ChannelSource {
    channel: crate::settings::UpdateChannel,
}

fn is_nightly(version: &str) -> bool {
    version.split_once('-').is_some_and(|(_, pre)| pre.starts_with("nightly"))
}

/// Whether `offered` is a nightly build from before this copy was built (or of the same day, which cannot be told apart by the
/// version), for a copy that is not a nightly itself. Pure.
///
/// WHY (issue 6384): "1.3.5-nightly…" stands above "1.3.5-beta.2" in the order of versions whatever their dates are. A copy on the
/// Nightly channel that had taken beta.2 was given the nightly build of the day before, again after every start.
fn older_nightly(offered: &str, own: &str, built: i64) -> bool {
    if !is_nightly(offered) || is_nightly(own) {
        return false;
    }
    let Some(day) = offered.split_once("-nightly.").and_then(|(_, rest)| rest.split('.').next()?.parse::<u32>().ok()) else { return false };
    let Some(own_day) = chrono::DateTime::from_timestamp(built, 0).and_then(|t| t.format("%Y%m%d").to_string().parse::<u32>().ok()) else { return false };
    day <= own_day
}

/// [`older_nightly`] for this copy.
fn older_than_this(offered: &str) -> bool {
    env!("RUSTYFILES_BUILT").parse().is_ok_and(|built| older_nightly(offered, env!("CARGO_PKG_VERSION"), built))
}

/// Whether the channel of the settings takes `version` in a copy of version `own` built at `built`. Pure.
fn channel_takes(channel: crate::settings::UpdateChannel, version: &str, own: &str, built: i64) -> bool {
    channel.effective(own).accepts(version) && !older_nightly(version, own, built)
}

/// [`channel_takes`] for this copy and the channel as it is now. Asked for a downloaded update too, not only for what the feed offers:
/// one that was downloaded on Nightly still waited after the user went back to Stable, and the next restart installed it.
fn takes(version: &str) -> bool {
    channel_takes(update_channel(), version, env!("CARGO_PKG_VERSION"), env!("RUSTYFILES_BUILT").parse().unwrap_or(0))
}

/// Whether the folder of downloaded updates holds a test build, by its file names (a start waits for this: no package is opened).
fn test_build_waits() -> bool {
    let packages = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.join("packages")));
    packages.and_then(|dir| std::fs::read_dir(dir).ok()).is_some_and(|files| {
        files.flatten().any(|f| f.file_name().to_string_lossy().strip_suffix("-full.nupkg").is_some_and(|n| n.contains("-beta") || n.contains("-nightly")))
    })
}

/// The downloaded update that waits for the restart, unless this copy does not take it (any more, see [`takes`]).
fn waiting_update(um: &UpdateManager) -> Option<VelopackAsset> {
    um.get_update_pending_restart().filter(|a| takes(&a.Version))
}

/// The two feeds of the Nightly channel as one. One that cannot be read leaves the other's releases, and only both failing is a
/// failed check. The difference packages are left out: each is made from the release before it in its OWN repository, so a chain
/// across the two never fits, and Velopack would download it before it turned to the full package. Pure.
fn nightly_feed<E: std::fmt::Display>(releases: Result<VelopackAssetFeed, E>, nightlies: Result<VelopackAssetFeed, E>) -> Result<VelopackAssetFeed, E> {
    let mut feed = match (releases, nightlies) {
        (Ok(mut all), Ok(more)) => {
            all.Assets.extend(more.Assets);
            all
        }
        (Ok(one), Err(e)) | (Err(e), Ok(one)) => {
            log::warn!("update: one of the two feeds of the Nightly channel could not be read: {e}");
            one
        }
        (Err(e), Err(_)) => return Err(e),
    };
    feed.Assets.retain(|a| a.Type.eq_ignore_ascii_case("Full"));
    Ok(feed)
}

/// One public file of a release (the feed or a manifest). Velopack's default is no time limit, and a server that never
/// finishes its answer would keep the check's thread for good.
fn read_public(url: &str) -> Result<String, velopack::Error> {
    let options = velopack::HttpOptions { Headers: vec![], TimeoutMilliseconds: CHECK_TIMEOUT.as_millis() as u64 };
    download_url_as_string(url, Some(&options))
}

impl UpdateSource for ChannelSource {
    fn get_release_feed(&self, channel: &str, app: &velopack::bundle::Manifest, _staged_user_id: &str) -> Result<VelopackAssetFeed, velopack::Error> {
        let read = |repo| {
            let tags = release_tags(repo, self.channel, github_releases(repo, 10, CHECK_TIMEOUT), |url| read_public(url))?;
            release_feed(repo, channel, &app.version.to_string(), tags, |url| read_public(url))
        };
        let releases = read(REPO);
        if self.channel == crate::settings::UpdateChannel::Nightly {
            nightly_feed(releases, read(NIGHTLY_REPO))
        } else {
            releases
        }
    }

    fn download_release_entry(&self, asset: &VelopackAsset, local_file: &Path, progress_sender: Option<std::sync::mpsc::Sender<i16>>) -> Result<(), velopack::Error> {
        // Each manifest is matched to its v{version} tag below. Even a later click on Download needs no API call or URL cache.
        let repo = if is_nightly(&asset.Version) { NIGHTLY_REPO } else { REPO };
        let url = format!("{repo}/releases/download/v{}/{}", asset.Version, asset.FileName);
        download_url_to_file(&url, local_file, None, |pct| {
            if let Some(tx) = &progress_sender {
                let _ = tx.send(pct);
            }
        })
    }
}

/// The two repositories publish v{version} tags. Only take the entry's own release link, never a link in its notes.
fn atom_release_tags<'a>(repo: &str, atom: &'a str) -> Vec<&'a str> {
    let prefix = format!("{repo}/releases/tag/");
    let mut tags = Vec::new();
    for entry in atom.split("<entry>").skip(1) {
        let Some((entry, _)) = entry.split_once("</entry>") else { continue };
        let header = entry.split("<content").next().unwrap_or_default();
        for link in header.split("<link ").skip(1) {
            let Some((link, _)) = link.split_once('>') else { continue };
            let Some((_, href)) = link.split_once("href=") else { continue };
            let Some(quote @ ('"' | '\'')) = href.chars().next() else { continue };
            let Some((url, _)) = href[1..].split_once(quote) else { continue };
            if let Some(tag) = url.strip_prefix(&prefix).filter(|t| release_version(t).is_some()) {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
                break;
            }
        }
    }
    tags
}

fn release_version(tag: &str) -> Option<&str> {
    let v = tag.strip_prefix('v')?;
    let (major, minor, patch) = version_parts(v)?;
    let (version, build) = v.split_once('+').map_or((v, None), |(s, b)| (s, Some(b)));
    let (core, pre) = version.split_once('-').map_or((version, None), |(s, p)| (s, Some(p)));
    let valid = |part: &str, prerelease: bool| part.split('.').all(|id| {
        let leading_zero = id.len() > 1 && id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit());
        !id.is_empty() && !(prerelease && leading_zero) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    (core == format!("{major}.{minor}.{patch}") && pre.is_none_or(|p| valid(p, true)) && build.is_none_or(|b| valid(b, false))).then_some(v)
}

fn unreadable_feed() -> velopack::Error {
    velopack::Error::Other(crate::t!("GitHub'daki güncelleme listesi okunamadı. Lütfen daha sonra yeniden deneyin.").into())
}

/// A shared address can run out of API requests (discussion 4485). The public feed still lists the same tags.
fn release_tags(
    repo: &str,
    channel: crate::settings::UpdateChannel,
    releases: Result<Vec<serde_json::Value>, velopack::Error>,
    read: impl FnOnce(&str) -> Result<String, velopack::Error>,
) -> Result<Vec<String>, velopack::Error> {
    let tags = match releases {
        Ok(list) if !list.is_empty() => list.into_iter()
            .filter(|r| r["draft"] != true && (channel != crate::settings::UpdateChannel::Stable || r["prerelease"] != true))
            .map(|r| r["tag_name"].as_str().map(str::to_owned).ok_or_else(unreadable_feed))
            .collect::<Result<Vec<_>, _>>()?,
        Err(e) if !is_rate_limit(&e.to_string()) => return Err(e),
        result => {
            let limit = result.err();
            log::info!("update: GitHub API {}. Reading {repo}/releases.atom", if limit.is_some() { "rate limited" } else { "returned no releases" });
            let atom = match read(&format!("{repo}/releases.atom")) {
                Ok(atom) => atom,
                Err(e) => {
                    log::warn!("update: could not read {repo}/releases.atom: {e}");
                    return Err(limit.unwrap_or_else(unreadable_feed));
                }
            };
            let tags = atom_release_tags(repo, &atom);
            if tags.is_empty() {
                return Err(limit.unwrap_or_else(unreadable_feed));
            }
            tags.into_iter().map(str::to_owned).collect()
        }
    };
    let mut accepted = Vec::new();
    for tag in tags {
        // a release that is not a version of the program (a tag for something else) must not stop the updates
        let Some(version) = release_version(&tag) else { continue };
        if channel.accepts(version) && !older_than_this(version) {
            accepted.push(tag);
        }
    }
    Ok(accepted)
}

/// Velopack's GitHub source skips unreadable manifests, even the newest one. That made a failed check look up to date.
/// Read the newest one first. Missing an intermediate delta only means we need the full package (discussion 4485).
fn release_feed(
    repo: &str,
    channel: &str,
    current: &str,
    mut tags: Vec<String>,
    read: impl Fn(&str) -> Result<String, velopack::Error>,
) -> Result<VelopackAssetFeed, velopack::Error> {
    tags.retain(|t| newer_than_waiting(t, current));
    let Some(latest) = tags.iter().reduce(|a, b| if newer_than_waiting(b, a) { b } else { a }) else {
        return Ok(VelopackAssetFeed::default());
    };
    let manifest = |tag: &str| -> Result<VelopackAssetFeed, velopack::Error> {
        let url = format!("{repo}/releases/download/{tag}/releases.{channel}.json");
        let mut feed: VelopackAssetFeed = serde_json::from_str(&read(&url)?)?;
        feed.Assets.retain(|a| tag.strip_prefix('v') == Some(a.Version.as_str()) && a.PackageId == "rustyfiles"
            && a.FileName.ends_with(".nupkg") && !a.FileName.contains(['/', '\\', ':']));
        if !feed.Assets.iter().any(|a| a.Type.eq_ignore_ascii_case("Full")) {
            return Err(unreadable_feed());
        }
        Ok(feed)
    };
    let mut feed = manifest(latest).map_err(|e| {
        log::warn!("update: cannot read {repo} {latest} ({channel}): {e}");
        unreadable_feed()
    })?;
    if repo != NIGHTLY_REPO && feed.Assets.iter().any(|a| a.Type.eq_ignore_ascii_case("Delta")) {
        for tag in tags.iter().filter(|t| *t != latest) {
            match manifest(tag) {
                Ok(more) => feed.Assets.extend(more.Assets),
                Err(e) => {
                    log::info!("update: missing {tag} in the delta chain, using the full package: {e}");
                    feed.Assets.retain(|a| a.Type.eq_ignore_ascii_case("Full"));
                    break;
                }
            }
        }
    }
    Ok(feed)
}

/// Whether a version is a beta: it has a pre-release part ("0.7.0-beta.1"; build metadata after a plus does not count). Pure.
pub fn is_beta(version: &str) -> bool {
    version.split('+').next().unwrap_or("").contains('-')
}

fn manager() -> Option<UpdateManager> {
    if rf_win::portable::is_scoop() {
        return None;
    }
    let channel = update_channel().effective(env!("CARGO_PKG_VERSION"));
    UpdateManager::new(ChannelSource { channel }, None, None).ok()
}

/// This build's version (Velopack's when installed, else the crate's). Read once.
/// "0.1.0 · b241ace · 2026.11.08 02:40": the version, the commit and when it was built. The year stands first so the day and the
/// month cannot be swapped when the stamp is read (issue 1943).
pub fn version_full() -> String {
    let built = env!("RUSTYFILES_BUILT").parse::<i64>().ok().and_then(|s| chrono::DateTime::from_timestamp(s, 0));
    let when = built.map(|t| build_stamp(&t.with_timezone(&chrono::Local))).unwrap_or_default();
    format!("{} · {} · {when}", version(), env!("RUSTYFILES_COMMIT"))
}

fn build_stamp<Tz: chrono::TimeZone>(when: &chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    when.format("%Y.%m.%d %H:%M").to_string()
}

pub fn version() -> String {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| manager().map(|m| m.get_current_version_as_string()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())).clone()
}

/// Whether the difference packages between the installed version and the newest one are less to download than the full package.
/// Pure.
///
/// WHY WE DECIDE IT: Velopack does not (read in 1.2.161 and 1.3.39: `MaximumDeltasBeforeFallback` is set and never used). It chains
/// EVERY delta the feed lists between the two versions and turns to the full package only when patching fails. A copy updates
/// straight to the newest version, so one that is several releases behind got one delta per release it skipped. Measured on our
/// releases up to 0.8.0: a delta is about 10 MB whatever the release changed, the full package 39 MB, so three releases behind was
/// 31 MB of deltas, four 41 MB (more than the full package), seven 79 MB. And the feed lists only the ten newest releases: a copy
/// older than those would download the whole chain, fail to patch (the first delta is not made from its version) and then download
/// the full package as well. With this rule nobody downloads more than the full package, and nobody more than before.
pub fn deltas_are_the_smaller_download(deltas: &[u64], full: u64) -> bool {
    let sum = deltas.iter().fold(0u64, |all, one| all.saturating_add(*one));
    !deltas.is_empty() && sum < full
}

/// How long a check may wait on GitHub before it is called a failure. The update source has no timeout of its own: a connection that
/// is made and then stalls (a proxy holding the socket, a half-open link) left the card saying "Checking…" until the app was closed
/// (a user in China, 2026-12-04: `api.github.com` answered its headers and then took over 20 s for the body, and the check never
/// came back).
const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Runs `f` on a thread of its own and gives up after `timeout`: `None` means it did not return in time, and its result is dropped.
fn within<T: Send + 'static>(timeout: std::time::Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(timeout).ok()
}

/// Looks for an update and, with `download`, downloads it; without, an update found is only told (`State::Available`) and waits
/// for the About page's Download button ([`download_available`]).
///
/// WHY `download` (a user on Discord, 2026-11-28, on 1.0.2: "I set to NOT download updates automatically, but it did download an
/// update. I don't want to update anything, until I do it myself."): the About page's "Check for updates" button downloaded what it
/// found whatever "Download updates automatically" said. With that switch off a check now only looks. Blocking: call off the UI
/// thread.
pub fn check(download: bool) {
    check_with(download, false)
}

/// [`check`] from the background checks: an update that waits for the restart stays shown as ready while the feed is asked (the
/// status bar's restart button does not blink away every two hours).
pub fn check_quietly(download: bool) {
    check_with(download, true)
}

/// Whether the feed's newest version `target` is newer than the update `waiting` for the restart, using SemVer precedence.
pub fn newer_than_waiting(target: &str, waiting: &str) -> bool {
    use std::cmp::Ordering;

    fn split(v: &str) -> Option<([&str; 3], Option<&str>)> {
        let v = v.trim().trim_start_matches('v');
        let v = v.split_once('+').map_or(v, |(version, _)| version);
        let (core, prerelease) = v
            .split_once('-')
            .map_or((v, None), |(core, prerelease)| (core, Some(prerelease)));
        if prerelease.is_some_and(|p| p.is_empty() || p.split('.').any(str::is_empty)) {
            return None;
        }
        let mut parts = core.split('.');
        let mut core = ["0"; 3];
        for part in &mut core {
            let Some(value) = parts.next() else { break };
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *part = value;
        }
        if parts.next().is_some() {
            return None;
        }
        Some((core, prerelease))
    }

    fn number_cmp(a: &str, b: &str) -> Ordering {
        let a = a.trim_start_matches('0');
        let b = b.trim_start_matches('0');
        let a = if a.is_empty() { "0" } else { a };
        let b = if b.is_empty() { "0" } else { b };
        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
    }

    fn prerelease_cmp(a: &str, b: &str) -> Ordering {
        let a: Vec<_> = a.split('.').collect();
        let b: Vec<_> = b.split('.').collect();
        for (a, b) in a.iter().zip(&b) {
            let a_num = a.bytes().all(|c| c.is_ascii_digit());
            let b_num = b.bytes().all(|c| c.is_ascii_digit());
            let order = match (a_num, b_num) {
                (true, true) => number_cmp(a, b),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.cmp(b),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
        a.len().cmp(&b.len())
    }

    let Some((target_core, target_pre)) = split(target) else {
        return false;
    };
    let Some((waiting_core, waiting_pre)) = split(waiting) else {
        return false;
    };
    for (target, waiting) in target_core.iter().zip(waiting_core) {
        let order = number_cmp(target, waiting);
        if order != Ordering::Equal {
            return order == Ordering::Greater;
        }
    }
    match (target_pre, waiting_pre) {
        (None, Some(_)) => true,
        (Some(target), Some(waiting)) => prerelease_cmp(target, waiting) == Ordering::Greater,
        _ => false,
    }
}

/// How long a check waits before it asks GitHub again after GitHub said the rate limit is reached (issue 3701). GitHub counts
/// the calls of one address together and the allowance comes back over an hour. Asking again at once only spends the next
/// answer on the same refusal. A plain network failure sets no wait. That one may pass in a moment and the button should
/// work again at once.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(15 * 60);
static RATE_LIMITED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Whether a failed check was refused for the rate limit and not for the network or anything else. Pure.
fn is_rate_limit(error: &str) -> bool {
    error.starts_with("http status: 429") || error.to_ascii_lowercase().contains("rate limit")
}

fn rate_limit_message(left: Duration) -> String {
    crate::t!("GitHub istek sınırına ulaşıldı. Yaklaşık {n} dakika sonra yeniden deneyin.")
        .replace("{n}", &left.as_secs().div_ceil(60).max(1).to_string())
}

/// The wait still left after a rate limit answer at `limited_at`. Pure.
fn rate_limit_left(limited_at: Option<std::time::Instant>, now: std::time::Instant) -> Option<Duration> {
    let left = RATE_LIMIT_WAIT.checked_sub(now.duration_since(limited_at?))?;
    (!left.is_zero()).then_some(left)
}

fn check_with(download: bool, quiet: bool) {
    if std::env::var_os("RUSTYFILES_FAKE_UPDATE").is_some() {
        return fake_check(download);
    }
    // the Store edition is the Store's to update (its policy: no updates of its own): asked whether the Store has one
    if rf_win::package::is_packaged() {
        if !quiet {
            set(State::Checking);
        }
        match rf_win::package::store_update_available() {
            Ok(true) => set(State::StoreUpdate),
            Ok(false) => set(State::Store),
            Err(e) => {
                log::info!("store edition: the Store could not be asked for an update: {e}");
                set(State::Store);
            }
        }
        return;
    }
    let Some(um) = manager() else {
        set(State::NotInstalled);
        return;
    };
    // An update downloaded earlier waits for the restart. The feed is asked anyway: a newer release may have come out since, and
    // taking it now makes the one restart land on the newest version (the user, 2026-12-08: a copy found an update and could not look
    // again, and one several releases behind should come up to the newest in one update). Without anything newer, or when the feed
    // cannot be reached, the waiting update stays as it was.
    let waiting = waiting_update(&um);
    let keep_waiting = |why: &str| match &waiting {
        Some(ready) => {
            log::info!("update: {why}; {} still waits for the restart", ready.Version);
            set(State::Ready(ready.Version.clone()));
            true
        }
        None => false,
    };
    if let Some(left) = rate_limit_left(*RATE_LIMITED_AT.lock().unwrap_or_else(|p| p.into_inner()), std::time::Instant::now()) {
        if !keep_waiting("the GitHub rate limit wait is still running") {
            set(State::Failed(rate_limit_message(left)));
        }
        return;
    }
    if let Some(ready) = &waiting {
        learn_importance(&ready.Version);
    }
    if !(quiet && waiting.is_some()) {
        set(State::Checking);
    }
    let asking = um.clone();
    match within(CHECK_TIMEOUT, move || asking.check_for_updates()) {
        Some(Ok(UpdateCheck::UpdateAvailable(info)))
            if waiting.as_ref().is_some_and(|ready| !newer_than_waiting(&info.TargetFullRelease.Version, &ready.Version)) =>
        {
            keep_waiting("nothing newer in the feed");
        }
        Some(Ok(UpdateCheck::UpdateAvailable(mut info))) => {
            *RATE_LIMITED_AT.lock().unwrap_or_else(|p| p.into_inner()) = None;
            let deltas: Vec<u64> = info.DeltasToTarget.iter().map(|a| a.Size).collect();
            if !deltas.is_empty() && !deltas_are_the_smaller_download(&deltas, info.TargetFullRelease.Size) {
                log::info!("update: {} deltas ({:?} bytes) against a full package of {} bytes: taking the full one", deltas.len(), deltas, info.TargetFullRelease.Size);
                info.DeltasToTarget.clear();
                info.BaseRelease = None;
            }
            if !download {
                let v = info.TargetFullRelease.Version.clone();
                *AVAILABLE.lock().unwrap_or_else(|p| p.into_inner()) = Some(*info);
                set(State::Available(v));
                return;
            }
            fetch(&um, *info);
        }
        Some(Ok(_)) => {
            *RATE_LIMITED_AT.lock().unwrap_or_else(|p| p.into_inner()) = None;
            if !keep_waiting("up to date") {
                set(State::UpToDate)
            }
        }
        Some(Err(e)) => {
            let message = if is_rate_limit(&e.to_string()) {
                *RATE_LIMITED_AT.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
                rate_limit_message(RATE_LIMIT_WAIT)
            } else {
                e.to_string()
            };
            if !keep_waiting(&format!("the check failed ({e})")) {
                set(State::Failed(message))
            }
        }
        None => {
            if !keep_waiting("GitHub did not answer") {
                set(State::Failed("GitHub did not answer within 20 seconds; check the connection".into()))
            }
        }
    }
}

/// Downloads the update a check found and left (`State::Available`), or looks again and downloads when there is none kept.
/// Blocking: call off the UI thread.
pub fn download_available() {
    if std::env::var_os("RUSTYFILES_FAKE_UPDATE").is_some() {
        return fake_download();
    }
    let kept = AVAILABLE.lock().unwrap_or_else(|p| p.into_inner()).take();
    match (kept, manager()) {
        (Some(info), Some(um)) => fetch(&um, info),
        _ => check(true),
    }
}

/// What one progress value from Velopack means for the card: a percent while bytes arrive, and
/// the preparing state while the delta packages are patched into the full one (issue 3319). Pure.
fn progress_state(version: &str, pct: i16) -> State {
    if pct == velopack::PROGRESS_PREPARING {
        State::Preparing(version.to_string())
    } else {
        State::Downloading(version.to_string(), pct.clamp(0, 100) as u8)
    }
}

/// Downloads `info` and makes it the update applied at the next start.
fn fetch(um: &UpdateManager, info: UpdateInfo) {
    let v = info.TargetFullRelease.Version.clone();
    set(State::Downloading(v.clone(), 0));
    // Velopack reports 0–100 on a channel; mirror it into the state while it downloads
    let (tx, rx) = std::sync::mpsc::channel::<i16>();
    let pv = v.clone();
    let progress = std::thread::spawn(move || {
        for pct in rx {
            set(progress_state(&pv, pct));
        }
    });
    let result = um.download_updates(&info, Some(tx));
    let _ = progress.join();
    match result {
        Ok(()) => {
            *PENDING.lock().unwrap() = Some(info);
            // Ready first: the importance lookup is a network call of its own, and while it ran
            // the card still said the update was downloading (issue 3319). The callers redraw
            // once more when this returns, so an important update still gets its louder card.
            set(State::Ready(v.clone()));
            learn_importance(&v);
        }
        Err(e) => set(State::Failed(e.to_string())),
    }
}

/// Starts the background checks: soon after start, then every 2 hours (when auto-download is
/// on; the Check button works either way). Calls `changed` on the UI thread after each.
pub fn spawn_checks(cx: &mut gpui::App, changed: impl Fn(&mut gpui::App) + 'static) {
    if rf_win::portable::is_scoop() {
        return;
    }
    // test copies don't look for updates, unless they fake one (RUSTYFILES_FAKE_UPDATE)
    let fake = std::env::var_os("RUSTYFILES_FAKE_UPDATE").is_some();
    // the Store edition: the Store updates it, the checks below ask the Store (asked first, so that a test copy of the package says
    // so too)
    if rf_win::package::is_packaged() && !fake {
        log::info!("store edition: package {}", rf_win::package::full_name().unwrap_or_default());
        set(State::Store);
    }
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some() && !fake {
        return;
    }
    cx.spawn(async move |cx| {
        let mut wait = Duration::from_secs(if fake { 2 } else { 30 });
        loop {
            cx.background_executor().timer(wait).await;
            // a file manager stays open for days: a long gap meant releases waited a day to arrive
            // (GitHub allows 60 unauthenticated calls an hour; this is one call every two hours)
            wait = Duration::from_secs(2 * 3600);
            let (auto, channel) = cx.update(|cx| {
                let s = cx.global::<crate::settings::Settings>();
                (s.auto_update, s.beta_updates)
            });
            set_update_channel(channel);
            if !auto {
                continue;
            }
            let run = cx.background_executor().spawn(async { check_quietly(true) });
            redraw_while_busy(cx).await;
            run.await;
            cx.update(|cx| changed(cx));
        }
    })
    .detach();
}

/// Redraws the windows a few times a second while a check or download runs (progress on About).
pub async fn redraw_while_busy(cx: &mut gpui::AsyncApp) {
    cx.background_executor().timer(Duration::from_millis(50)).await;
    while busy() {
        cx.update(|cx| cx.refresh_windows());
        cx.background_executor().timer(Duration::from_millis(150)).await;
    }
    cx.update(|cx| cx.refresh_windows());
}

/// [`restart_to_update`] as the interface asks for it: every window's open tabs are written first. The restart ends this process
/// with `exit`, which closes no window, and a session is otherwise saved only when its window closes: after "Restart and update"
/// the window came back without the folders that were open (issue 3684). Deferred, so that the window whose button was pressed is
/// not asked for its session while it handles the click.
pub fn restart_to_update_saving(cx: &mut gpui::App) {
    set_update_channel(cx.global::<crate::settings::Settings>().beta_updates);
    cx.defer(|cx| {
        crate::workspace::save_all_sessions(cx);
        // (the session is one window's tabs; this is all of them, issue 5132)
        crate::restart_windows::remember(cx);
        std::thread::spawn(|| {
            restart_to_update();
            // (it only comes back here when there was no restart)
            crate::restart_windows::forget();
        });
    });
}

/// Restarts into the downloaded update. DirectLook is asked to quit first (its exe is replaced). From the interface, call
/// [`restart_to_update_saving`].
pub fn restart_to_update() {
    // (inside a package the new version would land in the package's private folder: see `applies_update_at_start`)
    if let Some(package) = rf_win::package::full_name() {
        log::warn!("update: not applied, this process runs inside the package {package}");
        return;
    }
    let Some(um) = manager() else { return };
    // (the channel may have been changed since the download)
    let pending = PENDING.lock().unwrap().clone().filter(|info| takes(&info.TargetFullRelease.Version));
    let Some(asset) = pending.map(|info| info.TargetFullRelease).or_else(|| waiting_update(&um)) else {
        log::info!("update: nothing that waits is for this channel");
        set(State::Idle);
        return;
    };
    rf_win::single_instance::send_to(&crate::look::ipc::app_name(), &crate::look::ipc::Msg::Quit.encode());
    std::thread::sleep(Duration::from_millis(300));
    // the dock is its own process and holds the exe open too; the new version's start brings it back
    crate::dock::control::stop_for_update();
    // our window with the installer's logo while Velopack applies the update silently (its own
    // box is a plain progress dialog); Velopack's box when that window couldn't start
    let splash = crate::update_splash::launch();
    match um.wait_exit_then_apply_updates(&asset, splash.is_some(), true, Vec::<String>::new()) {
        Ok(()) => {
            // a launch in the next moments must not be forwarded to a process that ends now (see rf_win::handover)
            rf_win::handover::GATE.leave_now();
            // (Velopack waits for this process: one that hangs while it ends would hold the update back)
            crate::end_after_pdf(0);
            std::process::exit(0)
        }
        Err(e) => {
            if let Some(mut s) = splash {
                let _ = s.kill();
            }
            set(State::Failed(e.to_string()));
        }
    }
}

/// The one-time "star it on GitHub" strip: after a week and 30 starts, until answered.
pub fn star_due(s: &crate::settings::Settings) -> bool {
    let now = chrono::Utc::now().timestamp_millis();
    !s.star_asked && s.first_start_ms > 0 && s.starts >= 30 && now - s.first_start_ms >= 7 * 24 * 3600 * 1000
}

/// Where a coffee is bought (the README's button).
pub const DONATE: &str = "https://www.buymeacoffee.com/ozerguzel";

const DAY_MS: i64 = 24 * 3600 * 1000;

/// The "buy me a coffee" strip: after two weeks and 40 starts, then again some weeks after each
/// answer, until turned off. Never on the same day as the star strip.
pub fn donate_due(s: &crate::settings::Settings) -> bool {
    donate_due_at(s, chrono::Utc::now().timestamp_millis())
}

fn donate_due_at(s: &crate::settings::Settings, now: i64) -> bool {
    if s.donate_never || star_due(s) || s.first_start_ms == 0 {
        return false;
    }
    if s.starts < 40 {
        return stuck_count_due(s, now);
    }
    let first = s.first_start_ms + 14 * DAY_MS;
    now >= first.max(s.donate_next_ms)
}

/// An install from before this had a count of starts that stood still while it ran in the background (`count_window_from_none`
/// has the reason): 2026-12-20, about when that was fixed.
const COUNT_FIXED_MS: i64 = 1_797_724_800_000;

/// The coffee strip for an install whose count stood still: it runs in the background, is two weeks old, was never shown the strip
/// and could not reach the 40 starts. It gets the strip once without them (the user, 2026-12-19); after its answer the usual rule
/// holds, with a count that moves again. An install made after the fix is not one of these.
fn stuck_count_due(s: &crate::settings::Settings, now: i64) -> bool {
    s.donate_seen == 0 && s.run_in_background && s.first_start_ms < COUNT_FIXED_MS && now >= s.first_start_ms + 14 * DAY_MS
}

/// How long the strip stays away after an answer: longer after a coffee than after "later".
pub fn donate_answered(s: &mut crate::settings::Settings, donated: bool) {
    let now = chrono::Utc::now().timestamp_millis();
    s.donate_next_ms = now + if donated { 120 } else { 30 } * DAY_MS;
    s.donate_seen = s.donate_seen.saturating_add(1);
}

/// The first window is about to open and this start will be counted once it is up ([`count_start`], after it): until then this
/// keeps the window's own opening from counting the same start a second time (`count_window_from_none`).
pub fn start_will_be_counted() {
    START_COUNTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Counted at each start of the app that opens a window (not for test copies or a dialog-only start), once that window is open, so
/// nothing of it stands before the window; the first start's question still comes after it (`ask_first_start`). The very first start
/// of a new install also asks whether folders open in rustyfiles. Bookkeeping only: nothing drawn reads it but the strips, and no
/// side effect does.
pub fn count_start(cx: &mut gpui::App) {
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some() {
        return;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let first = cx.global::<crate::settings::Settings>().first_start_ms == 0;
    crate::settings::update_bookkeeping(cx, |s| {
        if s.first_start_ms == 0 {
            s.first_start_ms = now;
        }
        s.starts = s.starts.saturating_add(1);
    });
    if first {
        FIRST_START_ASK.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The window of a start that [`count_start`] counts once it is open: its opening is not counted a second time.
static START_COUNTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a main window that opens while none is open is one more start. Pure.
fn window_counts_as_a_start(test_copy: bool, start_just_counted: bool) -> bool {
    !test_copy && !start_just_counted
}

/// A main window opens while none was open: one more start, for a copy that waits in the notification area or started at sign-in
/// with no window. There a window opens with no new process, so `starts` stood still, and the star and coffee strips, which wait
/// for 30 and 40 starts ([`star_due`], [`donate_due`]), never came. That is nearly everyone since running in the background became
/// the default (1.2.2): the strips were seen by far fewer people from then on. A window opening beside an open one is not a start,
/// as a second tab never was.
pub fn count_window_from_none(cx: &mut gpui::App) {
    let test_copy = std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some();
    if !window_counts_as_a_start(test_copy, START_COUNTED.swap(false, std::sync::atomic::Ordering::Relaxed)) {
        return;
    }
    crate::settings::update_bookkeeping(cx, |s| s.starts = s.starts.saturating_add(1));
}

/// Whether the first start asks to take over folders: not for a portable copy (it leaves the registry alone), not when another
/// file manager already opens folders for this user (taking that over would be a surprise; Quick setup offers it instead), and not
/// for the Microsoft Store edition (there the user turns it on in Settings or Quick setup).
fn asks_at_first_start(portable: bool, other_handler: bool, packaged: bool) -> bool {
    !portable && !other_handler && !packaged
}

/// Set by the first start of a new install ([`count_start`]) and taken when its first window is up ([`ask_first_start`]).
static FIRST_START_ASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A new install asks once, in its first window, whether folders open in rustyfiles: the default file manager (Win+E, folders on
/// the desktop, the Recycle Bin, other programs' "Show in folder"), the catch of the Explorer windows other programs open, and, as
/// a tick in the question, rustyfiles in other programs' Open / Save dialogs. "Not now" leaves all of it to Quick setup on Home
/// and to Settings. Existing installs are not asked and keep what they have.
///
/// Up to 1.3.0 both were done with no question: the default file manager at the first start (the user, 2026-12-07: "otherwise why
/// would they download it") and the dialogs in the install hook (0.3.2). They are writes to the shell's and COM's classes in the
/// user's registry, and an unsigned installer making them with nobody clicking anything is what a trojan does: the sandboxes on
/// VirusTotal matched the 1.3.0 Setup with "Registry Persistence Mechanisms in Recycle Bin" and "Bypass UAC Using DelegateExecute",
/// and Microsoft Defender's cloud named it Trojan:Win32/Malgent and removed it from people's downloads (issues 3698, 3746, 2422).
/// The same registrations after a Yes in a window are the user's choice, and an automated run never gets there.
pub fn ask_first_start(cx: &mut gpui::App) {
    if !FIRST_START_ASK.swap(false, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let portable = rf_win::portable::data_dir().is_some();
    let asks = cx.background_executor().spawn(async move {
        // let the window settle first, as the question about an interrupted copy does
        std::thread::sleep(Duration::from_millis(700));
        let classes = rf_win::default_fm::CLASSES;
        let other = rf_win::default_fm::other_folder_handler(classes).is_some_and(|o| o.program_exists);
        if !asks_at_first_start(portable, other, rf_win::package::is_packaged()) || rf_win::default_fm::is_enabled(classes) {
            return None;
        }
        Some(ticks_dialogs(rf_win::dialog_reg::is_enabled(rf_win::dialog_reg::CLASSES), crate::file_dialogs_turned_off_by_hand()))
    });
    cx.spawn(async move |cx| {
        let Some(dialogs) = asks.await else { return };
        let _ = cx.update(|cx| {
            let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
            let _ = w.update(cx, |_, window, cx| first_start_question(dialogs, window, cx));
        });
    })
    .detach();
}


/// The first question's text. While Smart App Control is on it ends with a line about the Open / Save dialogs: it blocks their
/// unsigned DLL inside browsers (issue 4165). The tick is left as it is; the user decides.
fn first_start_message() -> String {
    let base = crate::t!("Evet derseniz rustyfiles varsayılan dosya yöneticiniz olur: masaüstündeki klasörler, Win+E, Geri Dönüşüm Kutusu ve başka programların \"Klasörde göster\" komutu rustyfiles'ta açılır. İstediğiniz zaman Ayarlar'dan ya da Ana Sayfa'daki Hızlı kurulum'dan değiştirebilirsiniz.").to_string();
    if rf_win::smart_app_control::is_on() {
        format!("{base}\n\n{}", crate::t!("Akıllı Uygulama Denetimi açık: \"Aç / Kaydet pencerelerinde rustyfiles\" işaretliyken tarayıcılarda indirmeler engellenebilir (rustyfiles imzalanana kadar)."))
    } else {
        base
    }
}
fn first_start_question(dialogs: bool, window: &mut gpui::Window, cx: &mut gpui::App) {
    use crate::prompt::{Button, Check, Kind};
    let tick = std::rc::Rc::new(std::cell::Cell::new(dialogs));
    let picked = tick.clone();
    let yes = Button::new(crate::t!("Evet"), Kind::Primary, move |_, window, cx| {
        log::warn!("first start: the user chose rustyfiles as the file manager (Open / Save dialogs: {})", picked.get());
        crate::suggest::open_folders_in_rustyfiles(picked.get(), window, cx);
        Ok(())
    });
    let later = Button::new(crate::t!("Şimdi değil"), Kind::Normal, |_, _, _| Ok(()));
    let check = Check { label: crate::t!("Aç / Kaydet pencerelerinde rustyfiles").into(), note: "".into(), on: tick };
    crate::prompt::show_with_checks(
        crate::t!("Klasörler rustyfiles'ta açılsın mı?"),
        Some(first_start_message()),
        Vec::new(),
        vec![check],
        vec![yes, later],
        None,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    /// The restart into an update ends the process without closing a window, so the open tabs are saved by the one way in the
    /// interface has (issue 3684). No button may start the restart by itself again.
    #[test]
    fn every_restart_button_saves_the_open_tabs_first() {
        for (name, src) in [
            ("settings_view.rs", include_str!("settings_view.rs")),
            ("status_center.rs", include_str!("status_center.rs")),
            ("workspace.rs", include_str!("workspace.rs")),
        ] {
            assert!(!src.contains("spawn(crate::installer::restart_to_update)"), "{name} restarts without saving the session");
            assert!(src.contains("restart_to_update_saving(cx)"), "{name}");
        }
    }

    use super::{DAY_MS, RATE_LIMIT_WAIT, State, progress_state, build_stamp, donate_answered, donate_due, is_beta, is_rate_limit, rate_limit_left, star_due, newer_than_waiting, asks_at_first_start, ticks_dialogs, window_counts_as_a_start, within};

    #[test]
    fn the_first_question_ticks_the_open_save_dialogs_unless_the_user_turned_them_off() {
        assert!(ticks_dialogs(false, false), "a first install");
        assert!(!ticks_dialogs(false, true), "someone who turned them off (issue 3007)");
        assert!(!ticks_dialogs(true, false));
        assert!(!ticks_dialogs(true, true));
    }

    /// Nothing registers rustyfiles in the shell's or COM's classes without a click: not the install hook and not the first start
    /// (issue 3698: done silently by an unsigned installer, that is what antivirus programs call a trojan).
    #[test]
    fn an_install_and_a_first_start_register_nothing_by_themselves() {
        let src = include_str!("installer.rs");
        let part = |from: &str, to: &str| {
            let a = src.find(from).unwrap_or_else(|| panic!("{from}"));
            &src[a..a + src[a..].find(to).unwrap_or_else(|| panic!("{to}"))]
        };
        let hooks = part("pub fn startup()", "fn after_install_or_update()");
        assert!(!hooks.contains("DialogReg::Enable") && !hooks.contains("default_fm::enable"), "the install hook");
        let first = part("pub fn count_start(", "fn first_start_question(");
        assert!(!first.contains("default_fm::enable") && !first.contains("set_file_dialogs") && !first.contains("DialogReg::Enable"), "the first start");
    }

    #[test]
    fn the_build_stamp_reads_year_first() {
        let when = chrono::DateTime::from_timestamp(1_793_000_000, 0).unwrap();
        assert_eq!(build_stamp(&when), "2026.10.26 07:33");
    }

    /// An install whose count of starts stood still in the background gets the coffee strip once without the 40 starts.
    #[test]
    fn an_install_with_a_stuck_count_gets_the_coffee_strip_once() {
        let fixed = super::COUNT_FIXED_MS;
        let mut s = crate::settings::Settings::default();
        s.star_asked = true;
        s.run_in_background = true;
        s.starts = 3;
        s.first_start_ms = fixed - 20 * DAY_MS;
        assert!(super::donate_due_at(&s, fixed), "two weeks old, in the background, never shown");
        assert!(!super::donate_due_at(&s, s.first_start_ms + 13 * DAY_MS), "not two weeks yet");
        // answered: the usual rule from here (40 starts, and the wait after the answer)
        s.donate_seen = 1;
        assert!(!super::donate_due_at(&s, fixed));
        s.donate_seen = 0;
        s.run_in_background = false;
        assert!(!super::donate_due_at(&s, fixed), "its count always moved");
        s.run_in_background = true;
        s.first_start_ms = fixed + DAY_MS;
        assert!(!super::donate_due_at(&s, fixed + 30 * DAY_MS), "installed after the fix: counts as everyone");
        s.first_start_ms = fixed - 20 * DAY_MS;
        s.donate_never = true;
        assert!(!super::donate_due_at(&s, fixed));
    }

    /// A window that comes up from nothing is a start for the strips' count, except the window of a start already counted and
    /// anything in a test copy.
    #[test]
    fn a_window_from_nothing_is_one_more_start() {
        assert!(window_counts_as_a_start(false, false), "the tray copy shows its window again");
        assert!(!window_counts_as_a_start(false, true), "the window of the start count_start counted");
        assert!(!window_counts_as_a_start(true, false), "a test copy counts nothing");
    }

    /// A new install asks to take over folders, unless it is a portable copy or another file manager opens them already.
    #[test]
    fn the_first_start_asks_about_folders_only_when_nothing_else_opens_them() {
        assert!(asks_at_first_start(false, false, false));
        assert!(!asks_at_first_start(true, false, false), "a portable copy leaves the registry alone");
        assert!(!asks_at_first_start(false, true, false), "another file manager is kept");
        assert!(!asks_at_first_start(false, false, true), "the Store edition: Settings or Quick setup");
    }
    use std::time::Duration;

    /// Manual, needs the network: the update source's TLS setup (vendor/velopack: Windows' certificate store, issue 121) reaches
    /// GitHub. `cargo test -p rf-app --lib installer::tests::github_answers_through_the_windows_store -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn github_answers_through_the_windows_store() {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
            .build()
            .into();
        let body = agent.get("https://api.github.com/repos/gelenmedya/rustyfiles/releases?per_page=1").call().unwrap().body_mut().read_to_string().unwrap();
        println!("{} bytes", body.len());
        assert!(body.contains("releases.win.json"));
    }

    #[test]
    fn atom_reads_only_release_links_from_complete_entries_in_this_repository() {
        use super::{REPO, atom_release_tags};
        let link = |v: &str| format!(r#"<link rel="alternate" type="text/html" href="{REPO}/releases/tag/{v}"/>"#);
        let stable = link("v1.3.5");
        let beta = link("v1.3.6-beta.2");
        let nightly = link("v1.3.6-nightly.20261228.g1234567").replace('"', "'");
        let atom = format!("<feed><entry>{stable}<content>{beta}</content></entry><entry>{stable}</entry>
            <entry>{beta}</entry><entry>{nightly}</entry><entry><content>{}</content></entry>
            <entry>{}</entry><entry>{}</entry><entry>{}</entry><entry>{}", link("v9.0.0"), link(""),
            link("../bad"), link("v1.2.0").replace(REPO, super::NIGHTLY_REPO), link("v9.0.1"));
        assert_eq!(atom_release_tags(REPO, &atom), ["v1.3.5", "v1.3.6-beta.2", "v1.3.6-nightly.20261228.g1234567"]);
        assert!(atom_release_tags(REPO, "<entry><link href='broken></entry>").is_empty());
        assert!(atom_release_tags(REPO, "").is_empty());
        for invalid in ["v1.2.3.extra", "v1.2.3-", "v1.2.3-beta.02", "v1.2.3+", "v1.2.3/../other"] {
            assert!(atom_release_tags(REPO, &format!("<entry>{}</entry>", link(invalid))).is_empty());
        }
    }

    #[test]
    fn a_refused_or_empty_release_list_can_use_atom_but_network_failures_do_not() {
        use super::{REPO, release_tags};
        use crate::settings::UpdateChannel::{Canary, Stable};
        let atom = |url: &str| {
            assert_eq!(url, format!("{REPO}/releases.atom"));
            Ok(format!("<entry><link href='{REPO}/releases/tag/v1.3.5'/></entry>
                <entry><link href='{REPO}/releases/tag/v1.3.6-beta.1'/></entry>"))
        };
        let refused = || Err(velopack::Error::Other("http status: 403: API rate limit exceeded".into()));
        assert_eq!(release_tags(REPO, Stable, refused(), atom).unwrap(), ["v1.3.5"]);
        assert_eq!(release_tags(REPO, Canary, Ok(vec![]), atom).unwrap(), ["v1.3.5", "v1.3.6-beta.1"]);
        let error = release_tags(REPO, Stable, refused(), |_| Ok("broken".into())).unwrap_err();
        assert!(is_rate_limit(&error.to_string()));
        let offline = Err(velopack::Error::Other("connection reset by peer".into()));
        assert!(release_tags(REPO, Stable, offline, |_| panic!("not a rate limit")).is_err());
        let releases = vec![serde_json::json!({"tag_name":"v1.3.5","draft":true}),
            serde_json::json!({"tag_name":"v1.3.6-beta.1","prerelease":true})];
        assert!(release_tags(REPO, Stable, Ok(releases), |_| panic!("no stable release")).unwrap().is_empty());
        assert!(is_rate_limit("http status: 429"));
    }

    #[test]
    fn a_readable_api_list_uses_the_selected_channel_without_asking_atom() {
        use super::{REPO, release_tags};
        use crate::settings::UpdateChannel::{Canary, Stable};
        let releases = vec![serde_json::json!({"tag_name":"v1.3.5"}), serde_json::json!({"tag_name":"v1.3.6-beta.1","prerelease":true}),
            serde_json::json!({"tag_name":"v1.3.7","draft":true})];
        let no_atom = |_: &str| panic!("unexpected Atom request");
        assert_eq!(release_tags(REPO, Stable, Ok(releases.clone()), no_atom).unwrap(), ["v1.3.5"]);
        assert_eq!(release_tags(REPO, Canary, Ok(releases), no_atom).unwrap(), ["v1.3.5", "v1.3.6-beta.1"]);
        let invalid = vec![serde_json::json!({"tag_name":"v1.3.5.extra"})];
        assert!(release_tags(REPO, Stable, Ok(invalid), no_atom).unwrap().is_empty());
    }

    #[test]
    fn a_missing_latest_manifest_is_an_error_but_an_incomplete_delta_chain_uses_the_full_package() {
        use super::{REPO, release_feed};
        let tags = || vec!["v1.3.4".to_string(), "v1.3.5".to_string()];
        for body in ["broken", r#"{"Assets":[]}"#, r#"{"Assets":[{"PackageId":"rustyfiles","Version":"1.3.4","FileName":"other.nupkg","Type":"Full"}]}"#] {
            assert!(release_feed(REPO, "win", "1.3.3", tags(), |_| Ok(body.into())).is_err());
        }
        let feed = release_feed(REPO, "win-arm64", "1.3.3", tags(), |url| {
            assert!(url.ends_with("/releases.win-arm64.json"));
            if url.contains("/v1.3.4/") {
                return Err(super::unreadable_feed());
            }
            Ok(r#"{"Assets":[{"PackageId":"rustyfiles","Version":"1.3.5","Type":"Full","FileName":"full.nupkg"},
                {"PackageId":"rustyfiles","Version":"1.3.5","Type":"Delta","FileName":"delta.nupkg"}]}"#.into())
        }).unwrap();
        assert_eq!(feed.Assets.len(), 1);
        assert_eq!(feed.Assets[0].Type, "Full");
        assert!(release_feed(REPO, "win", "1.3.5", tags(), |_| panic!("already current")).unwrap().Assets.is_empty());
    }

    /// The patch step after a delta download has no percent: the card says the update is being
    /// prepared instead of standing at the last download percent (issue 3319).
    #[test]
    fn the_patch_step_is_preparing_and_not_a_stuck_percent() {
        assert_eq!(progress_state("1.3.0", velopack::PROGRESS_PREPARING), State::Preparing("1.3.0".into()));
        assert_eq!(progress_state("1.3.0", 70), State::Downloading("1.3.0".into(), 70));
        assert_eq!(progress_state("1.3.0", 100), State::Downloading("1.3.0".into(), 100));
        assert_eq!(progress_state("1.3.0", 140), State::Downloading("1.3.0".into(), 100));
    }

    #[test]
    fn a_beta_is_a_version_with_a_pre_release_part() {
        assert!(is_beta("0.7.0-beta.1"));
        assert!(is_beta("1.0.0-rc.2+build.5"));
        assert!(!is_beta("0.6.5"));
        assert!(!is_beta("0.7.0"));
        assert!(!is_beta("0.7.0+with-a-hyphen-in-the-build-part"));
        assert!(!is_beta(""));
    }

    #[test]
    fn a_rate_limit_answer_starts_a_wait_and_a_network_failure_does_not() {
        assert!(is_rate_limit("http status: 403: API rate limit exceeded"));
        assert!(is_rate_limit("Rate Limit reached"));
        assert!(!is_rate_limit("connection reset by peer"));
        let at = std::time::Instant::now();
        assert_eq!(rate_limit_left(None, at), None);
        assert_eq!(rate_limit_left(Some(at), at), Some(RATE_LIMIT_WAIT));
        assert_eq!(rate_limit_left(Some(at), at + Duration::from_secs(60)), Some(RATE_LIMIT_WAIT - Duration::from_secs(60)));
        assert_eq!(rate_limit_left(Some(at), at + RATE_LIMIT_WAIT), None);
        assert_eq!(rate_limit_left(Some(at), at + RATE_LIMIT_WAIT + Duration::from_secs(60)), None);
    }

    #[test]
    fn a_check_that_does_not_come_back_is_given_up_on() {
        assert_eq!(
            within(Duration::from_millis(30), || {
                std::thread::sleep(Duration::from_millis(400));
                7
            }),
            None
        );
        assert_eq!(within(Duration::from_secs(5), || 7), Some(7));
    }

    #[test]
    fn channels_take_only_their_own_releases_and_a_test_build_keeps_its_channel() {
        use crate::settings::UpdateChannel::{Canary, Nightly, Stable};
        // Stable: full releases only, the installed copies of today never download a test build by themselves
        assert!(Stable.accepts("1.3.0") && !Stable.accepts("1.3.0-beta.2") && !Stable.accepts("1.4.0-nightly.20261218.abc1234"));
        // Canary: the betas and the release after them, never a nightly build
        assert!(Canary.accepts("1.3.0") && Canary.accepts("1.3.0-beta.2") && !Canary.accepts("1.4.0-nightly.20261218.abc1234"));
        // Nightly: everything, and until nightly builds exist it simply finds the canary and stable ones
        assert!(Nightly.accepts("1.3.0") && Nightly.accepts("1.3.0-beta.2") && Nightly.accepts("1.4.0-nightly.20261218.abc1234"));
        // a copy that is a test build follows at least its own channel, whatever the setting says
        assert_eq!(Stable.effective("1.3.0"), Stable);
        assert_eq!(Stable.effective("1.3.0-beta.2"), Canary, "installed by hand: the next betas and then the release");
        assert_eq!(Stable.effective("1.4.0-nightly.20261218.abc1234"), Nightly);
        assert_eq!(Canary.effective("1.3.0"), Canary);
        assert_eq!(Nightly.effective("1.3.0"), Nightly);
        // the old switch migrates: false is Stable, true is Canary, and both save back as the same boolean
        let old: crate::settings::UpdateChannel = toml::Value::Boolean(true).try_into().unwrap();
        assert_eq!(old, Canary);
        let old: crate::settings::UpdateChannel = toml::Value::Boolean(false).try_into().unwrap();
        assert_eq!(old, Stable);
        assert_eq!(toml::Value::try_from(Canary).unwrap(), toml::Value::Boolean(true));
        assert_eq!(toml::Value::try_from(Stable).unwrap(), toml::Value::Boolean(false));
        assert_eq!(toml::Value::try_from(Nightly).unwrap().as_str(), Some("nightly"));
        // the default of the setting is Stable
        assert_eq!(crate::settings::Settings::default().beta_updates, Stable);
        // version order across channels: a nightly of the next version beats this version's beta and release, and a
        // channel switch never offers a downgrade because only a strictly newer version is an update
        assert!(newer_than_waiting("1.4.0-nightly.20261218.abc1234", "1.3.0"));
        assert!(newer_than_waiting("1.3.0", "1.3.0-beta.2"));
        assert!(!newer_than_waiting("1.3.0", "1.4.0-nightly.20261218.abc1234"));
    }

    #[test]
    fn coffee_strip_now_and_then() {
        let now = chrono::Utc::now().timestamp_millis();
        let mut s = crate::settings::Settings::default();
        // (a copy that does not run in the background: its count of starts always moved)
        s.run_in_background = false;
        s.star_asked = true;
        s.first_start_ms = now - 15 * DAY_MS;
        s.starts = 39;
        assert!(!donate_due(&s)); // too few starts
        s.starts = 40;
        assert!(donate_due(&s));
        s.first_start_ms = now - 13 * DAY_MS;
        assert!(!donate_due(&s)); // not two weeks yet
        s.first_start_ms = now - 15 * DAY_MS;
        donate_answered(&mut s, false);
        assert!(!donate_due(&s) && s.donate_seen == 1); // "later": a month away
        s.donate_next_ms = now - 1;
        assert!(donate_due(&s));
        donate_answered(&mut s, true);
        assert!(s.donate_next_ms - now >= 119 * DAY_MS); // after a coffee: four months
        s.donate_next_ms = 0;
        s.donate_never = true;
        assert!(!donate_due(&s));
        // never together with the star strip
        let mut t = crate::settings::Settings::default();
        t.first_start_ms = now - 15 * DAY_MS;
        t.starts = 50;
        assert!(star_due(&t) && !donate_due(&t));
    }

    #[test]
    fn star_strip_waits_a_week_and_30_starts() {
        let now = chrono::Utc::now().timestamp_millis();
        let week = 7 * 24 * 3600 * 1000;
        let mut s = crate::settings::Settings::default();
        assert!(!star_due(&s)); // never started
        s.first_start_ms = now - week - 1;
        s.starts = 29;
        assert!(!star_due(&s));
        s.starts = 30;
        assert!(star_due(&s));
        s.first_start_ms = now - week + 60_000;
        assert!(!star_due(&s)); // not a week yet
        s.first_start_ms = now - week - 1;
        s.star_asked = true;
        assert!(!star_due(&s));
    }
}

#[cfg(test)]
mod delta_tests {
    use super::deltas_are_the_smaller_download;

    const MB: u64 = 1024 * 1024;

    /// With the sizes of our own releases (0.7.2 to 0.8.0: deltas of 10.0, 9.6, 9.7, 10.0 and 11.5 MB, a full package of 38.8 MB).
    #[test]
    fn deltas_are_taken_only_while_they_are_less_to_download() {
        let full = 388 * MB / 10;
        let chain = [115 * MB / 10, 100 * MB / 10, 97 * MB / 10, 96 * MB / 10, 100 * MB / 10];
        assert!(deltas_are_the_smaller_download(&chain[..1], full), "one release behind: 11.5 MB");
        assert!(deltas_are_the_smaller_download(&chain[..2], full), "two behind: 21.5 MB");
        assert!(deltas_are_the_smaller_download(&chain[..3], full), "three behind: 31.2 MB");
        assert!(!deltas_are_the_smaller_download(&chain[..4], full), "four behind: 40.8 MB is more than the full package");
        assert!(!deltas_are_the_smaller_download(&chain, full));
    }

    #[test]
    fn nothing_to_chain_or_an_unknown_size_means_the_full_package() {
        assert!(!deltas_are_the_smaller_download(&[], 40 * MB));
        assert!(!deltas_are_the_smaller_download(&[5 * MB], 0), "a feed that does not tell the full package's size");
        assert!(deltas_are_the_smaller_download(&[0], 40 * MB), "a delta of unknown size is still tried: Velopack falls back by itself");
        assert!(!deltas_are_the_smaller_download(&[u64::MAX, 1], u64::MAX), "no overflow");
        assert!(!deltas_are_the_smaller_download(&[40 * MB], 40 * MB), "the same size: the full package, which needs no patching");
    }
}

#[cfg(test)]
mod start_apply_tests {
    use super::applies_update_at_start;

    /// A waiting update is applied when the user opens rustyfiles, and never by a process started behind the user's back.
    #[test]
    fn only_a_start_the_user_means_applies_a_waiting_update() {
        for open in [None, Some(r"C:\Users\x\Documents"), Some("D:\\"), Some("report.pdf"), Some("--settings=dock/dock"), Some("--settings=system/diagnostics#action:speed_test")] {
            assert!(applies_update_at_start(open, false, Some("1.2.2"), None), "{open:?}");
            assert!(!applies_update_at_start(open, true, Some("1.2.2"), None), "{open:?} inside a package: the new version would land in its private folder");
            // Later on the card put this version off (issue 2076): it waits for the Restart button
            assert!(!applies_update_at_start(open, false, Some("1.2.2"), Some("1.2.2")), "{open:?} put off with Later");
            // a newer version than the one put off was never dismissed
            assert!(applies_update_at_start(open, false, Some("1.2.3"), Some("1.2.2")), "{open:?} newer than the dismissed one");
        }
        for side in ["--pick", "--dock", "--shell", "--quick-search", "--no-window", "--update-splash", "--bar-preview", "--shell-probe", "--veloapp-updated", "--veloapp-obsolete", "--open-with-folder"] {
            assert!(!applies_update_at_start(Some(side), false, Some("1.2.2"), None), "{side}");
        }
        // a Fonts / Control Panel start is handed to Explorer and this process ends: applying there killed the dock and
        // Velopack restarted with the same argument (issue 6154)
        for place in [
            r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\1\Fonts",
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}",
            "shell:Fonts",
            "Shell:ControlPanelFolder",
        ] {
            assert!(!applies_update_at_start(Some(place), false, Some("1.2.2"), None), "{place}");
        }
    }
}

#[cfg(test)]
mod important_tests {
    use super::{IMPORTANT_MARK, any_important, version_parts};

    #[test]
    fn versions_are_read_as_numbers() {
        assert_eq!(version_parts("v0.8.7"), Some((0, 8, 7)));
        assert_eq!(version_parts("0.10.0-beta.2"), Some((0, 10, 0)));
        assert_eq!(version_parts("0.8"), None);
        assert!(version_parts("0.10.0") > version_parts("0.9.12"), "numbers, not text");
    }

    #[test]
    fn an_update_is_important_when_a_release_on_the_way_is_marked() {
        let notes = |important: bool| if important { format!("## Fixed\n{IMPORTANT_MARK}\n- the dock") } else { "## Fixed\n- a typo".to_string() };
        let rel = |tag: &str, imp: bool| (tag.to_string(), notes(imp));
        let list = vec![rel("v0.8.9", false), rel("v0.8.8", false), rel("v0.8.7", true), rel("v0.8.6", false)];
        assert!(any_important(&list, "0.8.6", "0.8.9"), "0.8.7 is on the way from 0.8.6 to 0.8.9");
        assert!(any_important(&list, "0.8.6", "0.8.7"));
        assert!(!any_important(&list, "0.8.7", "0.8.9"), "already past the important one");
        assert!(!any_important(&list, "0.8.5", "0.8.6"), "the important one is after the target");
        assert!(!any_important(&[rel("v0.8.7", false)], "0.8.6", "0.8.7"));
        assert!(!any_important(&list, "x", "0.8.9"), "an unreadable version: ordinary");
    }
}

#[cfg(test)]
mod waiting_tests {
    use super::{channel_takes, newer_than_waiting};

    /// A release that came out after an update was downloaded replaces it; the same or an older one does not (the user, 2026-12-08).
    #[test]
    fn a_newer_release_replaces_the_update_that_waits_for_the_restart() {
        assert!(newer_than_waiting("1.1.6", "1.1.5"));
        assert!(newer_than_waiting("1.2.0", "1.1.9"));
        assert!(newer_than_waiting("2.0.0", "1.10.3"));
        assert!(!newer_than_waiting("1.1.5", "1.1.5"));
        assert!(!newer_than_waiting("1.1.4", "1.1.5"));
        // a release beats its own pre-release, and pre-releases go by their numbers
        assert!(newer_than_waiting("1.1.5", "1.1.5-beta.1"));
        assert!(!newer_than_waiting("1.1.5-beta.1", "1.1.5"));
        assert!(newer_than_waiting("1.1.5-beta.2", "1.1.5-beta.1"));
        assert!(newer_than_waiting("1.1.6-beta.1", "1.1.5"));
        // the local packages' names ("-local.N") and a leading v
        assert!(newer_than_waiting("v1.1.6", "1.1.5-local.4"));
        assert!(!newer_than_waiting("1.1.5-local.3", "1.1.5-local.4"));
    }

    #[test]
    fn prerelease_identifiers_follow_semver_order() {
        assert!(newer_than_waiting("1.4.0-rc.1", "1.4.0-beta.10"));
        assert!(newer_than_waiting("1.4.0-beta.1", "1.4.0-alpha.1"));
        assert!(newer_than_waiting("1.4.0-beta.alpha", "1.4.0-beta.2"));
        assert!(newer_than_waiting("1.4.0-beta.10", "1.4.0-beta.2"));
        assert!(!newer_than_waiting("1.4.0-beta.2", "1.4.0-beta.10"));
        assert!(newer_than_waiting("1.4.0-alpha.1", "1.4.0-alpha"));
    }

    #[test]
    fn build_metadata_does_not_change_precedence() {
        assert!(!newer_than_waiting("1.4.0+newer", "1.4.0+older"));
        assert!(!newer_than_waiting(
            "1.4.0-beta.2+newer",
            "1.4.0-beta.2+older"
        ));
    }

    #[test]
    fn invalid_version_strings_are_not_considered_newer() {
        assert!(!newer_than_waiting("garbage", "1.4.0"));
        assert!(!newer_than_waiting("1.4.0", "garbage"));
        assert!(!newer_than_waiting("1.4.0-", "1.4.0-beta.1"));
    }

    #[test]
    fn the_nightly_channel_reads_both_feeds_and_takes_full_packages_only() {
        use super::{VelopackAsset, VelopackAssetFeed, is_nightly, nightly_feed, older_nightly};
        let feed = |v: &[(&str, &str)]| {
            let assets = v.iter().map(|(version, kind)| VelopackAsset { Version: version.to_string(), Type: kind.to_string(), ..Default::default() }).collect();
            Ok::<_, String>(VelopackAssetFeed { Assets: assets })
        };
        let versions = |f: Result<VelopackAssetFeed, String>| f.unwrap().Assets.into_iter().map(|a| a.Version).collect::<Vec<_>>();
        let releases = || feed(&[("1.3.5-beta.1", "Full"), ("1.3.5-beta.1", "Delta"), ("1.3.4", "Full")]);
        let nightlies = || feed(&[("1.3.5-nightly.20261227.gabc1234", "Full")]);
        assert_eq!(versions(nightly_feed(releases(), nightlies())), ["1.3.5-beta.1", "1.3.4", "1.3.5-nightly.20261227.gabc1234"]);
        assert_eq!(versions(nightly_feed(releases(), Err("offline".into()))), ["1.3.5-beta.1", "1.3.4"]);
        assert_eq!(versions(nightly_feed(Err("offline".into()), nightlies())), ["1.3.5-nightly.20261227.gabc1234"]);
        assert!(nightly_feed(Err("a".to_string()), Err("b".to_string())).is_err());
        // a nightly is newer than the betas of its version and older than the version itself
        assert!(newer_than_waiting("1.3.5-nightly.20261227.gabc1234", "1.3.5-beta.2"));
        assert!(newer_than_waiting("1.3.5", "1.3.5-nightly.20261227.gabc1234"));
        // issue 6384: a nightly from before a beta was built is not an update of it, although its version stands higher
        let built = 1_798_292_700; // 2026-12-26 13:45 UTC
        assert!(older_nightly("1.3.5-nightly.20261225.g71619f2", "1.3.5-beta.2", built));
        assert!(older_nightly("1.3.5-nightly.20261226.gabc1234", "1.3.5-beta.2", built), "the same day: the next one is surely newer");
        assert!(!older_nightly("1.3.5-nightly.20261227.gabc1234", "1.3.5-beta.2", built));
        assert!(!older_nightly("1.3.5-nightly.20261225.g71619f2", "1.3.5-nightly.20261224.gabc1234", built), "among nightlies the version's own day counts");
        // a downloaded build waits for its own channel only
        use crate::settings::UpdateChannel::{Canary, Nightly, Stable};
        let later = "1.3.5-nightly.20261227.gabc1234";
        assert!(channel_takes(Nightly, later, "1.3.4", built) && !channel_takes(Stable, later, "1.3.4", built) && !channel_takes(Canary, later, "1.3.4", built));
        assert!(channel_takes(Canary, "1.3.5-beta.3", "1.3.4", built) && !channel_takes(Stable, "1.3.5-beta.3", "1.3.4", built));
        assert!(channel_takes(Stable, "1.3.5", "1.3.4", built));
        assert!(!older_nightly("1.3.5-beta.3", "1.3.5-beta.2", built) && !older_nightly("1.3.5", "1.3.5-beta.2", built));
        assert!(is_nightly("1.3.5-nightly.20261227.gabc1234") && !is_nightly("1.3.5-beta.2") && !is_nightly("1.3.5"));
    }

    #[test]
    fn nightly_labels_keep_date_and_hash_ordering() {
        assert!(newer_than_waiting(
            "1.4.0-nightly.20261219.abc1234",
            "1.4.0-nightly.20261218.def5678"
        ));
        assert!(newer_than_waiting(
            "1.4.0-nightly.20261218.def5678",
            "1.4.0-nightly.20261218.abc1234"
        ));
        assert!(newer_than_waiting(
            "1.4.0-nightly.20261218.f123",
            "1.4.0-nightly.20261218.e999"
        ));
    }
}
