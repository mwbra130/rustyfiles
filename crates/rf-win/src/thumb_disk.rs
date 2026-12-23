//! rustyfiles' own thumbnail files on disk, under the app's data folder (`thumbcache`).
//!
//! WHY: the picture cache in the app (`image_cache`) lives in memory only, so every start, and every folder that has been scrolled
//! out of that cache, made each thumbnail again: the shell's decode of a whole photo, a video frame, a document page. A file of
//! 13 KB read back costs 0.18 ms (measured with `thumb_probe`, 256 px, JPEG q85; storing it 0.7 ms).
//!
//! WHAT IS KEPT: the finished picture of a thumbnail request (after it was made to fit), a JPEG (q85) when it has no
//! transparency and a QOI file when it has, a file's own icon (a shortcut's, a program's: see rf-win's `make_or_read`, which
//! makes such an icon again once it was served from here), and a folder's own picture under its own kind (issue 1342: the shell
//! caches pictures of files only). Plain file-type icons are not kept (they cost nothing to make), nor a picture that was made
//! in under `MIN_COST`.
//!
//! WHY IT IS NEVER STALE: the name of a file is a hash of the file's full path (lower case), its size, its last-write time, the
//! size asked for, the fit and the kind of request; the same text is written into the cache file and compared when it is read,
//! so even a hash collision is a miss. A file that changed has another key and is made again.
//!
//! SAFE TO SHARE: several windows and processes read and write at once. A file is written under a temporary name and renamed,
//! so a reader sees all of a file or none of it. A file that does not parse, has the wrong checksum, or belongs to another key
//! is a miss and is deleted. Everything that can go wrong in here (a full disk, a locked file, a panic in a decoder) ends in
//! "no picture from the cache": the caller makes the picture the old way.
//!
//! SIZE: when about 1/32 of the limit has been written since the last look (and once per process, at the first write), the
//! folder is walked and the files used least recently (by their last-write time, which a hit renews) are deleted until it
//! is down to 90 % of the limit. The walk is on the thread that wrote, which is a thumbnail worker in background mode.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

use crate::thumbs::Bgra;

/// The default size limit (the app's setting turns it into `configure`'s argument).
pub const DEFAULT_LIMIT_MB: u64 = 512;
/// Pictures bigger than this (the preview pane's, Quick Look's) are not kept: they are rare and large, and the pane has its own lane.
pub const MAX_PX: u32 = 512;
/// A picture made faster than this is not worth a file (the shell served it from its own cache, or it is trivial).
pub const MIN_COST: Duration = Duration::from_millis(2);
/// JPEG quality of an opaque picture (the probe's measure: 13.5 KB at 256 px).
const JPEG_QUALITY: u8 = 85;
/// A hit renews the file's time only when it is older than this, so that reading does not mean writing.
const TOUCH_AFTER: Duration = Duration::from_secs(3600);
/// A folder with more entries than this is not read through for its key (see `folder_facts`): its picture is made the old way
/// instead of the folder being walked on every request.
pub const MAX_FOLDER_ENTRIES: usize = 4096;
/// A temporary file older than this is a crashed writer's.
const TMP_STALE: Duration = Duration::from_secs(3600);
const MAGIC: &[u8; 4] = b"RFTC";
const VERSION: u8 = 1;
const EXT: &str = "rft";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Codec {
    Jpeg = 0,
    Qoi = 1,
}

/// What identifies one cached picture.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Key {
    text: String,
}

impl Key {
    /// From what the picture is made from: a file's size and time, or for a folder the facts of what is in it (`folder_facts`).
    /// `kind` tells the shell's kinds of request apart (one falls back to an icon, one does not).
    pub fn new(path: &Path, size: u64, mtime_ns: u64, px: u32, fit: u32, kind: u8) -> Self {
        let p = path.to_string_lossy().to_lowercase();
        Self { text: format!("{p}\n{size}\n{mtime_ns}\n{px}\n{fit}\n{kind}") }
    }

    /// 128 bits of the text, two FNV-1a passes with different starts (the name of the cache file).
    fn name(&self) -> String {
        let (a, b) = (fnv(self.text.as_bytes(), 0xcbf2_9ce4_8422_2325), fnv(self.text.as_bytes(), 0x8422_2325_cbf2_9ce5));
        format!("{a:016x}{b:016x}")
    }
}

fn fnv(bytes: &[u8], start: u64) -> u64 {
    bytes.iter().fold(start, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// A cache folder with its limit.
pub struct Store {
    dir: PathBuf,
    limit: AtomicU64,
    written_since_trim: AtomicU64,
    trimmed_once: AtomicBool,
    trimming: AtomicBool,
    /// What the last walk found (files, bytes), for the settings page.
    last_files: AtomicU64,
    last_bytes: AtomicU64,
}

impl Store {
    pub fn new(dir: PathBuf, limit_bytes: u64) -> Self {
        Self {
            dir,
            limit: AtomicU64::new(limit_bytes),
            written_since_trim: AtomicU64::new(0),
            trimmed_once: AtomicBool::new(false),
            trimming: AtomicBool::new(false),
            last_files: AtomicU64::new(0),
            last_bytes: AtomicU64::new(0),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file_of(&self, key: &Key) -> PathBuf {
        let n = key.name();
        self.dir.join(&n[..2]).join(format!("{n}.{EXT}"))
    }

    /// The picture for `key`, or `None` (a miss: nothing there, or a file that was no good, which is deleted).
    pub fn get(&self, key: &Key) -> Option<Bgra> {
        let path = self.file_of(key);
        let mut f = fs::File::open(&path).ok()?;
        let mut bytes = Vec::new();
        let age = f.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
        if f.read_to_end(&mut bytes).is_err() {
            return None;
        }
        drop(f);
        match decode(&bytes, key) {
            Some(b) => {
                if age.is_some_and(|a| a > TOUCH_AFTER) {
                    // (the last use, for eviction; another process may have it open: then it is renewed next time)
                    if let Ok(f) = fs::OpenOptions::new().write(true).open(&path) {
                        let _ = f.set_modified(SystemTime::now());
                    }
                }
                Some(b)
            }
            None => {
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    /// Writes the picture for `key`. `true` when a file was made.
    pub fn put(&self, key: &Key, b: &Bgra) -> bool {
        let Some(bytes) = encode(b, key) else { return false };
        let path = self.file_of(key);
        let Some(parent) = path.parent() else { return false };
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let tmp = parent.join(format!("{}.{}.{}.tmp", key.name(), std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        if fs::write(&tmp, &bytes).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        let written = self.written_since_trim.fetch_add(bytes.len() as u64, Ordering::Relaxed) + bytes.len() as u64;
        let limit = self.limit.load(Ordering::Relaxed);
        if !self.trimmed_once.load(Ordering::Relaxed) || written >= (limit / 32).max(4 << 20) {
            self.trim();
        }
        true
    }

    /// Every cache file with its size and last-write time (and the stale temporary files, deleted on the way).
    fn walk(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let mut out = Vec::new();
        let Ok(top) = fs::read_dir(&self.dir) else { return out };
        for sub in top.flatten() {
            let Ok(files) = fs::read_dir(sub.path()) else { continue };
            for f in files.flatten() {
                let Ok(m) = f.metadata() else { continue };
                if !m.is_file() {
                    continue;
                }
                let modified = m.modified().unwrap_or(UNIX_EPOCH);
                let p = f.path();
                match p.extension().and_then(|e| e.to_str()) {
                    Some(EXT) => out.push((p, m.len(), modified)),
                    Some("tmp") => {
                        if modified.elapsed().is_ok_and(|a| a > TMP_STALE) {
                            let _ = fs::remove_file(&p);
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Looks at the folder and deletes the files used least recently until it is within 90 % of the limit. One walk at a time in
    /// this process; another process doing the same at once only means a file is deleted twice (the second delete finds nothing).
    pub fn trim(&self) {
        if self.trimming.swap(true, Ordering::AcqRel) {
            return;
        }
        let entries = self.walk();
        let limit = self.limit.load(Ordering::Relaxed);
        let victims = eviction_victims(&entries, limit);
        let mut left_files = entries.len() as u64;
        let mut left_bytes: u64 = entries.iter().map(|e| e.1).sum();
        let sizes: std::collections::HashMap<&PathBuf, u64> = entries.iter().map(|e| (&e.0, e.1)).collect();
        for v in victims {
            if fs::remove_file(&v).is_ok() || !v.exists() {
                left_files -= 1;
                left_bytes = left_bytes.saturating_sub(sizes.get(&v).copied().unwrap_or(0));
            }
        }
        self.last_files.store(left_files, Ordering::Relaxed);
        self.last_bytes.store(left_bytes, Ordering::Relaxed);
        self.written_since_trim.store(0, Ordering::Relaxed);
        self.trimmed_once.store(true, Ordering::Relaxed);
        self.trimming.store(false, Ordering::Release);
    }

    /// Walks the folder and remembers what is in it (files, bytes).
    pub fn measure(&self) -> (u64, u64) {
        let entries = self.walk();
        let r = (entries.len() as u64, entries.iter().map(|e| e.1).sum());
        self.last_files.store(r.0, Ordering::Relaxed);
        self.last_bytes.store(r.1, Ordering::Relaxed);
        r
    }

    /// What the last walk found, without walking.
    pub fn known(&self) -> (u64, u64) {
        (self.last_files.load(Ordering::Relaxed), self.last_bytes.load(Ordering::Relaxed))
    }

    /// Deletes every cache file. Returns (files, bytes) that went. A file another process has open stays and goes next time.
    pub fn clear(&self) -> (u64, u64) {
        let entries = self.walk();
        let (mut files, mut bytes) = (0, 0);
        for (p, len, _) in entries {
            if fs::remove_file(&p).is_ok() {
                files += 1;
                bytes += len;
            }
        }
        // (the empty folders of the 256 shards go too; one that is not empty is kept by the system)
        if let Ok(top) = fs::read_dir(&self.dir) {
            for sub in top.flatten() {
                let _ = fs::remove_dir(sub.path());
            }
        }
        self.measure();
        (files, bytes)
    }
}

/// Which files to delete: oldest last-write time first, until what is left is within 90 % of `limit`. Nothing within the limit.
pub fn eviction_victims(entries: &[(PathBuf, u64, SystemTime)], limit: u64) -> Vec<PathBuf> {
    let total: u64 = entries.iter().map(|e| e.1).sum();
    if total <= limit {
        return Vec::new();
    }
    let target = limit / 10 * 9;
    let mut order: Vec<&(PathBuf, u64, SystemTime)> = entries.iter().collect();
    order.sort_by_key(|e| e.2);
    let mut left = total;
    let mut out = Vec::new();
    for e in order {
        if left <= target {
            break;
        }
        left -= e.1.min(left);
        out.push(e.0.clone());
    }
    out
}

fn put_u32(v: &mut Vec<u8>, n: u32) {
    v.extend_from_slice(&n.to_le_bytes());
}

/// The file's bytes: magic, version, codec, width, height, key text, the encoded picture, a checksum of all before it.
fn encode(b: &Bgra, key: &Key) -> Option<Vec<u8>> {
    use image::ExtendedColorType;
    use image::ImageEncoder;
    if b.width == 0 || b.height == 0 || b.data.len() != b.width as usize * b.height as usize * 4 {
        return None;
    }
    let opaque = b.data.chunks_exact(4).all(|p| p[3] == 255);
    let mut payload = Vec::with_capacity(16 * 1024);
    let codec = if opaque {
        let rgb: Vec<u8> = b.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut payload, JPEG_QUALITY).write_image(&rgb, b.width, b.height, ExtendedColorType::Rgb8).ok()?;
        Codec::Jpeg
    } else {
        let rgba: Vec<u8> = b.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
        image::codecs::qoi::QoiEncoder::new(&mut payload).write_image(&rgba, b.width, b.height, ExtendedColorType::Rgba8).ok()?;
        Codec::Qoi
    };
    let mut v = Vec::with_capacity(payload.len() + key.text.len() + 40);
    v.extend_from_slice(MAGIC);
    v.push(VERSION);
    v.push(codec as u8);
    put_u32(&mut v, b.width);
    put_u32(&mut v, b.height);
    put_u32(&mut v, key.text.len() as u32);
    v.extend_from_slice(key.text.as_bytes());
    put_u32(&mut v, payload.len() as u32);
    v.extend_from_slice(&payload);
    let sum = fnv(&v, 0xcbf2_9ce4_8422_2325);
    v.extend_from_slice(&sum.to_le_bytes());
    Some(v)
}

/// The picture in a file's bytes, if the bytes are whole, are for `key`, and decode to the size they say.
fn decode(bytes: &[u8], key: &Key) -> Option<Bgra> {
    if bytes.len() < 26 || &bytes[..4] != MAGIC || bytes[4] != VERSION {
        return None;
    }
    let (body, sum) = bytes.split_at(bytes.len() - 8);
    if fnv(body, 0xcbf2_9ce4_8422_2325).to_le_bytes() != sum {
        return None;
    }
    let codec = match bytes[5] {
        0 => Codec::Jpeg,
        1 => Codec::Qoi,
        _ => return None,
    };
    let u32_at = |at: usize| body.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let (w, h, klen) = (u32_at(6)?, u32_at(10)?, u32_at(14)? as usize);
    let kend = 18usize.checked_add(klen)?;
    if body.get(18..kend)? != key.text.as_bytes() {
        return None;
    }
    let plen = u32_at(kend)? as usize;
    let payload = body.get(kend + 4..kend + 4 + plen)?;
    if kend + 4 + plen != body.len() {
        return None;
    }
    let format = if codec == Codec::Jpeg { image::ImageFormat::Jpeg } else { image::ImageFormat::Qoi };
    let img = image::load_from_memory_with_format(payload, format).ok()?;
    // QOI already decodes to RGBA; take its pixels instead of allocating a second copy.
    // For other formats into_rgba8 makes exactly the same conversion as to_rgba8.
    let rgba = img.into_rgba8();
    if rgba.width() != w || rgba.height() != h {
        return None;
    }
    let mut data = rgba.into_raw();
    for p in data.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    Some(Bgra { width: w, height: h, data })
}

// ------------------------------------------------------------- the process's one store

static STORE: RwLock<Option<Arc<Store>>> = RwLock::new(None);

/// Called by the app when it starts and whenever the settings change: where the files live, whether the cache is on, its limit.
/// The same folder keeps its `Store` (its counters), only the limit is updated.
pub fn configure(dir: Option<PathBuf>, enabled: bool, limit_mb: u64) {
    let want = if enabled { dir } else { None };
    let limit = limit_mb.saturating_mul(1024 * 1024);
    let mut s = STORE.write();
    match (&*s, want) {
        (Some(cur), Some(d)) if cur.dir == d => cur.limit.store(limit, Ordering::Relaxed),
        (_, Some(d)) => *s = Some(Arc::new(Store::new(d, limit))),
        (_, None) => *s = None,
    }
}

/// The store, when the cache is on.
pub fn store() -> Option<Arc<Store>> {
    STORE.read().clone()
}

/// What the settings page shows: (files, bytes) as last measured, without touching the disk; a walk is started on a thread
/// at most every few seconds so that the number follows.
pub fn usage() -> Option<(u64, u64)> {
    static LAST: OnceLock<parking_lot::Mutex<Option<std::time::Instant>>> = OnceLock::new();
    let s = store()?;
    let gate = LAST.get_or_init(|| parking_lot::Mutex::new(None));
    let mut g = gate.lock();
    if g.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
        *g = Some(std::time::Instant::now());
        let s2 = s.clone();
        std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s2.measure()));
        });
    }
    Some(s.known())
}

/// Deletes the cache files, on a thread of its own (there can be tens of thousands). Works even while the cache is switched off,
/// when `dir` is given.
pub fn clear_async(dir: Option<PathBuf>) {
    let store = store().or_else(|| dir.map(|d| Arc::new(Store::new(d, 0))));
    let Some(s) = store else { return };
    s.last_files.store(0, Ordering::Relaxed);
    s.last_bytes.store(0, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("rf-thumb-disk-clear".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.clear()));
        })
        .ok();
}

/// A request's place in the cache, or `None` when it is not for the cache (off, an icon, too big, something that is neither a
/// file nor a folder, a path that cannot be asked about, a folder whose entries cannot all be read, a folder with more than
/// `MAX_FOLDER_ENTRIES` entries). `kind` distinguishes thumbnails with and without an icon fallback, per-file icons and folder
/// pictures (see `thumbs::make_or_read`). The shell caches pictures of files only, so a folder of albums was drawn again on
/// every visit, 43 ms a tile (issue 1342).
pub fn key_for(path: &Path, px: u32, fit: u32, kind: u8) -> Option<(Arc<Store>, Key)> {
    if px > MAX_PX || fit > MAX_PX {
        return None;
    }
    let store = store()?;
    let m = fs::metadata(path).ok()?;
    if !m.is_file() && !m.is_dir() {
        return None;
    }
    if m.is_dir() {
        // A folder's picture is the folder drawn with its first pictures in it, so it follows what is in the folder and not the
        // folder itself. A directory keeps its own mtime and its length (0) when a file inside it is rewritten in place, so a
        // cover saved over the old one would keep the old picture for good (issue 1342). What the entries hold and their newest
        // time are what is taken instead.
        let (bytes, newest) = folder_facts(path)?;
        return Some((store, Key::new(path, bytes, newest, px, fit, kind)));
    }
    let mtime = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((store, Key::new(path, m.len(), mtime.as_nanos().min(u64::MAX as u128) as u64, px, fit, kind)))
}

/// What a folder's own picture is drawn from: the bytes its entries hold, and the newest time among them and the folder.
///
/// The folder's own time is in it because a file added, removed or renamed moves that and the folder's own length never does.
/// Reading the entries is capped at `MAX_FOLDER_ENTRIES` (and at the scan's start): `key_for` runs for every request, so a
/// folder of tens of thousands would otherwise be walked for every tile. A folder past the cap keeps no picture (`None`)
/// rather than a partial key, which would be a different key for the same folder as its enumeration order moved. `None` too
/// when the folder or one of its entries cannot be read.
fn folder_facts(dir: &Path) -> Option<(u64, u64)> {
    let mut bytes = 0u64;
    let mut newest = fs::metadata(dir).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos().min(u64::MAX as u128) as u64;
    if let Some(facts) = listed_without_access_stamp(dir, newest) {
        return facts;
    }
    let mut entries = 0usize;
    for e in fs::read_dir(dir).ok()? {
        let Ok(e) = e else { return None };
        entries += 1;
        if entries > MAX_FOLDER_ENTRIES {
            return None;
        }
        if let Ok(m) = e.metadata() {
            bytes += m.len();
            if let Ok(t) = m.modified()
                && let Ok(t) = t.duration_since(UNIX_EPOCH)
            {
                newest = newest.max(t.as_nanos().min(u64::MAX as u128) as u64);
            }
        }
    }
    Some((bytes, newest))
}

/// `folder_facts` read through a handle of the folder whose Last Access time is held (issue 3297): a folder listed in the file
/// list or pinned in the sidebar had its Last Access set to now, because its picture's key reads its entries and Windows stamps a
/// folder whose entries are read. `SetFileTime` with 0xFFFFFFFF keeps reads through that handle from stamping it, so the entries
/// are read through the same handle (`FileIdExtdDirectoryInfo`, as `fastcopy::listed_ids`). `None` when the folder can't be read
/// this way (no right to hold the time, as on a read-only share; a file system without the class): `folder_facts` then reads it
/// as before. `Some(None)` is `folder_facts`' own `None`.
fn listed_without_access_stamp(dir: &Path, mut newest: u64) -> Option<Option<(u64, u64)>> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, FILETIME, HANDLE};
    use windows::Win32::Storage::FileSystem::{FILE_ID_EXTD_DIR_INFO, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, GetFileInformationByHandleEx, SetFileTime};
    const FILE_LIST_DIRECTORY: u32 = 1;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // 100 ns ticks from 1601 to 1970
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let f = fs::OpenOptions::new().access_mode(FILE_LIST_DIRECTORY | FILE_WRITE_ATTRIBUTES).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir).ok()?;
    let h = HANDLE(f.as_raw_handle());
    let hold = FILETIME { dwLowDateTime: u32::MAX, dwHighDateTime: u32::MAX };
    unsafe { SetFileTime(h, None, Some(&hold), None) }.ok()?;
    let mut bytes = 0u64;
    let mut entries = 0usize;
    // u64 elements: the records hold 8-byte fields
    let mut buf = vec![0u64; 8 * 1024];
    let mut class = FileIdExtdDirectoryRestartInfo;
    loop {
        if let Err(e) = unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32) } {
            if class == FileIdExtdDirectoryInfo && e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                return Some(Some((bytes, newest)));
            }
            // (on the first call: the class is not offered here, so the folder is read the old way)
            return (class == FileIdExtdDirectoryInfo).then_some(None);
        }
        class = FileIdExtdDirectoryInfo;
        let base = buf.as_ptr().cast::<u8>();
        let mut off = 0;
        loop {
            let e = unsafe { &*base.add(off).cast::<FILE_ID_EXTD_DIR_INFO>() };
            let name = unsafe { std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2) };
            // ("." and ".." are listed here; `read_dir` leaves them out, and the key must not change with the way it was read)
            if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                entries += 1;
                if entries > MAX_FOLDER_ENTRIES {
                    return Some(None);
                }
                bytes += e.EndOfFile.max(0) as u64;
                if e.LastWriteTime >= UNIX_EPOCH_TICKS {
                    newest = newest.max(((e.LastWriteTime - UNIX_EPOCH_TICKS) as u64).saturating_mul(100));
                }
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            off += e.NextEntryOffset as usize;
        }
    }
}

/// `get` that cannot take its caller down.
pub fn get_safe(store: &Store, key: &Key) -> Option<Bgra> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.get(key))).ok().flatten()
}

/// `put` that cannot take its caller down.
pub fn put_safe(store: &Store, key: &Key, b: &Bgra) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.put(key, b)));
}

/// How many pictures may wait for `put_later`'s thread. When it is that far behind, a worker writes its picture itself.
const WRITE_QUEUE: usize = 64;

/// `put_safe` on a thread of its own: a write takes 5 to 20 ms, and the worker goes on to the next picture at once.
pub fn put_later(store: Arc<Store>, key: Key, b: Arc<Bgra>) {
    type Job = (Arc<Store>, Key, Arc<Bgra>);
    static QUEUE: OnceLock<Option<crossbeam_channel::Sender<Job>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::bounded::<Job>(WRITE_QUEUE);
        std::thread::Builder::new()
            .name("rf-thumb-write".into())
            .spawn(move || {
                // (lowest CPU and I/O priority, as the thumbnail workers)
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
                }
                for (store, key, b) in rx {
                    put_safe(&store, &key, &b);
                }
            })
            .ok()
            .map(|_| tx)
    });
    let (store, key, b) = match queue {
        Some(tx) => match tx.try_send((store, key, b)) {
            Ok(()) => return,
            Err(full_or_gone) => full_or_gone.into_inner(),
        },
        None => (store, key, b),
    };
    put_safe(&store, &key, &b);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-thumb-disk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A picture with a gradient and some noise, `w` x `h`, opaque or with a transparent half.
    fn picture(w: u32, h: u32, alpha: bool) -> Bgra {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let a = if alpha && x > w / 2 { 100 } else { 255 };
                data.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, ((x ^ y) & 255) as u8, a]);
            }
        }
        Bgra { width: w, height: h, data }
    }

    fn key(n: u64) -> Key {
        Key::new(Path::new(r"C:\Pictures\A.jpg"), 1000, n, 256, 0, 1)
    }

    #[test]
    fn a_changed_file_has_another_key() {
        let base = key(1);
        assert_eq!(base.name(), key(1).name());
        assert_ne!(base.name(), key(2).name(), "last-write time");
        assert_ne!(base.name(), Key::new(Path::new(r"C:\Pictures\A.jpg"), 1001, 1, 256, 0, 1).name(), "size");
        assert_ne!(base.name(), Key::new(Path::new(r"C:\Pictures\A.jpg"), 1000, 1, 128, 0, 1).name(), "thumbnail size");
        assert_ne!(base.name(), Key::new(Path::new(r"C:\Pictures\A.jpg"), 1000, 1, 256, 96, 1).name(), "fit");
        assert_ne!(base.name(), Key::new(Path::new(r"C:\Pictures\A.jpg"), 1000, 1, 256, 0, 2).name(), "kind");
        assert_ne!(base.name(), Key::new(Path::new(r"C:\Pictures\B.jpg"), 1000, 1, 256, 0, 1).name(), "path");
        // (Windows paths do not care for case)
        assert_eq!(base.name(), Key::new(Path::new(r"c:\pictures\a.JPG"), 1000, 1, 256, 0, 1).name());
    }

    #[test]
    fn an_opaque_picture_comes_back_as_a_jpeg_and_one_with_alpha_exactly() {
        let dir = temp("roundtrip");
        let s = Store::new(dir.clone(), 1 << 30);
        let opaque = picture(96, 64, false);
        assert!(s.put(&key(1), &opaque));
        let back = s.get(&key(1)).expect("hit");
        assert_eq!((back.width, back.height), (96, 64));
        assert!(back.data.chunks_exact(4).all(|p| p[3] == 255));
        // JPEG is lossy: close, not equal
        let worst = back.data.iter().zip(&opaque.data).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
        assert!(worst < 70, "worst channel error {worst}");

        let alpha = picture(40, 30, true);
        assert!(s.put(&key(2), &alpha));
        let back = s.get(&key(2)).expect("hit");
        assert_eq!(back.data, alpha.data, "QOI is lossless");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_miss_is_a_miss_and_the_wrong_key_does_not_read_another_files_picture() {
        let dir = temp("miss");
        let s = Store::new(dir.clone(), 1 << 30);
        assert!(s.get(&key(1)).is_none());
        assert!(s.put(&key(1), &picture(16, 16, false)));
        // a file under key 1's name that holds key 2's text (a hash collision, a copied file) is a miss, and goes
        let wrong = encode(&picture(16, 16, false), &key(2)).unwrap();
        fs::write(s.file_of(&key(1)), wrong).unwrap();
        assert!(s.get(&key(1)).is_none());
        assert!(!s.file_of(&key(1)).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_or_half_written_file_is_a_miss_and_is_deleted() {
        let dir = temp("corrupt");
        let s = Store::new(dir.clone(), 1 << 30);
        for (n, damage) in [(1u64, "cut"), (2, "flip"), (3, "garbage"), (4, "empty")] {
            assert!(s.put(&key(n), &picture(64, 64, n % 2 == 0)));
            let p = s.file_of(&key(n));
            let mut bytes = fs::read(&p).unwrap();
            match damage {
                "cut" => bytes.truncate(bytes.len() / 2),
                "flip" => {
                    let at = bytes.len() / 2;
                    bytes[at] ^= 0x55;
                }
                "garbage" => bytes = b"not a thumbnail at all, but long enough to pass the length check".to_vec(),
                _ => bytes.clear(),
            }
            fs::write(&p, bytes).unwrap();
            assert!(s.get(&key(n)).is_none(), "{damage}");
            assert!(!p.exists(), "{damage}: the file was not deleted");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_oldest_files_go_first_and_nothing_goes_within_the_limit() {
        let t = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        let e = |n: &str, len: u64, at: u64| (PathBuf::from(n), len, t(at));
        let entries = vec![e("c", 100, 30), e("a", 100, 10), e("d", 100, 40), e("b", 100, 20)];
        assert!(eviction_victims(&entries, 400).is_empty());
        // 400 bytes, limit 300: down to 270 means two files go (200 left), oldest first
        assert_eq!(eviction_victims(&entries, 300), vec![PathBuf::from("a"), PathBuf::from("b")]);
        // limit 1000 but a hit renewed nothing: untouched
        assert!(eviction_victims(&entries, 1000).is_empty());
    }

    #[test]
    fn trim_deletes_the_least_recently_used_files_and_keeps_the_newest() {
        let dir = temp("trim");
        // each file is a few hundred bytes; a limit of 1 MB would keep all, so give the store a tiny one
        let s = Store::new(dir.clone(), 1 << 30);
        for n in 1..=6u64 {
            assert!(s.put(&key(n), &picture(32, 32, true)));
            let f = fs::OpenOptions::new().write(true).open(s.file_of(&key(n))).unwrap();
            f.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000 + n * 100)).unwrap();
        }
        let (files, bytes) = s.measure();
        assert_eq!(files, 6);
        // a limit that holds about three of them
        s.limit.store(bytes / 2, Ordering::Relaxed);
        s.trim();
        let (left, _) = s.measure();
        assert!((1..6).contains(&left), "{left} left");
        assert!(s.file_of(&key(6)).exists(), "the newest stays");
        assert!(!s.file_of(&key(1)).exists(), "the oldest goes");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clear_deletes_the_files_and_a_stale_temporary_file_is_swept() {
        let dir = temp("clear");
        let s = Store::new(dir.clone(), 1 << 30);
        for n in 1..=3u64 {
            assert!(s.put(&key(n), &picture(32, 32, false)));
        }
        let shard = s.file_of(&key(1)).parent().unwrap().to_path_buf();
        let tmp = shard.join("deadbeef.1.1.tmp");
        fs::write(&tmp, b"half").unwrap();
        fs::OpenOptions::new().write(true).open(&tmp).unwrap().set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
        s.measure();
        assert!(!tmp.exists(), "a crashed writer's file is deleted by a walk");
        let (files, bytes) = s.clear();
        assert_eq!(files, 3);
        assert!(bytes > 0);
        assert_eq!(s.measure().0, 0);
        assert!(s.get(&key(1)).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picture_put_later_is_written_by_its_own_thread() {
        let dir = temp("later");
        let s = Arc::new(Store::new(dir.clone(), 1 << 30));
        put_later(s.clone(), key(7), Arc::new(picture(48, 32, false)));
        let started = std::time::Instant::now();
        while s.get(&key(7)).is_none() {
            assert!(started.elapsed() < Duration::from_secs(10), "never written");
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_key_for_a_real_file_follows_its_size_and_time() {
        let dir = temp("realfile");
        configure(Some(dir.join("cache")), true, 64);
        let f = dir.join("pic.bin");
        fs::write(&f, b"one").unwrap();
        let (_, k1) = key_for(&f, 256, 0, 1).expect("a file in a folder");
        fs::write(&f, b"three").unwrap();
        let (_, k2) = key_for(&f, 256, 0, 1).unwrap();
        assert_ne!(k1.name(), k2.name(), "a changed file is never shown stale");
        // a folder's own picture is kept as well, under its own kind (issue 1342)
        let (_, d1) = key_for(&dir, 256, 0, 3).expect("a folder's picture");
        assert_ne!(d1.name(), k1.name(), "a folder and a file are different tiles");
        assert!(key_for(&f, 1024, 0, 1).is_none(), "a big picture is not kept");
        configure(Some(dir.join("cache")), false, 64);
        assert!(key_for(&f, 256, 0, 1).is_none(), "switched off");
        let _ = fs::remove_dir_all(dir);
    }

    /// Issue 1342: a folder's picture is the folder drawn with what is in it, so its key follows its contents. A directory
    /// keeps its own mtime when a file inside it is rewritten in place, which is what a cover saved over the old one is: the
    /// folder kept that old picture for good until the key was taken from the entries.
    #[test]
    fn a_folder_whose_pictures_changed_gets_a_new_key() {
        let dir = temp("folderchanged");
        configure(Some(dir.join("cache")), true, 64);
        let album = dir.join("album");
        fs::create_dir_all(&album).unwrap();
        let cover = album.join("cover.jpg");
        fs::write(&cover, b"old cover").unwrap();
        // The settings are global to the process and another test in this file switches the cache off when it is done, so they
        // are set again for every reading instead of being trusted from the first line.
        let reading = |album: &Path| {
            configure(Some(dir.join("cache")), true, 64);
            key_for(album, 256, 0, 3).expect("a folder's picture")
        };
        let (_, before) = reading(&album);

        // the new cover written into the file that was there: same name, the folder's own time does not move
        let folder_time = fs::metadata(&album).unwrap().modified().unwrap();
        fs::write(&cover, b"new cover, other bytes and a different length").unwrap();
        assert_eq!(fs::metadata(&album).unwrap().modified().unwrap(), folder_time, "a save-over leaves the folder's own time alone");
        let (_, after) = reading(&album);
        assert_ne!(before.name(), after.name(), "a folder whose cover was saved over is never shown stale");

        // a file added or removed, and a folder nobody touched, which is read back as the same tile
        let (_, before) = reading(&album);
        fs::write(album.join("second.jpg"), b"two").unwrap();
        let (_, after) = reading(&album);
        assert_ne!(before.name(), after.name(), "a file added");
        let (_, before) = reading(&album);
        fs::remove_file(album.join("second.jpg")).unwrap();
        let (_, after) = reading(&album);
        assert_ne!(before.name(), after.name(), "a file removed");
        let (_, kept) = reading(&album);
        let (_, again) = reading(&album);
        assert_eq!(kept.name(), again.name(), "a folder nobody touched is the same tile");
        let _ = fs::remove_dir_all(dir);
    }

    /// `folder_facts` is read on every `key_for` call, so a folder of tens of thousands must not be walked for each tile:
    /// past `MAX_FOLDER_ENTRIES` it keeps no picture at all (its picture is made the old way), rather than a key from a
    /// partial read, which need not be the same key twice.
    #[test]
    fn a_folder_with_more_entries_than_the_cap_keeps_no_picture() {
        let dir = temp("folderbig");
        configure(Some(dir.join("cache")), true, 64);
        let album = dir.join("album");
        fs::create_dir_all(&album).unwrap();
        for i in 0..=MAX_FOLDER_ENTRIES {
            fs::write(album.join(format!("f{i}.bin")), b"x").unwrap();
        }
        configure(Some(dir.join("cache")), true, 64);
        assert!(key_for(&album, 256, 0, 3).is_none(), "a folder past the cap is not read through");
        // one entry short of the cap it is kept, and removing the excess brings it back
        fs::remove_file(album.join(format!("f{MAX_FOLDER_ENTRIES}.bin"))).unwrap();
        configure(Some(dir.join("cache")), true, 64);
        assert!(key_for(&album, 256, 0, 3).is_some(), "a folder at the cap is kept");
        let _ = fs::remove_dir_all(dir);
    }

    /// Issue 3297: a folder's picture key is read without setting the folder's Last Access time, and is the same key `read_dir`
    /// gives, so the pictures kept before still match.
    #[test]
    fn a_folder_key_leaves_last_access_alone_and_matches_read_dir() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("folderatime");
        let album = dir.join("album");
        fs::create_dir_all(album.join("inner")).unwrap();
        fs::write(album.join("a.jpg"), vec![0u8; 1234]).unwrap();
        fs::write(album.join("b.jpg"), vec![0u8; 56]).unwrap();
        let ns = |t: std::time::SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
        let own = ns(fs::metadata(&album).unwrap().modified().unwrap());
        let mut want = (0u64, own);
        for e in fs::read_dir(&album).unwrap().flatten() {
            let m = e.metadata().unwrap();
            want.0 += m.len();
            want.1 = want.1.max(ns(m.modified().unwrap()));
        }
        let old = UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
        // (FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS: a folder's times are set through a handle of it)
        let f = fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(&album).unwrap();
        f.set_times(fs::FileTimes::new().set_accessed(old)).unwrap();
        drop(f);
        assert_eq!(listed_without_access_stamp(&album, own), Some(Some(want)), "the same facts as read_dir");
        assert_eq!(fs::metadata(&album).unwrap().accessed().unwrap(), old, "Last Access untouched");
        let _ = fs::remove_dir_all(dir);
    }
}
