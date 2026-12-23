//! Local files for viewers and OLE. Only a completed, marked copy may leave here.
use super::*;
use std::fs;
use std::sync::atomic::AtomicBool;

pub(crate) fn automatic(size: Option<u64>) -> bool {
    size.is_some_and(|n| n <= crate::archive_view::PREVIEW_EXTRACT_MAX)
}

fn names_ok(files: &[CloudPath]) -> bool {
    let mut seen = HashSet::new();
    !files.is_empty() && files.iter().all(|file| {
        let name = file.name();
        let key = name.to_uppercase();
        let stem = key.split('.').next().unwrap_or("").trim_end();
        !file.path().is_empty() && rf_win::sftp::local_name_ok(name)
            && !matches!(stem, "CONIN$" | "CONOUT$" | "COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³")
            && seen.insert(key)
    })
}

fn primary() -> Option<PathBuf> {
    Some(crate::hyperdrive::data_dir()?.join("temporary"))
}

fn fallback() -> PathBuf {
    std::env::temp_dir().join("rustyfiles-cloud")
}

fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path).ok().and_then(|m| local_info(m).ok()).is_some_and(|m| m.dir)
}

fn owned(name: &str) -> bool {
    name.strip_prefix("rf-").is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn clean() {
    for root in primary().into_iter().chain([fallback()]) {
        if !directory(&root) { continue; }
        let Ok(items) = fs::read_dir(root) else { continue };
        for item in items.flatten() {
            if !item.file_name().to_str().is_some_and(owned) || !directory(&item.path()) { continue; }
            // A download can have the original's date. Age the directory instead.
            let age = item.metadata().and_then(|m| m.created()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|d| d >= Duration::from_secs(2 * 86400)) {
                let _ = fs::remove_dir_all(item.path());
            }
        }
    }
}

pub(crate) struct Copies {
    dir: PathBuf,
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    keep: bool,
}

impl Copies {
    fn new(root: PathBuf) -> Result<Self> {
        let id = super::edit::random_id().ok_or_else(unsafe_path)?;
        let dir = root.join(format!("rf-{id:032x}"));
        Endpoint::parse(&dir)?;
        fs::create_dir_all(&root)?;
        if !directory(&root) { return Err(unsafe_path()); }
        fs::create_dir(&dir)?;
        Ok(Self { dir, paths: Vec::new(), bytes: 0, keep: false })
    }

    // A viewer or drop target can read the path long after its caller returns.
    pub fn retain(&mut self) {
        self.keep = true;
    }

    fn mark(&self) -> bool {
        self.paths.iter().all(|p| rf_win::fileinfo::mark_downloaded(p, "").is_ok() && rf_win::fileinfo::zone_blocked(p))
    }

    fn relocate(&self, cancel: &AtomicBool) -> Result<Option<Self>> {
        use std::io::{Read, Write};
        let mut other = Self::new(fallback())?;
        let mut buf = vec![0; 256 * 1024];
        for path in &self.paths {
            let dest = other.dir.join(path.file_name().ok_or_else(unsafe_path)?);
            let mut from = fs::File::open(path)?;
            let mut to = fs::File::create_new(&dest)?;
            loop {
                if cancel.load(Ordering::Relaxed) { return Ok(None); }
                let n = from.read(&mut buf)?;
                if n == 0 { break; }
                to.write_all(&buf[..n])?;
            }
            if from.metadata()?.len() != to.metadata()?.len() { return Err(unsafe_path()); }
            other.paths.push(dest);
        }
        other.bytes = self.bytes;
        if !other.mark() { return Err(unsafe_path()); }
        Ok(Some(other))
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        if self.keep { return; }
        // Selection changes and stale responses can drop the last owner on GPUI.
        let dir = std::mem::take(&mut self.dir);
        let _ = std::thread::Builder::new().name("hyperdrive-clean".into()).spawn(move || {
            if directory(&dir) { let _ = fs::remove_dir_all(dir); }
        });
    }
}

fn verified(info: Option<Info>, expected: Option<u64>) -> bool {
    info.is_some_and(|m| !m.dir && m.size.is_some() && (expected.is_none() || expected == m.size))
}

pub(crate) fn download(
    generation: u64, files: Vec<CloudPath>, auto: bool, tracker: &Tracker,
) -> Result<Option<Copies>> {
    if !names_ok(&files) { return Err(unsafe_path()); }
    let stopped = || tracker.cancel.load(Ordering::Relaxed);
    if stopped() { return Ok(None); }
    let mut copies = Copies::new(primary().ok_or_else(unsafe_path)?)?;
    let dest = Endpoint::Local(copies.dir.clone());
    let sources: Vec<_> = files.into_iter().map(Endpoint::Cloud).collect();
    let session = Session::open(generation, &sources, &dest)?;
    let count = sources.len() as u32;
    for (i, src) in sources.into_iter().enumerate() {
        if stopped() { return Ok(None); }
        let name = src.name()?;
        let dst = dest.child(name)?;
        let _reservation = Active::reserve(&src, &dst, false)?;
        tracker.bytes.set(0, 0);
        (tracker.on_progress)(count, i as u32, Some(name.to_owned()));
        let info = session.inspect(&src)?.filter(|m| !m.dir).ok_or_else(|| message(CloudError::Missing))?;
        if stopped() { return Ok(None); }
        if auto && !automatic(info.size) {
            bail!("{}", t!("Dosya boyutu değişti veya okunamadı. Önizlemek için dosyayı indirin."));
        }
        if session.inspect(&dst)?.is_some() { return Err(unsafe_path()); }
        let job = Job { src, dst, dir: false, size: info.size, replace: false, kind: Transfer::Copy };
        if !session.submit(Request::Submit(&job), tracker, |stats| {
            let (d, t) = progress(0, stats, Some(0)).unwrap_or_default();
            tracker.bytes.set(d, t);
            (tracker.on_progress)(count, i as u32, None);
        })? || stopped() { return Ok(None); }
        let local = session.inspect(&job.dst)?;
        ensure!(verified(local, info.size), "{}", t!("hyperdrive indirilen dosyayı doğrulayamadı."));
        copies.bytes = copies.bytes.saturating_add(local.and_then(|m| m.size).unwrap_or(0));
        copies.paths.push(job.dst.address());
        (tracker.on_progress)(count, i as u32 + 1, None);
    }
    if stopped() { return Ok(None); }
    if !copies.mark() {
        let Some(other) = copies.relocate(&tracker.cancel).map_err(|_| anyhow!(t!("Windows İnternet bölgesi işareti iki geçici klasöre de yazılamadı. hyperdrive dosyayı paylaşmadı.")))? else { return Ok(None) };
        copies = other;
    }
    current(generation).map_err(message)?;
    Ok((!stopped()).then_some(copies))
}

// Only user requests get a Status Center card. A background preview has its own cancel flag.
pub(crate) fn tracked(
    generation: u64, files: Vec<CloudPath>, cx: &mut gpui::App,
    done: impl FnOnce(Option<Copies>, &mut gpui::App) + 'static,
) -> Option<Arc<AtomicBool>> {
    use crate::status_center;
    let what = if files.len() == 1 { files[0].name().to_owned() } else { crate::i18n::items(files.len()) };
    let title = format!("hyperdrive · {} — {what}", t!("İndiriliyor"));
    let (tx, rx) = std::sync::mpsc::channel::<(Copies, Arc<AtomicBool>)>();
    let id = status_center::start_with_id(cx, title, move |tracker| {
        let Some(copies) = download(generation, files, false, &tracker)? else { return Ok(false) };
        Ok(tx.send((copies, tracker.cancel.clone())).is_ok())
    }, Some(Box::new(move |ok, cx| {
        let result = rx.try_recv().ok().filter(|(_, stop)| ok && !stop.load(Ordering::Relaxed)
            && super::generation() == Some(generation)).map(|(copies, _)| copies);
        done(result, cx);
    })));
    status_center::mark_cloud(cx, id);
    status_center::cloud_cancel(cx, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_requires_a_known_size_within_the_limit() {
        assert!(automatic(Some(0)));
        assert!(automatic(Some(64 << 20)));
        assert!(!automatic(Some((64 << 20) + 1)));
        assert!(!automatic(None));
    }

    #[test]
    fn no_devices_streams_or_ambiguous_files_in_a_drag() {
        let root = CloudPath::root("work").unwrap();
        let leaf = |s| root.child(s).unwrap();
        assert!(names_ok(&[leaf("İzmir.png"), leaf("a.txt")]));
        assert!(!names_ok(&[leaf("A.txt"), leaf("a.TXT")]));
        for name in ["CON", "COM¹.txt", "lpt2", "x:y", "a.", "a ", "CONOUT$.log"] {
            assert!(!names_ok(&[leaf(name)]));
        }
    }

    #[test]
    fn a_successful_job_alone_is_insufficient() {
        let file = Info { dir: false, size: Some(3), time: None };
        assert!(verified(Some(file), None));
        assert!(verified(Some(file), Some(3)));
        assert!(!verified(Some(file), Some(4)));
        assert!(!verified(Some(Info { dir: true, ..file }), None));
        assert!(!verified(None, None));
    }

    #[test]
    fn cleanup_only_recognizes_our_random_directory_names() {
        assert!(owned("rf-0123456789abcdef0123456789abcdef"));
        for name in ["rf-", "temporary", "rf-0123456789abcdef0123456789abcdeg", "rf-0123456789abcdef0123456789abcdef.bak"] {
            assert!(!owned(name));
        }
    }
}
