//! hyperdrive runs its own rclone. Only the switch and cached state belong on
//! the interface thread. Connect and all remote control calls are blocking.

use gpui::AppContext;
use parking_lot::Mutex;
use rf_core::{Entry, EntryKind, attrs, hyperdrive::CloudPath};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

pub(crate) mod account;
pub(crate) mod mount;
pub(crate) mod transfer;

pub const ID: &str = "hyperdrive";
const STARTUP: Duration = Duration::from_secs(15);
const REQUEST: Duration = Duration::from_secs(20);
const MAX_REPLY: u64 = 4 * 1024 * 1024;
const MAX_LIST: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudError {
    Disabled,
    NotInstalled,
    Startup,
    Timeout,
    Denied,
    Missing,
    Unsupported,
    InvalidReply,
    Disconnected,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Setting,
    Addons,
    Retry,
}

impl CloudError {
    pub fn recovery(self) -> Recovery {
        match self {
            Self::Disabled => Recovery::Setting,
            Self::NotInstalled => Recovery::Addons,
            _ => Recovery::Retry,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Disabled => crate::t!("hyperdrive hesapları kapalı"),
            Self::NotInstalled => crate::t!("hyperdrive eklentisi kurulu değil"),
            Self::Timeout => crate::t!("hyperdrive klasörü okunurken zaman aşımına uğrandı"),
            Self::Denied => crate::t!("hyperdrive klasörüne erişim reddedildi"),
            Self::Missing => crate::t!("hyperdrive hesabı veya klasörü bulunamadı"),
            Self::Busy => crate::t!("Diğer hyperdrive klasörleri yükleniyor"),
            Self::Startup | Self::Disconnected => crate::t!("hyperdrive yanıt vermedi"),
            Self::Unsupported | Self::InvalidReply => crate::t!("hyperdrive klasörü okunamadı"),
        }
    }
}

// Only the launch is shared. A caller never keeps the child alive by keeping
// its client, and a later launch cannot answer for an earlier one's jobs.
#[derive(Default)]
struct Attempt {
    ready: OnceLock<Result<RcClient, CloudError>>,
    cache_lock: OnceLock<std::fs::File>,
    jobs: Mutex<std::collections::HashSet<u64>>,
    // Disable and removal can stop the child even while the probe is waiting on HTTP.
    child: Mutex<Option<OwnedChild>>,
}

impl Attempt {
    fn stop(&self) {
        if let Some(Ok(client)) = self.ready.get() {
            let jobs = std::mem::take(&mut *self.jobs.lock());
            let until = Instant::now() + Duration::from_secs(5);
            for id in jobs {
                let Ok(left) = remaining(until) else { break };
                let _ = client.post(Request::Stop(id), left);
            }
        }
        let child = self.child.lock().take();
        drop(child);
    }

    fn alive(&self) -> bool {
        self.child.lock().as_mut().is_some_and(OwnedChild::alive)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Accounts {
    #[default]
    Hidden,
    Loading,
    Ready(Arc<[String]>),
    Failed,
}

fn changes() -> u64 {
    crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Default)]
struct Manager {
    enabled: bool,
    transfers: usize,
    configuring: bool,
    changing: bool,
    generation: u64,
    attempt: Option<Arc<Attempt>>,
    seen: Option<u64>,
    accounts: Accounts,
    drives: mount::Drives,
}

static MANAGER: Mutex<Manager> = Mutex::new(Manager {
    enabled: false, transfers: 0, configuring: false, changing: false, generation: 0, attempt: None, seen: None, accounts: Accounts::Hidden,
    drives: mount::Drives::new(),
});

impl Manager {
    fn begin(&mut self) -> Result<(u64, Arc<Attempt>), CloudError> {
        if !self.enabled || self.changing {
            return Err(CloudError::Disabled);
        }
        if self.attempt.as_ref().and_then(|a| a.ready.get()).is_some_and(Result::is_err) {
            self.invalidate();
        }
        self.seen.get_or_insert_with(changes);
        let slot = self.attempt.get_or_insert_with(Default::default);
        Ok((self.generation, slot.clone()))
    }

    fn invalidate(&mut self) -> Option<Arc<Attempt>> {
        self.generation = self.generation.wrapping_add(1);
        self.seen = None;
        self.accounts = Accounts::Hidden;
        self.drives = mount::Drives::new();
        self.attempt.take()
    }

    fn publish(&mut self, generation: u64, result: Result<Arc<[String]>, CloudError>) {
        if generation == self.generation && self.enabled && !self.changing {
            self.accounts = match result {
                Ok(names) => Accounts::Ready(names),
                Err(CloudError::NotInstalled | CloudError::Disabled) => Accounts::Hidden,
                Err(_) => Accounts::Failed,
            };
        }
    }

    // The initial read belongs to launch. Only one window claims a subsequent
    // change, even when all the sidebars repaint together.
    fn request(&mut self, changes: u64, force: bool) -> Option<(u64, bool)> {
        if !self.enabled || self.changing || self.configuring || self.accounts == Accounts::Loading || force && self.accounts == Accounts::Hidden {
            return None;
        }
        if self.seen? == changes && !force {
            return None;
        }
        let connected = match &self.attempt {
            Some(a) => a.ready.get()?.is_ok(),
            None => false,
        };
        self.seen = Some(changes);
        self.drives.probed = false;
        self.drives.available = false;
        if self.accounts != Accounts::Hidden {
            self.accounts = Accounts::Loading;
        }
        Some((self.generation, connected))
    }
}

pub fn accounts(cx: &mut gpui::App) -> Accounts {
    refresh(false, cx);
    mount::probe(cx);
    MANAGER.lock().accounts.clone()
}

pub fn refresh(force: bool, cx: &mut gpui::App) {
    let version = changes();
    let Some((generation, connected)) = MANAGER.lock().request(version, force) else { return };
    if force {
        cx.refresh_windows();
    }
    let task = cx.background_spawn(async move {
        // Launch checks the executable itself. An already running child could
        // otherwise keep a removed add-on visible.
        if connected && program().is_none() {
            let old = {
                let mut state = MANAGER.lock();
                if state.generation != generation {
                    return;
                }
                if state.drives.active() {
                    state.accounts = Accounts::Failed;
                    return;
                }
                let old = state.invalidate();
                state.seen = Some(version);
                old
            };
            if let Some(old) = old {
                old.stop();
            }
            return;
        }
        if current(generation).is_err() {
            return;
        }
        // A new child already supplied its names in the signed startup probe.
        if let Ok(client) = connect() && connected && client.generation == generation {
            let result = client.list_remotes(None).map(Arc::from);
            MANAGER.lock().publish(generation, result);
        }
    });
    cx.spawn(async move |cx| {
        task.await;
        cx.update(|cx| {
            mount::reconcile(generation, cx);
            cx.refresh_windows();
        });
    }).detach();
}

/// A main window needs the account list. A second window shares the first one's probe.
pub fn apply(enabled: bool, cx: &mut gpui::App) {
    let old = {
        let mut state = MANAGER.lock();
        if state.enabled == enabled {
            return;
        }
        state.enabled = enabled;
        state.invalidate()
    };
    let task = cx.background_spawn(async move {
        if let Some(old) = old {
            old.stop();
        }
        if enabled {
            let _ = connect();
        }
    });
    cx.spawn(async move |cx| {
        task.await;
        cx.update(|cx| cx.refresh_windows());
    }).detach();
}

/// The card can show a failed start without probing a socket during paint.
pub fn failed() -> bool {
    MANAGER.lock().attempt.as_ref().and_then(|a| a.ready.get()).is_some_and(Result::is_err)
}

/// Called by the install and removal workers. Never end other copies running
/// from the same folder. A failed update still leaves the old version usable.
pub fn change_files(f: impl FnOnce() -> Result<(), String>, removing: bool) -> Result<(), String> {
    static FILES: Mutex<()> = Mutex::new(());
    let _files = FILES.lock();
    let old = {
        let mut state = MANAGER.lock();
        if state.configuring {
            return Err(account::busy().into());
        }
        if state.drives.active() {
            return Err(crate::t!("Önce hyperdrive sürücülerini ayırın.").into());
        }
        if state.transfers != 0 {
            return Err(crate::t!("hyperdrive aktarımı sürüyor. Bittiğinde yeniden deneyin.").into());
        }
        state.changing = true;
        state.invalidate()
    };
    if let Some(old) = old {
        old.stop();
    }
    let result = f();
    let restart = {
        let mut state = MANAGER.lock();
        state.changing = false;
        if removing && result.is_ok() {
            state.enabled = false;
        }
        state.enabled
    };
    if restart {
        let _ = connect();
    }
    result
}

pub fn shutdown() {
    let old = {
        let mut state = MANAGER.lock();
        state.enabled = false;
        state.invalidate()
    };
    if let Some(old) = old {
        old.stop();
    }
}

struct OwnedChild {
    process: Child,
    _job: Option<std::os::windows::io::OwnedHandle>,
}

impl OwnedChild {
    fn alive(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let until = Instant::now() + Duration::from_secs(2);
        while self.alive() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[derive(Clone)]
pub struct RcClient {
    generation: u64,
    port: u16,
    authorization: Arc<str>,
}

fn current(generation: u64) -> Result<(), CloudError> {
    if MANAGER.lock().generation == generation { Ok(()) } else { Err(CloudError::Disconnected) }
}

/// Concurrent callers wait on the same result outside the manager lock.
/// A later read can start over after a failed launch or an exited child.
pub fn connect() -> Result<RcClient, CloudError> {
    for retry in 0..2 {
        let (generation, attempt) = MANAGER.lock().begin()?;
        let result = attempt.ready.get_or_init(|| {
            match launch(generation, &attempt) {
                Ok((client, names)) => {
                    MANAGER.lock().publish(generation, Ok(names));
                    Ok(client)
                }
                Err(error) => {
                    attempt.stop();
                    MANAGER.lock().publish(generation, Err(error));
                    Err(error)
                }
            }
        });
        current(generation)?;
        let client = result.as_ref().map_err(|e| *e)?;
        if attempt.alive() {
            return Ok(client.clone());
        }
        let mut state = MANAGER.lock();
        if state.generation != generation {
            return Err(CloudError::Disconnected);
        }
        state.invalidate();
        if retry == 1 {
            // Both launches exited just after the probe. Leave a retry action.
            state.seen = Some(changes());
            state.accounts = Accounts::Failed;
        }
    }
    Err(CloudError::Disconnected)
}

fn command(exe: &Path, dir: &Path, user: &str, pass: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(exe);
    // An inherited RCLONE_CONFIG_* would add accounts from outside our config.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().get(..7).is_some_and(|s| s.eq_ignore_ascii_case("RCLONE_")) {
            cmd.env_remove(name);
        }
    }
    cmd.env("RCLONE_RC_USER", user).env("RCLONE_RC_PASS", pass)
        .args(["rcd", "--rc-addr", "127.0.0.1:0", "--rc-no-auth=false", "--log-level", "NOTICE", "--ask-password=false"])
        .arg("--config").arg(dir.join("rclone.conf"))
        .arg("--cache-dir").arg(dir.join("cache"))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

fn notice_port(line: &str) -> Option<u16> {
    let (_, notice) = line.trim_end().split_once("NOTICE")?;
    let address = notice.trim_start().strip_prefix(':')?.trim_start().strip_prefix("Serving remote control on ")?;
    let address = address.strip_prefix('[').and_then(|a| a.strip_suffix(']')).unwrap_or(address);
    let digits = address.strip_suffix('/').unwrap_or(address).strip_prefix("http://127.0.0.1:")?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u16>().ok().filter(|p| *p != 0)
}

/// A full stderr pipe would eventually stop rclone. Keep draining after the
/// notice, without retaining paths, accounts or provider diagnostics.
fn read_notice(stderr: impl Read, tx: mpsc::Sender<u16>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.by_ref().take(8192).read_until(b'\n', &mut line), Ok(1..)) {
            return;
        }
        if !line.ends_with(b"\n") {
            if reader.skip_until(b'\n').unwrap_or(0) == 0 {
                return;
            }
            continue;
        }
        if let Some(port) = std::str::from_utf8(&line).ok().and_then(notice_port) {
            let _ = tx.send(port);
            break;
        }
    }
    drop(tx);
    let _ = std::io::copy(&mut reader, &mut std::io::sink());
}

fn remaining(deadline: Instant) -> Result<Duration, CloudError> {
    deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or(CloudError::Timeout)
}

fn program() -> Option<std::path::PathBuf> {
    crate::addons::program(ID)
}

// Keep the existing config, lock and staging files together even when the
// add-on's catalogue name changes.
fn data_dir() -> Option<std::path::PathBuf> {
    Some(crate::settings::local_data_dir()?.join("rclone"))
}

fn launch(generation: u64, attempt: &Attempt) -> Result<(RcClient, Arc<[String]>), CloudError> {
    let deadline = Instant::now() + STARTUP;
    let exe = program().ok_or(CloudError::NotInstalled)?;
    {
        let mut state = MANAGER.lock();
        if state.generation != generation {
            return Err(CloudError::Disconnected);
        }
        state.accounts = Accounts::Loading;
    }
    let dir = data_dir().ok_or(CloudError::Startup)?;
    let exe = std::path::absolute(exe).map_err(|_| CloudError::Startup)?;
    let dir = std::path::absolute(dir).map_err(|_| CloudError::Startup)?;
    std::fs::create_dir_all(dir.join("cache")).map_err(|_| CloudError::Startup)?;
    let secret = || rf_win::helper::secret().map(|bytes| crate::hyperdownload::base64(&bytes)).ok_or(CloudError::Startup);
    let (user, pass) = (secret()?, secret()?);
    let stderr = {
        let mut slot = attempt.child.lock();
        current(generation)?;
        remaining(deadline)?;
        let process = command(&exe, &dir, &user, &pass).spawn().map_err(|_| CloudError::Startup)?;
        let mut child = OwnedChild { process, _job: None };
        child._job = Some(rf_win::helper::private_job(&child.process).map_err(|_| CloudError::Startup)?);
        let stderr = child.process.stderr.take().ok_or(CloudError::Startup)?;
        *slot = Some(child);
        stderr
    };
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("rclone-stderr".into()).spawn(move || read_notice(stderr, tx)).map_err(|_| CloudError::Startup)?;
    let port = loop {
        current(generation)?;
        if !attempt.alive() {
            return Err(CloudError::Startup);
        }
        match rx.recv_timeout(remaining(deadline)?.min(Duration::from_millis(100))) {
            Ok(port) => break port,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CloudError::Startup),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    let basic = crate::hyperdownload::base64(format!("{user}:{pass}").as_bytes());
    let client = RcClient { generation, port, authorization: format!("Basic {basic}").into() };
    // Fail closed if this build ignored the authentication flags.
    current(generation)?;
    let names = check_access(client.post(Request::Probe, remaining(deadline)?), || client.list_remotes(Some(deadline)))?;
    remaining(deadline)?;
    if !attempt.alive() {
        return Err(CloudError::Startup);
    }
    Ok((client, names.into()))
}

fn check_access(anonymous: Result<Vec<u8>, CloudError>, signed_in: impl FnOnce() -> Result<Vec<String>, CloudError>) -> Result<Vec<String>, CloudError> {
    match anonymous {
        Err(CloudError::Denied) => signed_in(),
        Err(e) => Err(e),
        Ok(_) => Err(CloudError::Startup),
    }
}

fn http_error(error: ureq::Error) -> CloudError {
    match error {
        ureq::Error::Timeout(_) => CloudError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => CloudError::InvalidReply,
        _ => CloudError::Disconnected,
    }
}

fn status(code: u16) -> Result<(), CloudError> {
    match code {
        200 => Ok(()),
        401 | 403 => Err(CloudError::Denied),
        404 => Err(CloudError::Missing),
        405 | 501 => Err(CloudError::Unsupported),
        408 | 504 => Err(CloudError::Timeout),
        _ => Err(CloudError::InvalidReply),
    }
}

fn decode_remotes(bytes: &[u8]) -> Result<Vec<String>, CloudError> {
    let reply: Value = serde_json::from_slice(bytes).map_err(|_| CloudError::InvalidReply)?;
    if reply.get("error").is_some() {
        return Err(CloudError::InvalidReply);
    }
    match reply.get("remotes") {
        // An empty Go slice may be encoded as null. A missing field is an error.
        Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(names)) => names.iter().map(|name| {
            name.as_str().filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned).ok_or(CloudError::InvalidReply)
        }).collect(),
        _ => Err(CloudError::InvalidReply),
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(2).min(timeout)))
        .timeout_global(Some(timeout))
        .build().into()
}

#[derive(Clone, Copy)]
enum Request<'a> {
    Probe,
    Accounts,
    Providers,
    Create(&'a account::Setup),
    Continue(&'a account::Setup, &'a str, &'a str),
    StopOAuth,
    Mount(&'a str, char, bool),
    Unmount(char),
    Mounts,
    VfsStats(&'a str),
    VfsQueue(&'a str),
    List(&'a CloudPath),
    Stat(&'a CloudPath),
    Tree(&'a CloudPath),
    Submit(&'a transfer::Job),
    Change(&'a transfer::edit::Change),
    Status(u64),
    Stop(u64),
    Stats(&'a str),
}

impl Request<'_> {
    fn parts(&self) -> (&'static str, Value, u64) {
        match self {
            Self::Probe | Self::Accounts => ("config/listremotes", json!({}), MAX_REPLY),
            Self::Providers => ("config/providers", json!({}), MAX_LIST),
            Self::Create(setup) => ("config/create", setup.body(None), MAX_REPLY),
            Self::Continue(setup, state, result) => ("config/update", setup.body(Some((state, result))), MAX_REPLY),
            Self::StopOAuth => ("config/oauthstop", json!({}), MAX_REPLY),
            Self::Mount(name, letter, read_only) => ("mount/mount", json!({
                "fs": format!("{name}:"), "mountPoint": format!("{letter}:"),
                "network_mode": true, "volname": format!("hyperdrive-{letter}"),
                "read_only": read_only, "vfs_cache_mode": if *read_only { "off" } else { "writes" }
            }), MAX_REPLY),
            Self::Unmount(letter) => ("mount/unmount", json!({"mountPoint": format!("{letter}:")}), MAX_REPLY),
            Self::Mounts => ("mount/listmounts", json!({}), MAX_REPLY),
            Self::VfsStats(name) => ("vfs/stats", json!({"fs": format!("{name}:")}), MAX_REPLY),
            Self::VfsQueue(name) => ("vfs/queue", json!({"fs": format!("{name}:")}), MAX_REPLY),
            Self::List(folder) => ("operations/list", json!({
                "fs": format!("{}:", folder.remote()), "remote": folder.path(), "opt": {"recurse": false}
            }), MAX_LIST),
            Self::Stat(item) => ("operations/stat", json!({
                "fs": format!("{}:", item.remote()), "remote": item.path()
            }), MAX_REPLY),
            Self::Tree(folder) => ("operations/list", json!({
                "fs": format!("{}:{}", folder.remote(), folder.path()), "remote": "", "opt": {"recurse": true}
            }), MAX_LIST),
            Self::Submit(job) => job.parts(),
            Self::Change(change) => change.parts(),
            Self::Status(id) => ("job/status", json!({"jobid": id}), MAX_REPLY),
            Self::Stop(id) => ("job/stop", json!({"jobid": id}), MAX_REPLY),
            Self::Stats(group) => ("core/stats", json!({"group": group, "short": true}), MAX_REPLY),
        }
    }
}

impl RcClient {
    // Only the readiness probe is allowed to send a request without credentials.
    fn post(&self, request: Request<'_>, timeout: Duration) -> Result<Vec<u8>, CloudError> {
        let (method, body, limit) = request.parts();
        let url = format!("http://127.0.0.1:{}/{method}", self.port);
        let mut req = agent(timeout).post(url).header("Content-Type", "application/json");
        if !matches!(request, Request::Probe) {
            req = req.header("Authorization", self.authorization.as_ref());
        }
        let response = req.send(body.to_string()).map_err(http_error)?;
        status(response.status().as_u16())?;
        response.into_body().into_with_config().limit(limit).read_to_vec().map_err(http_error)
    }

    /// The first call shares the startup deadline. Later reads get their own budget.
    pub fn list_remotes(&self, deadline: Option<Instant>) -> Result<Vec<String>, CloudError> {
        let attempt = {
            let state = MANAGER.lock();
            if state.generation != self.generation {
                return Err(CloudError::Disconnected);
            }
            state.attempt.clone().ok_or(CloudError::Disconnected)?
        };
        if !attempt.alive() {
            return Err(CloudError::Disconnected);
        }
        let timeout = deadline.map(remaining).transpose()?.unwrap_or(REQUEST).min(REQUEST);
        let result = self.post(Request::Accounts, timeout).and_then(|bytes| decode_remotes(&bytes));
        current(self.generation)?;
        result
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    name: String,
    is_dir: bool,
    size: Option<i64>,
    mod_time: Option<String>,
}

fn decode_list(bytes: &[u8]) -> Result<Vec<Entry>, CloudError> {
    decode_listing(bytes, &mut Default::default())
}

fn decode_listing(bytes: &[u8], unknown: &mut std::collections::HashSet<String>) -> Result<Vec<Entry>, CloudError> {
    // An empty Go slice can be null, but an absent list is a failed reply.
    fn items<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Listed>, D::Error> {
        use serde::Deserialize;
        Ok(Option::<Vec<Listed>>::deserialize(d)?.unwrap_or_default())
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        #[serde(deserialize_with = "items")]
        list: Vec<Listed>,
        error: Option<serde::de::IgnoredAny>,
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| CloudError::InvalidReply)?;
    if reply.error.is_some() {
        return Err(CloudError::InvalidReply);
    }
    reply.list.into_iter().map(|item| {
        // Only Name belongs to this folder. Path can contain the whole remote path.
        if !rf_core::hyperdrive::valid_leaf(&item.name) {
            return Err(CloudError::InvalidReply);
        }
        let mut flags = if item.name.starts_with('.') { attrs::HIDDEN } else { 0 };
        let (kind, size) = if item.is_dir {
            flags |= attrs::DIRECTORY;
            (EntryKind::Dir, 0)
        } else {
            // Entry uses zero for both an empty file and an unknown size.
            if item.size.is_none_or(|n| n < 0) { unknown.insert(item.name.clone()); }
            (EntryKind::File, item.size.unwrap_or(0).max(0) as u64)
        };
        let modified = item.mod_time.as_deref().filter(|s| !s.starts_with("0001-01-01T00:00:00"))
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map_or(0, |t| t.timestamp_millis());
        Ok(Entry::new(&item.name, kind, size, modified, 0, flags))
    }).collect()
}

impl Manager {
    fn authorize(&self, generation: u64, folder: &CloudPath) -> Result<(), CloudError> {
        if !self.enabled || self.changing || self.generation != generation {
            return Err(CloudError::Disabled);
        }
        match &self.accounts {
            Accounts::Ready(names) if names.iter().any(|n| n == folder.remote()) => Ok(()),
            Accounts::Ready(_) => Err(CloudError::Missing),
            Accounts::Loading => Err(CloudError::Busy),
            _ => Err(CloudError::Disconnected),
        }
    }
}

pub fn enabled() -> bool {
    let state = MANAGER.lock();
    state.enabled && !state.changing
}

/// A restored tab can point to an uninstalled add-on even with the switch off.
/// Check the installation on a worker without starting a helper.
pub fn unavailable() -> CloudError {
    if program().is_none() { CloudError::NotInstalled } else { CloudError::Disabled }
}

// Keep stalled providers off GPUI's worker pool and leave room for job control.
// A queued tab can be closed before its turn, without ever contacting rclone.
type ReadFolder = Box<dyn FnOnce() + Send>;

fn readers() -> &'static mpsc::SyncSender<ReadFolder> {
    static READERS: OnceLock<mpsc::SyncSender<ReadFolder>> = OnceLock::new();
    READERS.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<ReadFolder>(32);
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..4 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name("rf-hyperdrive-list".into()).spawn(move || loop {
                let next = rx.lock().recv();
                let Ok(read) = next else { break };
                read();
            });
        }
        tx
    })
}

pub fn is_current(generation: u64) -> bool {
    current(generation).is_ok()
}

/// Prepare the sorted view on the same worker as the listing.
pub async fn list<T: Send + 'static>(
    folder: CloudPath,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    prepare: impl FnOnce(Vec<Entry>) -> T + Send + 'static,
) -> Result<(u64, T, std::collections::HashSet<String>), CloudError> {
    use std::sync::atomic::Ordering;
    let initial = MANAGER.lock().generation;
    let (tx, rx) = futures::channel::oneshot::channel();
    readers().try_send(Box::new(move || {
        let stopped = || cancel.load(Ordering::Relaxed) || tx.is_canceled();
        if stopped() || current(initial).is_err() {
            return;
        }
        if program().is_none() {
            let _ = tx.send(Err(CloudError::NotInstalled));
            return;
        }
        let result = connect().and_then(|client| {
            // A failed account refresh leaves the child alive. Retry must be
            // able to rebuild the allowlist without a trip to the sidebar.
            if matches!(MANAGER.lock().accounts, Accounts::Failed) {
                let names = client.list_remotes(None)?;
                MANAGER.lock().publish(client.generation, Ok(names.into()));
            }
            MANAGER.lock().authorize(client.generation, &folder)?;
            if stopped() {
                return Err(CloudError::Disconnected);
            }
            let bytes = client.post(Request::List(&folder), REQUEST)?;
            current(client.generation)?;
            if stopped() {
                return Err(CloudError::Disconnected);
            }
            let mut unknown = Default::default();
            let entries = decode_listing(&bytes, &mut unknown)?;
            let view = prepare(entries);
            MANAGER.lock().authorize(client.generation, &folder)?;
            Ok((client.generation, view, unknown))
        });
        let _ = tx.send(result);
    })).map_err(|_| CloudError::Busy)?;
    let result = rx.await.map_err(|_| CloudError::Disconnected)??;
    current(result.0)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_addresses_one_level_of_a_known_account() {
        let work = CloudPath::root("Work").unwrap();
        let (method, body, limit) = Request::List(&work).parts();
        assert_eq!(method, "operations/list");
        assert_eq!(body, json!({"fs":"Work:", "remote":"", "opt":{"recurse":false}}));
        assert_eq!(limit, MAX_LIST);
        let sub = work.child("Photos").unwrap().child("İzmir").unwrap();
        assert_eq!(Request::List(&sub).parts().1, json!({"fs":"Work:", "remote":"Photos/İzmir", "opt":{"recurse":false}}));
        let mut state = Manager { enabled: true, ..Default::default() };
        state.publish(0, Ok(vec!["Work".to_string()].into()));
        assert_eq!(state.authorize(0, &sub), Ok(()));
        assert_eq!(state.authorize(0, &CloudPath::root("work").unwrap()), Err(CloudError::Missing));
        state.invalidate();
        state.publish(1, Ok(vec!["Work".to_string()].into()));
        assert_eq!(state.authorize(0, &sub), Err(CloudError::Disabled));
        state.enabled = false;
        assert_eq!(state.authorize(1, &sub), Err(CloudError::Disabled));
    }

    #[test]
    fn listings_use_leaf_names_attributes_and_unix_milliseconds() {
        let entries = decode_list(r#"{"list":[
            {"Name":".İzmir","IsDir":true,"Size":12,"ModTime":"0001-01-01T00:00:00Z"},
            {"Name":"A.txt","Path":"../../other","IsDir":false,"Size":42,"ModTime":"1970-01-01T03:00:01.234567+03:00"},
            {"Name":"empty","IsDir":false,"Size":-1},
            {"Name":"other","IsDir":false,"ModTime":"unknown"}
        ]}"#.as_bytes()).unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries[0].is_dir() && entries[0].is_hidden());
        assert_eq!(entries[0].attrs, attrs::DIRECTORY | attrs::HIDDEN);
        assert_eq!((entries[0].size, entries[0].modified_ms), (0, 0));
        assert_eq!(&*entries[1].name, "A.txt");
        assert_eq!(entries[1].kind, EntryKind::File);
        assert_eq!((entries[1].size, entries[1].modified_ms), (42, 1234));
        for e in &entries[2..] {
            assert_eq!((e.size, e.modified_ms), (0, 0));
        }
    }

    #[test]
    fn only_an_empty_list_means_an_empty_folder() {
        for empty in [r#"{"list":[]}"#, r#"{"list":null}"#] {
            assert!(decode_list(empty.as_bytes()).unwrap().is_empty());
        }
        for invalid in ["{}", "oops", r#"{"list":[],"error":"private"}"#, r#"{"list":[{}]}"#,
            r#"{"list":[{"IsDir":true,"Name":".."}]}"#, r#"{"list":[{"IsDir":false,"Name":"sub/item"}]}"#] {
            assert_eq!(decode_list(invalid.as_bytes()).unwrap_err(), CloudError::InvalidReply);
        }
    }

    #[test]
    fn a_restored_folder_offers_the_action_that_can_reopen_it() {
        assert_eq!(CloudError::Disabled.recovery(), Recovery::Setting);
        assert_eq!(CloudError::NotInstalled.recovery(), Recovery::Addons);
        assert_eq!(CloudError::Disconnected.recovery(), Recovery::Retry);
        assert_eq!(CloudError::Timeout.recovery(), Recovery::Retry);
    }

    #[test]
    fn only_the_bound_ipv4_loopback_port_is_used() {
        let line = "2026/12/23 08:04:12 NOTICE: Serving remote control on ";
        assert_eq!(notice_port(&format!("{line}http://127.0.0.1:54321/\r\n")), Some(54321));
        assert_eq!(notice_port(&format!("{line}[http://127.0.0.1:65535/]")), Some(65535));
        assert_eq!(notice_port("NOTICE : Serving remote control on http://127.0.0.1:5572/"), Some(5572));
        for bad in ["http://localhost:1234/", "http://0.0.0.0:99", "http://127.0.0.1:0/",
            "http://127.0.0.1:65536", "http://127.0.0.1:+5", "http://127.0.0.1:4@host/",
            "http://127.0.0.1:12/path", "http://127.0.0.1:12/?extra", "[http://127.0.0.1:9/] extra"] {
            assert_eq!(notice_port(&format!("{line}{bad}")), None);
        }
        assert_eq!(notice_port("NOTICE: http://127.0.0.1:1234/"), None);
        assert_eq!(notice_port("ERROR : Serving remote control on http://127.0.0.1:1234/"), None);
    }

    #[test]
    fn the_pipe_discards_long_lines_and_diagnostics() {
        let (tx, rx) = mpsc::channel();
        let input = format!("{}\nNOTICE: Serving remote control on http://127.0.0.1:43/\nmore\n", "x".repeat(12000));
        let mut bytes = input.as_bytes();
        read_notice(&mut bytes, tx);
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), [43]);
        assert!(bytes.is_empty());
    }

    #[test]
    fn the_config_is_private_and_secrets_are_not_arguments() {
        let dir = Path::new(r"C:\test data\rclone");
        let cmd = command(Path::new(r"C:\addons\rclone.exe"), dir, "one-user", "one-pass");
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(args, ["rcd", "--rc-addr", "127.0.0.1:0", "--rc-no-auth=false", "--log-level", "NOTICE",
            "--ask-password=false", "--config", r"C:\test data\rclone\rclone.conf", "--cache-dir", r"C:\test data\rclone\cache"]);
        for (key, value) in [("RCLONE_RC_USER", "one-user"), ("RCLONE_RC_PASS", "one-pass")] {
            assert!(cmd.get_envs().any(|(k, v)| k.eq_ignore_ascii_case(std::ffi::OsStr::new(key)) && v == Some(std::ffi::OsStr::new(value))));
        }
    }

    #[test]
    fn send_credentials_only_after_anonymous_access_is_denied() {
        use CloudError::*;
        assert_eq!(check_access(Ok(Vec::new()), || panic!()), Err(Startup));
        assert_eq!(check_access(Err(Timeout), || panic!()), Err(Timeout));
        assert_eq!(check_access(Err(Denied), || Err(InvalidReply)), Err(InvalidReply));
        assert_eq!(check_access(Err(Denied), || Err(Denied)), Err(Denied));
        assert_eq!(check_access(Err(Denied), || Ok(vec!["work".into()])), Ok(vec!["work".into()]));
    }

    #[test]
    fn an_empty_config_is_not_a_failed_request() {
        assert_eq!(decode_remotes(r#"{"remotes":["work","İzmir","Work","A B+1"]}"#.as_bytes()).unwrap(), ["work", "İzmir", "Work", "A B+1"]);
        for empty in [r#"{"remotes":[]}"#, r#"{"remotes":null}"#] {
            assert_eq!(decode_remotes(empty.as_bytes()), Ok(Vec::new()));
        }
        for bad in ["{}", "[]", "oops", r#"{"remotes":[3]}"#, r#"{"remotes":[""]}"#, r#"{"remotes":["a\nb"]}"#,
            r#"{"remotes":[" "]}"#, r#"{"remotes":[],"error":"private"}"#] {
            assert_eq!(decode_remotes(bad.as_bytes()), Err(CloudError::InvalidReply));
        }
    }

    #[test]
    fn unknown_sizes_do_not_authorize_an_automatic_preview() {
        let mut unknown = std::collections::HashSet::new();
        decode_listing(br#"{"list":[{"Name":"zero","IsDir":false,"Size":0},
            {"Name":"missing","IsDir":false},{"Name":"negative","IsDir":false,"Size":-1}]}"#, &mut unknown).unwrap();
        assert_eq!(unknown, std::collections::HashSet::from(["missing".into(), "negative".into()]));
    }

    #[test]
    fn only_installed_enabled_accounts_reach_the_sidebar() {
        let mut state = Manager::default();
        let names: Arc<[String]> = vec!["work".into()].into();
        state.publish(0, Ok(names.clone()));
        assert_eq!(state.accounts, Accounts::Hidden);
        state.enabled = true;
        state.publish(0, Err(CloudError::NotInstalled));
        assert_eq!(state.accounts, Accounts::Hidden);
        assert_eq!(state.request(1, true), None);
        state.publish(0, Ok(Arc::from([])));
        assert!(matches!(&state.accounts, Accounts::Ready(list) if list.is_empty()));
        state.publish(0, Err(CloudError::Timeout));
        assert_eq!(state.accounts, Accounts::Failed);
        state.publish(0, Ok(names.clone()));
        assert_eq!(state.accounts, Accounts::Ready(names.clone()));
        state.changing = true;
        state.invalidate();
        assert_eq!(state.accounts, Accounts::Hidden);
        state.changing = false;
        state.publish(0, Ok(names));
        assert_eq!(state.accounts, Accounts::Hidden);
    }

    #[test]
    fn windows_share_startup_refresh_and_retry() {
        let mut state = Manager { enabled: true, ..Default::default() };
        let (generation, attempt) = state.begin().unwrap();
        let version = state.seen.unwrap();
        let next = version.wrapping_add(1);
        assert_eq!(state.request(next, false), None);
        let client = RcClient { generation, port: 1, authorization: "".into() };
        assert!(attempt.ready.set(Ok(client)).is_ok());
        state.publish(generation, Ok(Arc::from([])));
        assert_eq!(state.request(version, false), None);
        assert_eq!(state.request(next, false), Some((generation, true)));
        assert_eq!(state.accounts, Accounts::Loading);
        assert_eq!(state.request(next, true), None);
        state.publish(generation, Err(CloudError::InvalidReply));
        assert_eq!(state.request(next, false), None);
        assert_eq!(state.request(next, true), Some((generation, true)));
        state.invalidate();
        state.publish(generation, Err(CloudError::Timeout));
        assert_eq!(state.accounts, Accounts::Hidden);
    }

    #[test]
    fn local_calls_do_not_follow_redirects_or_use_a_proxy() {
        let http = agent(REQUEST);
        assert!(http.config().proxy().is_none());
        assert_eq!(http.config().max_redirects(), 0);
        assert_eq!(status(302), Err(CloudError::InvalidReply));
        assert_eq!(status(401), Err(CloudError::Denied));
        assert_eq!(status(504), Err(CloudError::Timeout));
        assert_eq!(status(200), Ok(()));
    }

    #[test]
    fn startup_is_shared_and_stale_clients_lose_their_generation() {
        let mut state = Manager::default();
        assert!(matches!(state.begin(), Err(CloudError::Disabled)));
        state.enabled = true;
        let (first, a) = state.begin().unwrap();
        let (_, b) = state.begin().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        state.changing = true;
        state.invalidate();
        assert!(matches!(state.begin(), Err(CloudError::Disabled)));
        state.changing = false;
        let (second, c) = state.begin().unwrap();
        assert_ne!(first, second);
        assert!(!Arc::ptr_eq(&a, &c));
        assert!(c.ready.set(Err(CloudError::NotInstalled)).is_ok());
        let (retry, _) = state.begin().unwrap();
        assert_ne!(second, retry);
    }

    #[test]
    fn existing_settings_do_not_opt_in() {
        assert!(!crate::settings::Settings::parse_lenient_pub("").unwrap().hyperdrive_enabled);
    }
}
