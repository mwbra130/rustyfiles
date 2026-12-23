//! Cloud operations and temporary downloads share one job tracker.
use super::{Attempt, CloudError, CloudPath, MANAGER, MAX_REPLY, REQUEST, RcClient, Request, connect, current, decode_list, program};
use crate::t;
use anyhow::{Result, anyhow, bail, ensure};
use rf_core::hyperdrive::{is_cloud, valid_leaf};
use rf_win::fastcopy::{Conflict, Resolve};
use rf_win::fileops::{Tracker, Transfer};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

pub(crate) mod edit;
pub(crate) mod temp;

fn unsafe_path() -> anyhow::Error {
    anyhow!(t!("Bu ad veya konum hyperdrive aktarımı için kullanılamaz."))
}

fn lost() -> anyhow::Error {
    anyhow!(t!("hyperdrive işleminin sonucu doğrulanamadı. Yeniden denemeden önce ilgili klasörleri kontrol edin."))
}

fn message(e: CloudError) -> anyhow::Error {
    anyhow!(e.message())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Endpoint {
    Local(PathBuf),
    Cloud(CloudPath),
}

impl Endpoint {
    fn parse(path: &Path) -> Result<Self> {
        if is_cloud(path) {
            return CloudPath::parse(path).map(Self::Cloud).ok_or_else(unsafe_path);
        }
        // Reject shell names, drive-relative paths and device namespaces. A
        // local fs must never be interpreted as another rclone backend.
        let mut parts = path.components();
        if !path.is_absolute() || !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(_, _)))
            || path.to_str().is_none() || parts.any(|part| match part {
                Component::Normal(n) => !n.to_str().is_some_and(rf_win::sftp::local_name_ok),
                Component::RootDir => false,
                _ => true,
            })
        {
            return Err(unsafe_path());
        }
        Ok(Self::Local(path.to_owned()))
    }

    fn child(&self, name: &str) -> Result<Self> {
        match self {
            Self::Cloud(p) => p.child(name).map(Self::Cloud).ok_or_else(unsafe_path),
            Self::Local(p) if rf_win::sftp::local_name_ok(name) => Ok(Self::Local(p.join(name))),
            _ => Err(unsafe_path()),
        }
    }

    fn name(&self) -> Result<&str> {
        match self {
            Self::Cloud(p) if !p.path().is_empty() => Ok(p.name()),
            Self::Local(p) => p.file_name().and_then(|s| s.to_str()).ok_or_else(unsafe_path),
            _ => Err(unsafe_path()),
        }
    }

    fn address(&self) -> PathBuf {
        match self {
            Self::Cloud(p) => p.address(),
            Self::Local(p) => p.clone(),
        }
    }

    fn folder(&self) -> String {
        match self {
            Self::Cloud(p) => format!("{}:{}", p.remote(), p.path()),
            Self::Local(p) => p.to_string_lossy().into_owned(),
        }
    }

    // Only called for planned items. Both endpoints have a validated leaf.
    fn file(&self) -> (String, &str) {
        match self {
            Self::Cloud(p) => (format!("{}:", p.remote()), p.path()),
            Self::Local(p) => (p.parent().unwrap().to_string_lossy().into_owned(), p.file_name().unwrap().to_str().unwrap()),
        }
    }

    fn contains(&self, other: &Self) -> bool {
        let (Self::Cloud(a), Self::Cloud(b)) = (self, other) else { return false };
        if a.remote() != b.remote() { return false; }
        let (a, b) = (a.path().to_uppercase(), b.path().to_uppercase());
        a == b || b.strip_prefix(&a).is_some_and(|s| s.starts_with('/'))
    }

    fn account(&self) -> Option<&str> {
        match self { Self::Cloud(p) => Some(p.remote()), _ => None }
    }
}

#[derive(Debug)]
pub(super) struct Job {
    src: Endpoint,
    dst: Endpoint,
    kind: Transfer,
    dir: bool,
    size: Option<u64>,
    replace: bool,
}

impl Job {
    pub(super) fn parts(&self) -> (&'static str, Value, u64) {
        let moving = self.kind == Transfer::Move;
        let (method, mut args) = if self.dir {
            let mut args = json!({"srcFs": self.src.folder(), "dstFs": self.dst.folder(), "createEmptySrcDirs": true});
            if moving {
                args["deleteEmptySrcDirs"] = json!(true);
            }
            (if moving { "sync/move" } else { "sync/copy" }, args)
        } else {
            let (src, from) = self.src.file();
            let (dst, to) = self.dst.file();
            (if moving { "operations/movefile" } else { "operations/copyfile" },
                json!({"srcFs": src, "srcRemote": from, "dstFs": dst, "dstRemote": to}))
        };
        args["_async"] = json!(true);
        // Equal size and modification time alone must not discard a cut.
        args["_config"] = json!({"IgnoreTimes": true, "Immutable": !self.replace});
        (method, args, MAX_REPLY)
    }
}

struct Session {
    client: RcClient,
    attempt: Arc<Attempt>,
}

// Two workers can finish the same existence check before either write is
// visible. Reserve the destination and any source that will disappear.
struct Active {
    src: PathBuf,
    dst: PathBuf,
    moving: bool,
}

static ACTIVE: parking_lot::Mutex<Vec<Active>> = parking_lot::Mutex::new(Vec::new());

struct Reservation(PathBuf);

impl Active {
    fn key(item: &Endpoint) -> PathBuf {
        match item {
            Endpoint::Local(p) => PathBuf::from(p.to_string_lossy().to_uppercase()),
            Endpoint::Cloud(p) => PathBuf::from(format!("rclone:{}:/{}", p.remote(), p.path().to_uppercase())),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        let touches = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        touches(&self.dst, &other.dst) || touches(&self.dst, &other.src) || touches(&self.src, &other.dst)
            || (self.moving || other.moving) && touches(&self.src, &other.src)
    }

    fn reserve(src: &Endpoint, dst: &Endpoint, moving: bool) -> Result<Reservation> {
        let item = Self { src: Self::key(src), dst: Self::key(dst), moving };
        let mut active = ACTIVE.lock();
        ensure!(!active.iter().any(|other| item.overlaps(other)), "{}", t!("hyperdrive aktarımı sürüyor. Bittiğinde yeniden deneyin."));
        let guard = Reservation(item.dst.clone());
        active.push(item);
        Ok(guard)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        ACTIVE.lock().retain(|item| item.dst != self.0);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        MANAGER.lock().transfers -= 1;
    }
}

impl Session {
    fn open(generation: u64, sources: &[Endpoint], dest: &Endpoint) -> Result<Self> {
        current(generation).map_err(message)?;
        ensure!(program().is_some(), "{}", CloudError::NotInstalled.message());
        let client = connect().map_err(message)?;
        let mut state = MANAGER.lock();
        ensure!(client.generation == generation, "{}", CloudError::Disconnected.message());
        for endpoint in sources.iter().chain([dest]) {
            if let Endpoint::Cloud(p) = endpoint {
                state.authorize(generation, p).map_err(message)?;
            }
        }
        ensure!(state.transfers < 4, "{}", t!("hyperdrive aktarımı sürüyor. Bittiğinde yeniden deneyin."));
        let attempt = state.attempt.clone().ok_or_else(lost)?;
        state.transfers += 1;
        Ok(Self { client, attempt })
    }

    fn call(&self, request: Request<'_>) -> Result<Value, CloudError> {
        current(self.client.generation)?;
        let control = matches!(request, Request::Status(_) | Request::Stats(_) | Request::Stop(_));
        if let Request::Stop(id) = &request && !self.attempt.jobs.lock().remove(id) {
            return Err(CloudError::Disconnected);
        }
        let bytes = self.client.post(request, if control { Duration::from_secs(5) } else { REQUEST })?;
        current(self.client.generation)?;
        serde_json::from_slice(&bytes).map_err(|_| CloudError::InvalidReply)
    }

    fn names(&self, dest: &Endpoint) -> Result<HashMap<String, String>> {
        let mut names = HashMap::new();
        let mut add = |name: String| {
            // Two names differing only by case cannot safely share a Replace answer.
            names.entry(name.to_uppercase()).and_modify(|n: &mut String| n.clear()).or_insert(name);
        };
        match dest {
            Endpoint::Cloud(p) => {
                current(self.client.generation).map_err(message)?;
                let data = self.client.post(Request::List(p), REQUEST).map_err(message)?;
                for entry in decode_list(&data).map_err(message)? {
                    add(entry.name.to_string());
                }
            }
            Endpoint::Local(p) => {
                for e in std::fs::read_dir(p)? {
                    add(e?.file_name().into_string().map_err(|_| unsafe_path())?);
                }
            }
        }
        Ok(names)
    }

    fn inspect(&self, item: &Endpoint) -> Result<Option<Info>> {
        match item {
            Endpoint::Local(p) => match std::fs::symlink_metadata(p) {
                Ok(meta) => local_info(meta).map(Some),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            Endpoint::Cloud(p) => stat(&self.call(Request::Stat(p)).map_err(message)?),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Info {
    dir: bool,
    size: Option<u64>,
    time: Option<SystemTime>,
}

fn local_info(meta: std::fs::Metadata) -> Result<Info> {
    use std::os::windows::fs::MetadataExt;
    // rclone can skip junctions. A successful move must not quietly leave
    // part of the selection behind or follow a link outside it.
    if meta.file_attributes() & 0x400 != 0 || !(meta.is_dir() || meta.is_file()) {
        return Err(unsafe_path());
    }
    Ok(Info { dir: meta.is_dir(), size: meta.is_file().then_some(meta.len()), time: meta.modified().ok() })
}

fn stat(reply: &Value) -> Result<Option<Info>> {
    let invalid = || message(CloudError::InvalidReply);
    if reply.get("error").is_some() { return Err(invalid()); }
    let item = reply.get("item").ok_or_else(invalid)?;
    if item.is_null() { return Ok(None); }
    let dir = item["IsDir"].as_bool().ok_or_else(invalid)?;
    let time = item["ModTime"].as_str().filter(|s| !s.starts_with("0001-"))
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(SystemTime::from);
    Ok(Some(Info { dir, size: item["Size"].as_u64(), time }))
}

// A folder job enumerates its own contents. Check the whole tree first,
// including names that a Windows destination would fold onto one another.
fn tree_size(reply: &Value, windows: bool) -> Result<Option<u64>> {
    let invalid = || message(CloudError::InvalidReply);
    if reply.get("error").is_some() { return Err(invalid()); }
    let list = reply.get("list").ok_or_else(invalid)?;
    if list.is_null() { return Ok(Some(0)); }
    let mut seen = HashSet::new();
    let mut bytes = Some(0u64);
    for entry in list.as_array().ok_or_else(invalid)? {
        let path = entry["Path"].as_str().ok_or_else(invalid)?;
        if !path.split('/').all(|n| valid_leaf(n) && (!windows || rf_win::sftp::local_name_ok(n)))
            || entry["Name"].as_str() != path.rsplit('/').next()
            || !seen.insert(path.to_uppercase())
        {
            return Err(unsafe_path());
        }
        if !entry["IsDir"].as_bool().ok_or_else(invalid)? {
            bytes = bytes.and_then(|n| n.checked_add(entry["Size"].as_u64()?));
        }
    }
    Ok(bytes)
}

fn local_tree_size(root: &Path, tracker: &Tracker) -> Result<Option<u64>> {
    let mut dirs = vec![root.to_owned()];
    let mut size = 0u64;
    while let Some(dir) = dirs.pop() {
        let mut names = HashSet::new();
        for child in std::fs::read_dir(dir)? {
            if tracker.cancel.load(Ordering::Relaxed) { return Ok(None); }
            let child = child?;
            let name = child.file_name().into_string().map_err(|_| unsafe_path())?;
            if !rf_win::sftp::local_name_ok(&name) || !names.insert(name.to_uppercase()) { return Err(unsafe_path()); }
            let info = local_info(child.metadata()?)?;
            if info.dir {
                dirs.push(child.path());
            } else {
                size = size.saturating_add(info.size.unwrap_or(0));
            }
        }
    }
    Ok(Some(size))
}

fn plan(session: &Session, kind: Transfer, sources: Vec<Endpoint>, dest: &Endpoint, tracker: &Tracker) -> Result<Option<Vec<Job>>> {
    let mut names = session.names(dest)?;
    let mut jobs = Vec::new();
    let mut conflicts = Vec::new();
    let mut indices = Vec::new();
    let mut incoming = HashSet::new();
    for src in sources {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(None); }
        let name = src.name()?;
        let key = name.to_uppercase();
        if !incoming.insert(key.clone()) || src.contains(dest) { return Err(unsafe_path()); }
        let mut dst = dest.child(name)?;
        let info = session.inspect(&src)?.ok_or_else(|| message(CloudError::Missing))?;
        if let Some(existing) = names.get(&key) {
            dst = dest.child(existing)?;
            if src.contains(&dst) {
                if kind == Transfer::Move { return Err(unsafe_path()); }
                dst = dest.child(&rf_win::remote::kept_name(name, info.dir, &|s| names.contains_key(&s.to_uppercase())))?;
            } else {
                let old = session.inspect(&dst)?.ok_or_else(|| message(CloudError::Missing))?;
                indices.push(jobs.len());
                conflicts.push(Conflict {
                    src: src.address(), dst: dst.address(), src_dir: info.dir, dst_dir: old.dir,
                    src_size: info.size.unwrap_or(0), dst_size: old.size.unwrap_or(0), src_time: info.time, dst_time: old.time,
                });
            }
        }
        names.insert(dst.name()?.to_uppercase(), dst.name()?.to_owned());
        jobs.push(Job { src, dst, kind, dir: info.dir, size: info.size, replace: false });
    }
    if !conflicts.is_empty() {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(None); }
        current(session.client.generation).map_err(message)?;
        let Some(answers) = tracker.ask.as_ref().and_then(|ask| ask(&conflicts)) else { return Ok(None) };
        if answers.len() != conflicts.len() { return Ok(None); }
        let mut skip = HashSet::new();
        for ((index, clash), answer) in indices.into_iter().zip(conflicts).zip(answers) {
            let job = &mut jobs[index];
            match answer {
                Resolve::Skip => { skip.insert(index); }
                Resolve::Replace if !clash.src_dir && !clash.dst_dir => job.replace = true,
                Resolve::Replace => bail!("{}", t!("Bir klasörün üzerine yazılamaz. Atla veya İkisini de tut seçeneğini kullanın.")),
                Resolve::KeepBoth | Resolve::As(_) => {
                    let wanted = match &answer {
                        Resolve::As(n) if valid_leaf(n) => n.as_str(),
                        _ => job.src.name()?,
                    };
                    let taken = |s: &str| names.contains_key(&s.to_uppercase());
                    let new = if taken(wanted) { rf_win::remote::kept_name(wanted, job.dir, &taken) } else { wanted.to_owned() };
                    job.dst = dest.child(&new)?;
                    names.insert(new.to_uppercase(), new);
                }
            }
        }
        jobs = jobs.into_iter().enumerate().filter_map(|(i, job)| (!skip.contains(&i)).then_some(job)).collect();
    }
    for job in &mut jobs {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(None); }
        if job.src.contains(&job.dst) { return Err(unsafe_path()); }
        if job.dir {
            job.size = match &job.src {
                Endpoint::Local(p) => local_tree_size(p, tracker)?,
                Endpoint::Cloud(p) => tree_size(&session.call(Request::Tree(p)).map_err(message)?, matches!(dest, Endpoint::Local(_)))?,
            };
        }
    }
    Ok(Some(jobs))
}

#[derive(Debug, PartialEq)]
pub(super) enum State {
    Running,
    Finished(bool),
}

pub(super) fn status(reply: &Value, id: u64, instance: Option<&str>) -> Option<State> {
    if reply["id"].as_u64()? != id || instance.is_some_and(|s| reply["executeId"].as_str() != Some(s)) {
        return None;
    }
    if !reply["finished"].as_bool()? { return Some(State::Running); }
    Some(State::Finished(reply["success"].as_bool()?))
}

fn progress(before: u64, stats: &Value, after: Option<u64>) -> Option<(u64, u64)> {
    let total = stats["totalBytes"].as_u64().filter(|n| *n > 0)?;
    let done = stats["bytes"].as_u64()?.min(total);
    Some((before.saturating_add(done), before.saturating_add(total).saturating_add(after?)))
}

// job/status alone decides completion. Missing stats cost a progress sample,
// never a retry of the write. The supplied client belongs to one launch.
fn follow(
    id: u64, instance: Option<&str>, tracker: &Tracker,
    mut call: impl FnMut(Request<'_>) -> Result<Value, CloudError>,
    mut report: impl FnMut(&Value), mut wait: impl FnMut(),
) -> Result<bool> {
    let group = format!("job/{id}");
    let mut failures = 0;
    let mut stopping = None;
    let mut acknowledged = false;
    loop {
        if stopping.is_none() && tracker.cancel.load(Ordering::Relaxed) {
            stopping = Some(Instant::now());
            acknowledged = call(Request::Stop(id)).is_ok_and(|v| v.is_object() && v.get("error").is_none());
        }
        let reply = call(Request::Status(id));
        let state = reply.as_ref().ok().and_then(|r| status(r, id, instance));
        match state {
            Some(State::Finished(true)) => return Ok(true),
            Some(State::Finished(false)) if acknowledged => return Ok(false),
            Some(State::Finished(false)) => bail!("{}", t!("hyperdrive işlemi başarısız oldu. Bazı değişiklikler uygulanmış olabilir.")),
            Some(State::Running) => {
                failures = 0;
                if stopping.is_none() && !tracker.cancel.load(Ordering::Relaxed) && let Ok(stats) = call(Request::Stats(&group)) {
                    report(&stats);
                }
            }
            None => {
                failures += 1;
                if failures >= 3 {
                    // A transient failure of job/status can leave a move running.
                    // Stop only on this client, never on a replacement helper.
                    if stopping.is_none() && reply.is_err() {
                        let _ = call(Request::Stop(id));
                    }
                    return Err(lost());
                }
            }
        }
        if stopping.is_some_and(|at| at.elapsed() >= Duration::from_secs(15)) { return Err(lost()); }
        wait();
    }
}

impl Session {
    fn submit(&self, request: Request<'_>, tracker: &Tracker, report: impl FnMut(&Value)) -> Result<bool> {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let submitted = self.call(request).map_err(|_| lost())?;
        let id = submitted["jobid"].as_u64().filter(|n| *n > 0).ok_or_else(lost)?;
        self.attempt.jobs.lock().insert(id);
        let done = follow(id, submitted["executeId"].as_str(), tracker, |req| self.call(req), report,
            || {
                // Wake promptly on a selection change. Once stopping, keep the normal poll interval.
                let stopping = tracker.cancel.load(Ordering::Relaxed);
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(50));
                    if !stopping && tracker.cancel.load(Ordering::Relaxed) { break; }
                }
            });
        self.attempt.jobs.lock().remove(&id);
        done
    }
}

pub(crate) fn generation() -> Option<u64> {
    let state = MANAGER.lock();
    (state.enabled && !state.changing).then_some(state.generation)
}

pub(crate) fn run(
    generation: u64, kind: Transfer, sources: &[PathBuf], dest: &Path, tracker: &Tracker,
    mut arrived: impl FnMut(PathBuf),
) -> Result<bool> {
    let dest = Endpoint::parse(dest)?;
    let sources = sources.iter().map(|p| Endpoint::parse(p)).collect::<Result<Vec<_>>>()?;
    if sources.is_empty() || sources.iter().any(|s| s.account() != sources[0].account())
        || dest.account().is_none() && sources[0].account().is_none()
    {
        return Err(unsafe_path());
    }
    if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
    let session = Session::open(generation, &sources, &dest)?;
    let Some(jobs) = plan(&session, kind, sources, &dest, tracker)? else { return Ok(false) };
    let count = jobs.len() as u32;
    let mut before = 0u64;
    let mut remaining = jobs.iter().rev().scan(Some(0u64), |sum, job| {
        let after = *sum;
        *sum = after.and_then(|s| s.checked_add(job.size?));
        Some(after)
    }).collect::<Vec<_>>();
    for (i, job) in jobs.iter().enumerate() {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let after = remaining.pop().flatten();
        tracker.bytes.set(0, 0);
        (tracker.on_progress)(count, i as u32, Some(job.src.name()?.to_owned()));
        // A second paste can have filled a formerly free name during the dialog.
        let _reservation = Active::reserve(&job.src, &job.dst, kind == Transfer::Move)?;
        let existing = session.inspect(&job.dst)?;
        if existing.is_some() != job.replace || existing.is_some_and(|info| info.dir) { return Err(unsafe_path()); }
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        if !session.inspect(&job.src)?.is_some_and(|info| info.dir == job.dir) { return Err(unsafe_path()); }
        {
            let state = MANAGER.lock();
            for endpoint in [&job.src, &job.dst] {
                if let Endpoint::Cloud(p) = endpoint {
                    state.authorize(generation, p).map_err(message)?;
                }
            }
        }
        let mut size = job.size.unwrap_or(0);
        let done = session.submit(Request::Submit(job), tracker, |stats| {
            if let Some(n) = stats["totalBytes"].as_u64().filter(|n| *n > 0) { size = n; }
            let (d, t) = progress(before, stats, after).unwrap_or_default();
            tracker.bytes.set(d, t);
            (tracker.on_progress)(count, i as u32, None);
        });
        if !done? { return Ok(false); }
        before = before.saturating_add(size);
        arrived(job.dst.address());
        let total = after.map(|n| before.saturating_add(n)).unwrap_or(0);
        tracker.bytes.set(before, total);
        (tracker.on_progress)(count, i as u32 + 1, None);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(path: &str) -> Endpoint {
        Endpoint::parse(Path::new(path)).unwrap()
    }

    #[test]
    fn files_use_relative_names_and_folder_jobs_include_the_leaf() {
        let mut job = Job {
            src: endpoint(r"C:\Trips\İzmir.jpg"), dst: endpoint("rclone:home:Photos/İzmir.jpg"),
            kind: Transfer::Copy, dir: false, size: Some(12), replace: false,
        };
        let (method, args, _) = Request::Submit(&job).parts();
        assert_eq!(method, "operations/copyfile");
        assert_eq!(args, json!({"srcFs":r"C:\Trips", "srcRemote":"İzmir.jpg", "dstFs":"home:", "dstRemote":"Photos/İzmir.jpg",
            "_async":true, "_config":{"IgnoreTimes":true, "Immutable":true}}));
        std::mem::swap(&mut job.src, &mut job.dst);
        job.kind = Transfer::Move;
        job.replace = true;
        let (method, args, _) = job.parts();
        assert_eq!(method, "operations/movefile");
        assert_eq!(args["srcFs"], "home:");
        assert_eq!(args["dstRemote"], "İzmir.jpg");
        assert_eq!(args["_config"]["Immutable"], false);
        assert_eq!(args["_config"]["IgnoreTimes"], true);
        job.src = endpoint("rclone:work:May");
        job.dst = endpoint("rclone:home:Trips/May (2)");
        job.dir = true;
        job.replace = false;
        let (method, args, _) = job.parts();
        assert_eq!(method, "sync/move");
        assert_eq!(args["srcFs"], "work:May");
        assert_eq!(args["dstFs"], "home:Trips/May (2)");
        assert_eq!(args["deleteEmptySrcDirs"], true);
        job.kind = Transfer::Copy;
        let (method, args, _) = job.parts();
        assert_eq!(method, "sync/copy");
        assert!(args.get("deleteEmptySrcDirs").is_none());
        assert_eq!(args["createEmptySrcDirs"], true);
    }

    #[test]
    fn endpoints_reject_ambiguous_addresses_and_unsafe_download_names() {
        for bad in ["rclone:C:Windows", "rclone:work:../a", "ftp://host/a", "sftp://host/a",
            "C:relative", "local:foo", r"\\.\PhysicalDrive0", r"C:\a\..\b", r"C:\a:b"] {
            assert!(Endpoint::parse(Path::new(bad)).is_err(), "{bad}");
        }
        assert!(endpoint("rclone:work:").name().is_err());
        let src = endpoint("rclone:work:May");
        assert!(src.contains(&src));
        assert!(src.contains(&endpoint("rclone:work:may/1")));
        assert!(!src.contains(&endpoint("rclone:work:maybe")));
        assert!(!src.contains(&endpoint("rclone:home:May")));
        for bad in ["..", "a/b", "NUL.txt", "a:b", "a.", "x\\y", ""] {
            assert!(endpoint(r"C:\here").child(bad).is_err());
        }
    }

    #[test]
    fn concurrent_copies_can_read_the_same_file_but_not_move_it_or_share_a_destination() {
        let active = |src, dst, moving| Active { src: Active::key(&endpoint(src)), dst: Active::key(&endpoint(dst)), moving };
        let first = active("rclone:work:May", r"C:\Photos\May", false);
        assert!(!first.overlaps(&active("rclone:work:May", r"C:\Photos\May2", false)));
        assert!(first.overlaps(&active("rclone:work:May/1.jpg", r"D:\1.jpg", true)));
        assert!(first.overlaps(&active("rclone:home:May", r"C:\photos\may", false)));
        assert!(first.overlaps(&active(r"C:\Photos\May\1.jpg", "rclone:other:1.jpg", false)));
    }

    #[test]
    fn cloud_folders_have_no_replace_choice_but_files_still_do() {
        let mut clash = Conflict {
            src: "rclone:work:May".into(), dst: r"C:\May".into(),
            src_dir: false, dst_dir: false, src_size: 1, dst_size: 1, src_time: None, dst_time: None,
        };
        assert!(!crate::conflict_dialog::cloud_folder(&clash));
        clash.dst_dir = true;
        assert!(crate::conflict_dialog::cloud_folder(&clash));
        clash.src_dir = true;
        assert!(crate::conflict_dialog::cloud_folder(&clash));
        clash.src = r"D:\May".into();
        assert!(!crate::conflict_dialog::cloud_folder(&clash));
    }

    #[test]
    fn only_an_explicit_null_is_missing_and_nested_collisions_stop_a_move() {
        assert_eq!(stat(&json!({"item": null})).unwrap(), None);
        for bad in [json!({}), json!({"error":"denied","item":null}), json!({"item":{}})] {
            assert!(stat(&bad).is_err());
        }
        let first = json!({"Name":"A", "Path":"dir/A","IsDir":false,"Size":44});
        assert_eq!(tree_size(&json!({"list":[first]}), true).unwrap(), Some(44));
        assert_eq!(stat(&json!({"item":{"IsDir":false,"Size":-1}})).unwrap().unwrap().size, None);
        for path in ["dir/a", "../a", "dir/CON/a", "dir//a", "dir/a."] {
            let other = json!({"Name":path.rsplit('/').next(), "Path":path,"IsDir":false,"Size":9});
            assert!(tree_size(&json!({"list":[first, other]}), true).is_err(), "{path}");
        }
    }

    #[test]
    fn repeated_samples_count_previous_jobs_once_and_allow_changing_totals() {
        let sample = |done: i64, total: i64| json!({"bytes":done,"totalBytes":total});
        assert_eq!(progress(20, &sample(1, 4), Some(10)), Some((21, 34)));
        assert_eq!(progress(20, &sample(2, 8), Some(10)), Some((22, 38)));
        assert_eq!(progress(20, &sample(12, 8), Some(0)), Some((28, 28)));
        assert_eq!(progress(20, &sample(1, 0), Some(0)), None);
        assert_eq!(progress(20, &sample(1, -1), Some(0)), None);
        assert_eq!(progress(20, &sample(1, 2), None), None);
        assert_eq!(progress(u64::MAX, &sample(1, 2), Some(1)), Some((u64::MAX, u64::MAX)));
    }

    fn tracker() -> Tracker {
        Tracker::new(Box::new(|_, _, _| {}), Arc::default())
    }

    #[test]
    fn a_job_never_uses_another_jobs_stats_or_a_restarted_helpers_result() {
        let done = json!({"id":7, "executeId":"first", "finished":true, "success":true});
        assert_eq!(status(&done, 8, Some("first")), None);
        assert_eq!(status(&done, 7, Some("second")), None);
        assert_eq!(status(&json!({"id":7,"finished":true}), 7, None), None);
        let mut polls = 0;
        let mut samples = 0;
        let result = follow(7, Some("first"), &tracker(), |req| {
            let (method, args, _) = req.parts();
            match method {
                "job/status" => {
                    assert_eq!(args, json!({"jobid":7}));
                    polls += 1;
                    if polls == 2 { return Ok(done.clone()); }
                    Ok(json!({"id":7,"executeId":"first","finished":false}))
                }
                "core/stats" => {
                    assert_eq!(args["group"], "job/7");
                    Ok(json!({"bytes":7,"totalBytes":7}))
                }
                _ => panic!("unexpected request"),
            }
        }, |_| samples += 1, || {});
        assert!(result.unwrap());
        assert_eq!((polls, samples), (2, 1));
    }

    #[test]
    fn cancel_stops_once_and_a_completed_move_wins_the_race() {
        for success in [true, false] {
            let tracker = tracker();
            tracker.cancel.store(true, Ordering::Relaxed);
            let mut stops = 0;
            let mut polls = 0;
            let result = follow(3, None, &tracker, |req| match req {
                Request::Stop(3) => { stops += 1; Ok(json!({})) }
                Request::Status(3) => {
                    polls += 1;
                    Ok(json!({"id":3, "finished":polls == 2, "success":success}))
                }
                _ => panic!("unexpected request"),
            }, |_| panic!(), || {});
            assert_eq!(result.unwrap(), success);
            assert_eq!((stops, polls), (1, 2));
        }
    }

    #[test]
    fn a_failed_stop_does_not_confirm_cancellation_or_expose_raw_errors() {
        let tracker = tracker();
        tracker.cancel.store(true, Ordering::Relaxed);
        let result = follow(8, None, &tracker, |req| match req {
            Request::Stop(8) => Err(CloudError::Timeout),
            Request::Status(8) => Ok(json!({"id":8, "finished":true, "success":false, "error":"provider details"})),
            _ => panic!("unexpected request"),
        }, |_| panic!(), || {});
        assert!(!result.unwrap_err().to_string().contains("provider details"));
    }

    #[test]
    fn lost_replies_are_bounded_and_never_resubmit_a_write() {
        let mut calls = Vec::new();
        let result = follow(2, None, &tracker(), |req| {
            calls.push(req.parts().0);
            Err(CloudError::Timeout)
        }, |_| panic!(), || {});
        assert!(result.is_err());
        assert_eq!(calls, ["job/status", "job/status", "job/status", "job/stop"]);
    }
}
