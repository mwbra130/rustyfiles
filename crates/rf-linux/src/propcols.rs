//! Details property columns on Linux: image dimensions/EXIF, video & audio duration/dimensions/rate,
//! symlink targets, xattr comments, and POSIX owner/permissions.
//!
//! Uses the same canonical property names (`System.Media.Duration`, `System.Image.Dimensions`, ...)
//! and value units as Windows so settings, sorting, grouping, and the built-in Duration column work
//! identically across platforms without adding any dependencies.

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rf_core::media_duration::MediaProbe;
use rf_core::propcols::{Category, PropCell, PropKind, PropValue, category_of_ext};

pub const COMMENT: &str = "System.Comment";
pub const LINK_TARGET: &str = "System.Link.TargetParsingPath";
pub const RATING: &str = "System.Rating";

pub const DURATION: &str = "System.Media.Duration";
pub const FRAME_WIDTH: &str = "System.Video.FrameWidth";
pub const FRAME_HEIGHT: &str = "System.Video.FrameHeight";
pub const FRAME_RATE: &str = "System.Video.FrameRate";
pub const TOTAL_BITRATE: &str = "System.Video.TotalBitrate";

const AUDIO_BITRATE: &str = "System.Audio.EncodingBitrate";
const AUDIO_SAMPLE_RATE: &str = "System.Audio.SampleRate";
const AUDIO_CHANNELS: &str = "System.Audio.ChannelCount";

const IMG_DIMENSIONS: &str = "System.Image.Dimensions";
const IMG_WIDTH: &str = "System.Image.HorizontalSize";
const IMG_HEIGHT: &str = "System.Image.VerticalSize";
const IMG_BIT_DEPTH: &str = "System.Image.BitDepth";
const PHOTO_DATE_TAKEN: &str = "System.Photo.DateTaken";
const PHOTO_CAMERA_MODEL: &str = "System.Photo.CameraModel";
const PHOTO_CAMERA_MAKE: &str = "System.Photo.CameraManufacturer";

const FILE_OWNER: &str = "System.FileOwner";
const FILE_PERMS: &str = "System.Security.Permissions";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropInfo {
    pub canonical: String,
    pub display: String,
    pub kind: PropKind,
    pub default_width: u16,
    pub multiple: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    Viewable,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFail {
    Timeout,
    Unavailable,
    OnlineOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchEnd {
    Finished,
    Cancelled,
    Stalled,
}

pub const STRIKES: usize = 3;
pub const STALL_PAUSE: Duration = Duration::from_secs(10);

struct Def {
    canonical: &'static str,
    display: &'static str,
    kind: PropKind,
    width: u16,
}

const SCHEMA: &[Def] = &[
    // Pictures
    Def { canonical: IMG_DIMENSIONS, display: "Boyutlar", kind: PropKind::Text, width: 120 },
    Def { canonical: IMG_WIDTH, display: "Genişlik", kind: PropKind::Number, width: 90 },
    Def { canonical: IMG_HEIGHT, display: "Yükseklik", kind: PropKind::Number, width: 90 },
    Def { canonical: IMG_BIT_DEPTH, display: "Bit derinliği", kind: PropKind::Number, width: 90 },
    Def { canonical: PHOTO_DATE_TAKEN, display: "Çekim tarihi", kind: PropKind::DateTime, width: 150 },
    Def { canonical: PHOTO_CAMERA_MODEL, display: "Kamera modeli", kind: PropKind::Text, width: 140 },
    Def { canonical: PHOTO_CAMERA_MAKE, display: "Kamera üreticisi", kind: PropKind::Text, width: 130 },
    // Video & Audio
    Def { canonical: DURATION, display: "Süre", kind: PropKind::Number, width: 100 },
    Def { canonical: FRAME_WIDTH, display: "Kare genişliği", kind: PropKind::Number, width: 100 },
    Def { canonical: FRAME_HEIGHT, display: "Kare yüksekliği", kind: PropKind::Number, width: 100 },
    Def { canonical: FRAME_RATE, display: "Kare hızı", kind: PropKind::Number, width: 100 },
    Def { canonical: TOTAL_BITRATE, display: "Toplam bit hızı", kind: PropKind::Number, width: 110 },
    Def { canonical: AUDIO_BITRATE, display: "Ses bit hızı", kind: PropKind::Number, width: 100 },
    Def { canonical: AUDIO_SAMPLE_RATE, display: "Örnekleme hızı", kind: PropKind::Number, width: 110 },
    Def { canonical: AUDIO_CHANNELS, display: "Kanallar", kind: PropKind::Number, width: 90 },
    // Filesystem / POSIX
    Def { canonical: LINK_TARGET, display: "Bağlantı hedefi", kind: PropKind::Text, width: 220 },
    Def { canonical: COMMENT, display: "Yorumlar", kind: PropKind::Text, width: 180 },
    Def { canonical: FILE_OWNER, display: "Sahip", kind: PropKind::Text, width: 110 },
    Def { canonical: FILE_PERMS, display: "İzinler", kind: PropKind::Text, width: 110 },
];

impl Def {
    fn to_info(&self) -> PropInfo {
        PropInfo {
            canonical: self.canonical.to_string(),
            display: crate::tr::tr(self.display).to_string(),
            kind: self.kind,
            default_width: self.width,
            multiple: false,
        }
    }
}

pub fn list_properties(_which: Listing) -> Vec<PropInfo> {
    SCHEMA.iter().map(Def::to_info).collect()
}

pub fn describe(names: &[Arc<str>]) -> Vec<Option<PropInfo>> {
    names.iter().map(|n| SCHEMA.iter().find(|d| d.canonical == &**n).map(Def::to_info)).collect()
}

pub trait PropSource: Send + Sync {
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail>;
}

pub struct SystemSource;

impl SystemSource {
    pub fn new(_limit: Duration) -> Self {
        Self
    }
    pub fn with_flags(_limit: Duration, _flags: i32) -> Self {
        Self
    }
}

impl PropSource for SystemSource {
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let Ok(lmd) = std::fs::symlink_metadata(path) else {
            return Err(ReadFail::Unavailable);
        };
        let mut cells = vec![PropCell::empty(); names.len()];

        let want_any = |set: &[&str]| names.iter().any(|n| set.contains(&&**n));
        let want_link = want_any(&[LINK_TARGET]);
        let want_comment = want_any(&[COMMENT]);
        let want_posix = want_any(&[FILE_OWNER, FILE_PERMS]);
        let want_media = want_any(&[DURATION, FRAME_WIDTH, FRAME_HEIGHT, FRAME_RATE, TOTAL_BITRATE, AUDIO_BITRATE, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS]);
        let want_pic = want_any(&[IMG_DIMENSIONS, IMG_WIDTH, IMG_HEIGHT, IMG_BIT_DEPTH, PHOTO_DATE_TAKEN, PHOTO_CAMERA_MODEL, PHOTO_CAMERA_MAKE]);

        if want_link && lmd.file_type().is_symlink()
            && let Ok(target) = std::fs::read_link(path)
        {
            let text = target.to_string_lossy();
            set_cell(names, &mut cells, LINK_TARGET, text_cell(&text));
        }
        if want_comment
            && let Some(comment) = read_xdg_comment(path)
        {
            set_cell(names, &mut cells, COMMENT, text_cell(&comment));
        }
        if want_posix {
            if let Some(owner) = owner_name(lmd.uid()) {
                set_cell(names, &mut cells, FILE_OWNER, text_cell(&owner));
            }
            let perms = format_mode(lmd.mode());
            set_cell(names, &mut cells, FILE_PERMS, text_cell(&perms));
        }

        // Only regular files (or symlinks resolving to regular files) carry media/image headers.
        let is_file = lmd.is_file() || (lmd.file_type().is_symlink() && std::fs::metadata(path).is_ok_and(|m| m.is_file()));
        if !is_file {
            return Ok(cells);
        }

        let video = || path.extension().and_then(|e| e.to_str()).and_then(category_of_ext) == Some(Category::Video);
        if want_media || (want_any(&[IMG_DIMENSIONS]) && video()) {
            fill_media_cells(path, names, &mut cells, lmd.is_file().then(|| lmd.len()));
        }
        if want_pic && has_picture_ext(path)
            && let Some(pic) = crate::platform::props::picture_info(path)
        {
            let dims = format!("{} × {}", pic.width, pic.height);
            set_cell(names, &mut cells, IMG_DIMENSIONS, text_cell(&dims));
            set_cell(names, &mut cells, IMG_WIDTH, int_cell(pic.width.to_string(), u64::from(pic.width)));
            set_cell(names, &mut cells, IMG_HEIGHT, int_cell(pic.height.to_string(), u64::from(pic.height)));
            set_cell(names, &mut cells, IMG_BIT_DEPTH, int_cell(pic.bit_depth.to_string(), u64::from(pic.bit_depth)));
            if let (Some(text), Some(ms)) = (pic.taken_text, pic.taken_ms) {
                set_cell(names, &mut cells, PHOTO_DATE_TAKEN, PropCell::new(&text, PropValue::Int(ms)));
            }
            if let Some(model) = pic.model {
                set_cell(names, &mut cells, PHOTO_CAMERA_MODEL, text_cell(&model));
            }
            if let Some(make) = pic.make {
                set_cell(names, &mut cells, PHOTO_CAMERA_MAKE, text_cell(&make));
            }
        }

        Ok(cells)
    }
}

fn set_cell(names: &[Arc<str>], cells: &mut [PropCell], want: &str, value: PropCell) {
    for (n, c) in names.iter().zip(cells.iter_mut()) {
        if &**n == want && c.value.is_empty() && c.text.is_empty() {
            *c = value.clone();
        }
    }
}

fn text_cell(text: &str) -> PropCell {
    PropCell::new(text, PropValue::text(text))
}

fn int_cell(text: String, value: u64) -> PropCell {
    PropCell::new(&text, PropValue::Int(value.min(i64::MAX as u64) as i64))
}

fn has_video_probe_ext(path: &Path) -> bool {
    const EXTS: &[&str] = &["mp4", "m4v", "mov", "m4a", "3gp", "3g2", "lrf", "mkv", "webm", "mka"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn has_audio_ext(path: &Path) -> bool {
    const EXTS: &[&str] = &["mp3", "mp2", "flac", "wav"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn has_picture_ext(path: &Path) -> bool {
    const EXTS: &[&str] = &["png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "bmp", "ico", "tif", "tiff", "qoi"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn duration_text(ticks: u64) -> String {
    let secs = rf_core::format::duration_secs_from_100ns(ticks).unwrap_or(0);
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn frame_rate_text(milli: u32) -> String {
    let (whole, frac) = (milli / 1000, milli % 1000);
    if frac == 0 {
        return whole.to_string();
    }
    let mut text = format!("{whole}.{frac:03}");
    while text.ends_with('0') {
        text.pop();
    }
    text
}

fn total_bitrate_bps(file_size: u64, duration_100ns: u64) -> Option<u64> {
    if file_size == 0 || duration_100ns == 0 {
        return None;
    }
    let bps = u128::from(file_size) * 8 * 10_000_000 / u128::from(duration_100ns);
    (bps > 0).then(|| u64::try_from(bps).unwrap_or(u64::MAX))
}

fn fill_video_cells(names: &[Arc<str>], cells: &mut [PropCell], probe: &MediaProbe, file_size: u64) {
    if let Some(t) = probe.duration_100ns {
        set_cell(names, cells, DURATION, int_cell(duration_text(t), t));
    }
    if let Some(w) = probe.width {
        set_cell(names, cells, FRAME_WIDTH, int_cell(w.to_string(), u64::from(w)));
    }
    if let Some(h) = probe.height {
        set_cell(names, cells, FRAME_HEIGHT, int_cell(h.to_string(), u64::from(h)));
    }
    // Share the Dimensions column with pictures (issue 8808).
    if names.iter().any(|n| &**n == IMG_DIMENSIONS)
        && let (Some(w), Some(h)) = (probe.width, probe.height)
        && w > 0 && h > 0
    {
        set_cell(names, cells, IMG_DIMENSIONS, text_cell(&format!("{w} × {h}")));
    }
    if let Some(f) = probe.frame_rate_milli {
        set_cell(names, cells, FRAME_RATE, int_cell(frame_rate_text(f), u64::from(f)));
    }
    if let Some(ticks) = probe.duration_100ns
        && let Some(bps) = total_bitrate_bps(file_size, ticks)
    {
        let label = format!("{} kbps", bps.saturating_add(500) / 1000);
        set_cell(names, cells, TOTAL_BITRATE, int_cell(label, bps));
    }
}

fn fill_media_cells(path: &Path, names: &[Arc<str>], cells: &mut [PropCell], known_size: Option<u64>) {
    if has_video_probe_ext(path) {
        // The caller already statted the file; only a link needs asking again,
        // for the size of what it points at.
        let size = known_size.unwrap_or_else(|| std::fs::metadata(path).map(|m| m.len()).unwrap_or(0));
        let probe = rf_core::media_duration::probe(path);
        fill_video_cells(names, cells, &probe, size);
    } else if has_audio_ext(path)
        && let Some((a, file_size)) = crate::platform::props::audio_info(path)
    {
        if let Some(secs) = a.secs.filter(|s| s.is_finite() && *s > 0.0) {
            let ticks = (secs * 10_000_000.0).round() as u64;
            set_cell(names, cells, DURATION, int_cell(duration_text(ticks), ticks));
            if let Some(bps) = total_bitrate_bps(file_size, ticks) {
                let label = format!("{} kbps", bps.saturating_add(500) / 1000);
                set_cell(names, cells, AUDIO_BITRATE, int_cell(label.clone(), bps));
                set_cell(names, cells, TOTAL_BITRATE, int_cell(label, bps));
            }
        }
        let khz = format!("{} kHz", a.rate as f64 / 1000.0);
        set_cell(names, cells, AUDIO_SAMPLE_RATE, int_cell(khz, u64::from(a.rate)));
        set_cell(names, cells, AUDIO_CHANNELS, int_cell(a.channels.to_string(), u64::from(a.channels)));
    }
}

/// Reads the freedesktop `user.xdg.comment` extended attribute (set by Dolphin/Baloo/gio), if present.
fn read_xdg_comment(path: &Path) -> Option<String> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let attr = c"user.xdg.comment";
    let mut buf = [0u8; 4096];
    let n = unsafe { libc::lgetxattr(c_path.as_ptr(), attr.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[..n as usize]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Owner names by uid, asked once each: a folder of 10,000 files with one owner was 10,000
/// system lookups. A renamed account keeps its old name here until the app restarts.
static OWNER_NAMES: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

fn owner_name(uid: u32) -> Option<String> {
    if let Some(name) = OWNER_NAMES.lock().as_ref().and_then(|names| names.get(&uid)) {
        return Some(name.clone());
    }
    let name = owner_name_uncached(uid)?;
    OWNER_NAMES.lock().get_or_insert_with(HashMap::new).insert(uid, name.clone());
    Some(name)
}

fn owner_name_uncached(uid: u32) -> Option<String> {
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, pwd.as_mut_ptr(), buf.as_mut_ptr().cast(), buf.len(), &mut result) };
    if rc == 0 && !result.is_null() {
        let name = unsafe { std::ffi::CStr::from_ptr((*result).pw_name) }.to_string_lossy();
        if !name.is_empty() {
            return Some(name.into_owned());
        }
    }
    Some(uid.to_string())
}

fn format_mode(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

// ------------------------------------------------------------------ test helper + batch + queue

type FakeAnswer = dyn Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync;

pub struct FakeSource {
    answer: Box<FakeAnswer>,
    pub calls: AtomicUsize,
}

impl FakeSource {
    pub fn new(answer: impl Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync + 'static) -> Self {
        Self { answer: Box::new(answer), calls: AtomicUsize::new(0) }
    }
}

impl PropSource for FakeSource {
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.answer)(path, names)
    }
}

pub fn read_batch<T>(
    src: &dyn PropSource,
    jobs: impl IntoIterator<Item = (T, PathBuf)>,
    names: &[Arc<str>],
    cancel: &AtomicBool,
    mut on_result: impl FnMut(T, Result<Vec<PropCell>, ReadFail>),
) -> BatchEnd {
    let mut strikes = 0;
    for (tag, path) in jobs {
        if cancel.load(Ordering::Relaxed) {
            return BatchEnd::Cancelled;
        }
        let r = src.read(&path, names);
        if r == Err(ReadFail::Timeout) {
            strikes += 1;
            on_result(tag, r);
            if strikes >= STRIKES {
                return BatchEnd::Stalled;
            }
        } else {
            strikes = 0;
            on_result(tag, r);
        }
    }
    BatchEnd::Finished
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueJob {
    pub path: PathBuf,
    pub size: u64,
    pub modified_ms: i64,
}

pub struct Done {
    pub job: QueueJob,
    pub names: Arc<[Arc<str>]>,
    pub result: Result<Vec<PropCell>, ReadFail>,
}

struct QueueState {
    jobs: VecDeque<QueueJob>,
    names: Arc<[Arc<str>]>,
    quit: bool,
    paused_until: Option<Instant>,
    running: bool,
    current: Option<PathBuf>,
}

struct QueueShared {
    state: Mutex<QueueState>,
    wake: Condvar,
}

pub struct ReadQueue {
    src: Arc<dyn PropSource>,
    sink: Arc<dyn Fn(Done) + Send + Sync>,
    shared: Arc<QueueShared>,
}

impl ReadQueue {
    pub fn new(src: Arc<dyn PropSource>, sink: impl Fn(Done) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(QueueShared {
            state: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                names: Arc::from(Vec::new()),
                quit: false,
                paused_until: None,
                running: false,
                current: None,
            }),
            wake: Condvar::new(),
        });
        Self { src, sink: Arc::new(sink), shared }
    }

    pub fn replace(&self, names: Arc<[Arc<str>]>, jobs: Vec<QueueJob>) {
        let mut st = self.shared.state.lock();
        if st.paused_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        st.paused_until = None;
        st.names = names;
        let current = st.current.clone();
        st.jobs = jobs.into_iter().filter(|j| Some(&j.path) != current.as_ref()).collect();
        let start = !st.running && !st.jobs.is_empty();
        if start {
            st.running = true;
        }
        drop(st);
        if start {
            let (src, sink, shared) = (self.src.clone(), self.sink.clone(), self.shared.clone());
            let spawned = std::thread::Builder::new().name("rf-propread".into()).spawn(move || run_queue(src, sink, shared));
            if spawned.is_err() {
                self.shared.state.lock().running = false;
            }
        } else {
            self.shared.wake.notify_one();
        }
    }

    pub fn clear(&self) {
        self.shared.state.lock().jobs.clear();
    }

    pub fn waiting(&self) -> usize {
        self.shared.state.lock().jobs.len()
    }

    pub fn paused(&self) -> bool {
        self.shared.state.lock().paused_until.is_some_and(|t| Instant::now() < t)
    }
}

impl Drop for ReadQueue {
    fn drop(&mut self) {
        let mut st = self.shared.state.lock();
        st.quit = true;
        st.jobs.clear();
        drop(st);
        self.shared.wake.notify_all();
    }
}

fn run_queue(src: Arc<dyn PropSource>, sink: Arc<dyn Fn(Done) + Send + Sync>, shared: Arc<QueueShared>) {
    let mut strikes = 0;
    loop {
        let (job, names) = {
            let mut st = shared.state.lock();
            loop {
                if st.quit {
                    st.running = false;
                    return;
                }
                if let Some(j) = st.jobs.pop_front() {
                    st.current = Some(j.path.clone());
                    break (j, st.names.clone());
                }
                if shared.wake.wait_for(&mut st, Duration::from_secs(60)).timed_out() && st.jobs.is_empty() {
                    st.running = false;
                    return;
                }
            }
        };
        let result = src.read(&job.path, &names);
        let timed_out = result == Err(ReadFail::Timeout);
        {
            let mut st = shared.state.lock();
            st.current = None;
            if timed_out {
                strikes += 1;
                if strikes >= STRIKES {
                    st.jobs.clear();
                    st.paused_until = Some(Instant::now() + STALL_PAUSE);
                    strikes = 0;
                }
            } else {
                strikes = 0;
            }
        }
        sink(Done { job, names, result });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-propcols-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn schema_lists_and_describes_common_properties() {
        let all = list_properties(Listing::Viewable);
        assert!(all.iter().any(|p| p.canonical == DURATION));
        assert!(all.iter().any(|p| p.canonical == IMG_DIMENSIONS));
        assert!(all.iter().any(|p| p.canonical == LINK_TARGET));
        let asked: Vec<Arc<str>> = vec![Arc::from(DURATION), Arc::from("System.DoesNotExist")];
        let desc = describe(&asked);
        assert_eq!(desc[0].as_ref().map(|p| p.canonical.as_str()), Some(DURATION));
        assert!(desc[1].is_none());
    }

    #[test]
    fn reads_image_wav_symlink_and_permissions() {
        let dir = scratch("read");
        let img_path = dir.join("sample.png");
        image::RgbaImage::from_pixel(32, 18, image::Rgba([10, 20, 30, 255])).save(&img_path).unwrap();

        let src = SystemSource::new(Duration::from_secs(2));
        let names: Vec<Arc<str>> = [IMG_DIMENSIONS, IMG_WIDTH, IMG_HEIGHT, IMG_BIT_DEPTH, FILE_PERMS, FILE_OWNER]
            .into_iter()
            .map(Arc::from)
            .collect();
        let cells = src.read(&img_path, &names).unwrap();
        assert_eq!(&*cells[0].text, "32 × 18");
        assert_eq!(cells[1].value, PropValue::Int(32));
        assert_eq!(cells[2].value, PropValue::Int(18));
        assert_eq!(cells[3].value, PropValue::Int(32));
        assert_eq!(cells[4].text.len(), 9);
        assert!(!cells[5].text.is_empty());

        // WAV: 1 second of 44100 Hz stereo 16-bit PCM (176400 bytes)
        let wav_path = dir.join("tone.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 176_400).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.resize(44 + 176_400, 0);
        std::fs::write(&wav_path, &wav).unwrap();

        let audio_names: Vec<Arc<str>> = [DURATION, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS].into_iter().map(Arc::from).collect();
        let acells = src.read(&wav_path, &audio_names).unwrap();
        assert_eq!(&*acells[0].text, "00:00:01");
        assert_eq!(acells[0].value, PropValue::Int(10_000_000));
        assert_eq!(&*acells[1].text, "44.1 kHz");
        assert_eq!(acells[2].value, PropValue::Int(2));

        // Symlink target
        let link = dir.join("ptr");
        std::os::unix::fs::symlink(&img_path, &link).unwrap();
        let lcells = src.read(&link, &[Arc::from(LINK_TARGET)]).unwrap();
        assert_eq!(&*lcells[0].text, img_path.to_string_lossy().as_ref());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_queue_delivers_results_off_calling_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let src = Arc::new(FakeSource::new(|_, names| {
            Ok(vec![text_cell("ok"); names.len()])
        }));
        let q = ReadQueue::new(src.clone(), move |done| {
            let _ = tx.send(done);
        });
        let names: Arc<[Arc<str>]> = Arc::from(vec![Arc::from(DURATION)]);
        q.replace(names, vec![QueueJob { path: PathBuf::from("/tmp/a"), size: 1, modified_ms: 2 }]);
        let done = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(done.job.path, PathBuf::from("/tmp/a"));
        assert_eq!(done.result.unwrap()[0].text.as_ref(), "ok");
        assert_eq!(src.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn video_dimensions_need_both_sides() {
        let names = [Arc::from(IMG_DIMENSIONS)];
        let mut cells = [PropCell::empty()];
        let mut probe = MediaProbe { width: Some(1920), ..Default::default() };
        fill_video_cells(&names, &mut cells, &probe, 0);
        assert!(cells[0].value.is_empty());
        probe.height = Some(1080);
        fill_video_cells(&names, &mut cells, &probe, 0);
        assert_eq!(cells[0], text_cell("1920 × 1080"));
    }

    #[test]
    fn video_probe_leaves_audio_bitrate_empty() {
        let names: Vec<Arc<str>> = [DURATION, FRAME_WIDTH, FRAME_HEIGHT, FRAME_RATE, TOTAL_BITRATE, AUDIO_BITRATE]
            .into_iter()
            .map(Arc::from)
            .collect();
        let mut cells = vec![PropCell::empty(); names.len()];
        let probe = MediaProbe {
            duration_100ns: Some(20_000_000),
            width: Some(1920),
            height: Some(1080),
            frame_rate_milli: Some(29_970),
        };
        fill_video_cells(&names, &mut cells, &probe, 2_500_000);
        assert_eq!(&*cells[0].text, "00:00:02");
        assert_eq!(cells[1].value, PropValue::Int(1920));
        assert_eq!(cells[2].value, PropValue::Int(1080));
        assert_eq!(&*cells[3].text, "29.97");
        assert_eq!(&*cells[4].text, "10000 kbps");
        assert!(cells[5].text.is_empty() && cells[5].value.is_empty(), "video must not fill System.Audio.EncodingBitrate with total bitrate");
    }
}
