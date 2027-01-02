//! Shell icons and thumbnails via IShellItemImageFactory, decoded to BGRA pixels.
//! Blocking + COM: call from the worker pool (`ThumbPool`), never the UI thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DIBSECTION, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
    HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_PRIORITY_NORMAL,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::core::PCWSTR;

use rf_core::previewpane::PictureSource;
use crate::shell::ensure_com;
use crate::thumb_limit;
use crate::wide::wide;

/// Straight-alpha BGRA, top-down rows.
#[derive(Clone)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Icon,
    /// Real thumbnail if the shell has one; otherwise falls back to the icon.
    Thumbnail,
    /// The file's own picture or nothing (an error): for types that may or may not have one (see `has_provider`), where the caller
    /// has something better to show than this one file's icon.
    ThumbnailOnly,
    /// A cloud placeholder's picture (OneDrive "online-only" and the like, issue 1745): the one Windows already keeps for it, or the
    /// one its sync provider hands the shell, as File Explorer shows it. The file itself is never read (that would download it);
    /// with no such picture, the type's icon. A file that was downloaded meanwhile is made as a `Thumbnail`.
    Cloud,
    /// A thumbnail that Windows already has, never a request to read the original (an online-only file).
    CachedThumbnail,
}

/// Whether the file at `path` is a cloud placeholder whose content is not on this PC: its attributes only (`GetFileAttributesW`
/// opens no handle, so it never fetches the file).
pub fn is_online_only_path(path: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let w = wide(path);
    // SAFETY: `w` ends in a zero
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    a != INVALID_FILE_ATTRIBUTES && crate::propcols::is_online_only(a)
}

/// Picture types that Windows has no thumbnails for: a folder of renders and textures showed nothing but icons.
const OWN_PICTURES: [&str; 8] = ["exr", "hdr", "tga", "qoi", "pbm", "pgm", "ppm", "pnm"];

/// Whether a file of this name is one of them.
pub fn is_own_picture(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| OWN_PICTURES.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// A maker of their thumbnails in a process of its own, which the program registers.
///
/// WHY not here: this runs for files that nobody opened, the release build ends on a panic, and their readers have seen far fewer broken
/// files than the PNG and JPEG ones. It also makes one picture at a time, and a 4K EXR takes 130 MB while it is read.
static OUTSIDE_PICTURE: std::sync::OnceLock<fn(&Path, u32) -> Option<Bgra>> = std::sync::OnceLock::new();

/// Registers the maker of the thumbnails of [`OWN_PICTURES`] (once; a second call is ignored).
pub fn set_outside_picture(f: fn(&Path, u32) -> Option<Bgra>) {
    let _ = OUTSIDE_PICTURE.set(f);
}

/// Such a file's thumbnail made in this process, for the helper that is asked by [`set_outside_picture`]'s maker; `None` for a file of
/// any other type. Blocking.
pub fn own_picture_here(path: &Path, size: u32) -> Option<Bgra> {
    is_own_picture(path).then(|| crate::look::decode::own_picture_thumbnail(path, size)).flatten()
}

/// A picture's bytes (JPEG, PNG) as a thumbnail, its longer side at most `size`: the cover inside a video, for the same helper.
pub fn picture_of_bytes(bytes: &[u8], size: u32) -> Option<Bgra> {
    crate::look::decode::picture_of_bytes(bytes, size)
}

/// Whether the shell has a thumbnail provider for files of this extension (lower case, no dot): one a program registered for the
/// type itself, for its class or for its kind. Read from the registry once for each extension and remembered until the program ends
/// (a provider installed meanwhile is seen after a restart).
///
/// WHY (issue 307): thumbnails were asked for a fixed list of types only (pictures, videos, PDFs and a few more), so a type that a
/// thumbnail extension such as SageThumbs 2K draws (`.pcraft`, `.swf`, a sound file's cover) stayed an icon here while Explorer
/// showed its picture.
pub fn has_provider(ext: &str) -> bool {
    static KNOWN: Mutex<Option<std::collections::HashMap<String, bool>>> = Mutex::new(None);
    if OWN_PICTURES.contains(&ext) {
        return true;
    }
    if ext.is_empty() || ext.len() > 32 || !ext.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '+' | '~')) {
        return false;
    }
    if let Some(&known) = KNOWN.lock().get_or_insert_with(Default::default).get(ext) {
        return known;
    }
    // (asked outside the lock: two threads may both ask about a new extension, and both get the same answer)
    let found = provider_of(ext).is_some_and(|p| Some(&p) != none_provider().as_ref());
    KNOWN.lock().get_or_insert_with(Default::default).insert(ext.to_string(), found);
    found
}

/// What the shell answers for an extension nobody registered: a provider that stands for every file there is (should one exist)
/// is no sign that this type has a picture of its own.
fn none_provider() -> Option<String> {
    static NONE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NONE.get_or_init(|| provider_of("rustyfiles-no-such-type")).clone()
}

/// The class of the thumbnail provider the shell would use for this extension (IThumbnailProvider, or the older IExtractImage).
fn provider_of(ext: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW};
    let dotted = wide(&format!(".{ext}"));
    ["{E357FCCD-A995-4576-B01F-234630154E96}", "{BB2E617C-0920-11D1-9A0B-00C04FC2D6C1}"].iter().find_map(|interface| {
        let interface = wide(interface);
        let mut buf = [0u16; 64];
        let mut len = buf.len() as u32;
        // SAFETY: both strings end in a zero and `len` is the buffer's size in characters
        let hr = unsafe {
            AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, PCWSTR(dotted.as_ptr()), PCWSTR(interface.as_ptr()), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len)
        };
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (hr == windows::Win32::Foundation::S_OK && end > 0).then(|| String::from_utf16_lossy(&buf[..end]).to_uppercase())
    })
}

/// Whether the thumbnail provider the shell would load for a type is a DLL from outside Windows (a NAS vendor's, a codec
/// pack's), looked up once per extension. The pictures of such a type are decoded here first where we can, and what is left is
/// asked of the shell in the helper process (see `get_image`).
///
/// WHY (issue 3004): the shell loads a provider into this process, and one such DLL (registered by a NAS manager) crashed the whole
/// program while thousands of JPEGs were scrolled and their thumbnails made. Windows' own provider is trusted and keeps its cache.
fn foreign_picture_provider(ext: &str) -> bool {
    static KNOWN: Mutex<Option<std::collections::HashMap<String, bool>>> = Mutex::new(None);
    let ext = ext.to_ascii_lowercase();
    if let Some(&known) = KNOWN.lock().get_or_insert_with(Default::default).get(&ext) {
        return known;
    }
    let found = provider_of(&ext).is_some_and(|clsid| {
        use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
        let dll = crate::bench::reg_string(HKEY_CLASSES_ROOT, &format!("CLSID\\{clsid}\\InprocServer32"), "");
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        dll.is_some_and(|d| dll_is_outside_windows(&d, &windir))
    });
    KNOWN.lock().get_or_insert_with(Default::default).insert(ext, found);
    found
}

/// Whether a provider's `InprocServer32` value names a DLL outside the Windows folder. A bare file name (`thumbcache.dll`) is looked
/// up in the system folder, so it is Windows'; a value with no name at all is not a foreign DLL. Pure.
fn dll_is_outside_windows(dll: &str, windir: &str) -> bool {
    let dll = dll.trim().trim_matches('"').replace('/', "\\").to_ascii_lowercase();
    let windir = windir.trim_end_matches('\\').to_ascii_lowercase();
    if dll.is_empty() || !dll.contains('\\') {
        return false;
    }
    !(dll == windir || dll.starts_with(&format!("{windir}\\")))
}

/// Starts GDI+ once and never shuts it down.
///
/// The shell starts and stops GDI+ around icon extraction. When the last user stops it,
/// `GdiplusShutdown` holds the GDI+ lock while waiting for its helper thread to exit, and
/// a thread exit needs the loader lock. Some third-party thumbnail handlers (Corel's
/// FileInfoProvider.dll) call `GdiplusStartup` from DllMain, i.e. under the loader lock,
/// and then wait for the GDI+ lock: a deadlock that also blocks every new thread of the
/// process (the folder listing never starts). With our own reference held for the whole
/// process lifetime, the shell's shutdown calls only decrement the count and never wait.
pub fn keep_gdiplus_alive() {
    use windows::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput, Status};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let st = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        if st != Status(0) {
            log::warn!("GdiplusStartup: {st:?}");
        }
    });
}

/// A design file's thumbnail from the file itself (`crate::design`), not from the shell: the
/// program's own thumbnail provider may be missing, or draw only the page (CorelDRAW's is blank
/// when the design sits beside the page). An Illustrator file that is a PDF and has no saved
/// thumbnail gets its first artboard drawn.
fn design_thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !crate::design::is_design_ext(&ext) {
        return None;
    }
    if let Some(img) = crate::design::preview(path) {
        return Some(crate::look::decode::bgra_within(img, size));
    }
    if ext != "ai" {
        return None;
    }
    let mut head = [0u8; 5];
    use std::io::Read;
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head != b"%PDF-" {
        return None;
    }
    pdf_first_page(path, size)
}

/// The first page of a PDF, drawn by Windows' PDF engine on a thread of its own (it wants a multithreaded apartment).
fn pdf_first_page(path: &Path, size: u32) -> Option<Bgra> {
    let p = path.to_path_buf();
    std::thread::spawn(move || -> Option<Bgra> {
        let pdf = crate::look::pdf::Pdf::open(&p, None).ok()?;
        let (w, h) = pdf.page_size(0).ok()?;
        let width = if h > w { (size as f32 * w / h.max(1.0)).round() as u32 } else { size };
        pdf.render(0, width.max(16)).ok()
    })
    .join()
    .ok()
    .flatten()
}

/// A maker of video thumbnails that the program registers (`set_video_thumbnail`): this crate does not depend on the video engine
/// (rustdecoder, in rf-app), so the engine's maker is handed in. It answers `None` for anything it cannot or may not do, and the
/// shell makes the thumbnail then, as before.
static VIDEO_THUMBNAIL: std::sync::OnceLock<fn(&Path, u32) -> Option<Bgra>> = std::sync::OnceLock::new();

/// Registers the maker of video thumbnails (once; a second call is ignored).
pub fn set_video_thumbnail(f: fn(&Path, u32) -> Option<Bgra>) {
    let _ = VIDEO_THUMBNAIL.set(f);
}

thread_local! {
    /// Set on a pool worker while it is making the tiles of a folder that was just opened (`Burst`).
    static BURST_TILE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn in_burst() -> bool {
    BURST_TILE.with(|c| c.get())
}

/// After a folder opens, its first tiles are the ones the user is looking at: for this long they are made at normal
/// priority instead of the background one (issue 1342). After it the workers are back in background mode, however much
/// is left in the folder. 48 cold PNGs at 256 px on 8 cores: 2.7 s through the shell in background mode, 0.64 s here.
const BURST: std::time::Duration = std::time::Duration::from_millis(2000);
/// The pool counts as quiet after this long with nothing to do: only a folder that was just opened gets a burst, not
/// a folder being scrolled through for minutes (whose workers never go idle for this long).
const QUIET: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether the workers may run at normal priority right now, and until when.
struct Burst {
    until: Mutex<Option<std::time::Instant>>,
    quiet_since: Mutex<Option<std::time::Instant>>,
}

impl Default for Burst {
    fn default() -> Self {
        // a pool that has just been made is quiet: the first folder opened in the app gets its burst too
        Self { until: Mutex::new(None), quiet_since: Mutex::new(Some(std::time::Instant::now())) }
    }
}

impl Burst {
    /// Called when a worker finds nothing left to do. The burst is not cut short by it: the grid asks for its tiles a
    /// frame at a time, so the queue is empty between frames while the folder is still being filled.
    fn quiet(&self) {
        let mut q = self.quiet_since.lock();
        if q.is_none() {
            *q = Some(std::time::Instant::now());
        }
    }

    fn start(&self) {
        let mut u = self.until.lock();
        let now = std::time::Instant::now();
        // A deadline that already ran out is replaced: no worker may have called `wanted` since the last folder ended,
        // and the spent deadline would otherwise refuse the next folder opened within the same breath (issue 1342).
        if u.is_none_or(|t| now >= t) {
            *u = Some(now + BURST);
        }
    }

    /// Called for every request the pool is given: only the first of a folder that was just opened starts a burst.
    fn arm(&self) {
        let mut q = self.quiet_since.lock();
        let quiet = q.is_some_and(|t| t.elapsed() >= QUIET);
        *q = None;
        drop(q);
        if quiet {
            self.start();
        }
    }

    /// Whether the next picture should be made at normal priority.
    fn wanted(&self) -> bool {
        let mut u = self.until.lock();
        match *u {
            Some(t) if std::time::Instant::now() < t => true,
            Some(_) => {
                *u = None;
                false
            }
            None => false,
        }
    }
}

/// A maker of the shell's own picture in a process of its own, which the program registers (`set_outside_shell`): the helper is the
/// program's exe, so rf-app starts it. It answers `None` when the helper has no picture, dies or takes too long.
static OUTSIDE_SHELL: std::sync::OnceLock<fn(&Path, u32) -> Option<Bgra>> = std::sync::OnceLock::new();

/// Registers the maker of the shell's pictures outside this process (once; a second call is ignored).
pub fn set_outside_shell(f: fn(&Path, u32) -> Option<Bgra>) {
    let _ = OUTSIDE_SHELL.set(f);
}

/// The shell's picture made in this process, for the helper that [`set_outside_shell`]'s maker asks: a folder's preview (or its icon),
/// a file's own picture or nothing. Blocking.
pub fn shell_picture_here(path: &Path, size: u32) -> Option<Bgra> {
    keep_gdiplus_alive();
    shell_image(path, size, if path.is_dir() { Kind::Thumbnail } else { Kind::ThumbnailOnly }).ok().map(|(picture, _)| picture)
}

/// Whether `path` is a folder on the network. Windows draws the first pictures in it on its preview and keeps those in a `Thumbs.db` in
/// that folder, whatever it is told, and the process that asked holds the file open: the folder could not be renamed or deleted (issue
/// 7439; let go only once a dozen other folders had been drawn). So such a preview is made in a helper that ends right after.
pub fn network_folder(path: &Path) -> bool {
    crate::drives::is_network_path(path) && path.is_dir()
}

/// Whether the shell's picture of `path` would load a DLL from outside Windows that must not run in this process: a file whose
/// thumbnail provider is such a DLL, or for a folder the provider of any file in it.
///
/// WHY a folder (issue 5483: a folder of folders with PDFs ended the program): the shell draws a folder's first files on its preview,
/// and loads their providers into the process that asks, exactly as for the files themselves.
///
/// WHY every file type and not only PDFs (issue 7052): the Insta360 Studio provider for .insv and .insp spins instead of waiting, so
/// the calls given up on here kept nine threads at full CPU until the program closed. A thread in this process cannot be ended; in
/// the helper the provider ends with that process at its time limit.
fn loads_foreign_provider(path: &Path) -> Result<bool, thumb_limit::NoAnswer> {
    if path.is_dir() {
        return holds_foreign_within(thumb_limit::LIMIT, path, foreign_picture_provider);
    }
    Ok(file_loads_foreign(path, foreign_picture_provider))
}

/// Whether `path`'s own type has a thumbnail provider that `foreign` says is a DLL from outside Windows.
fn file_loads_foreign(path: &Path, foreign: impl Fn(&str) -> bool) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.len() <= 32 && foreign(&e.to_ascii_lowercase()))
}

/// [`holds_foreign`] with a time limit: a share can answer for the folder itself and never list it, and the worker that waited for
/// the list would be held for good, as with the shell's own call (issue 2193).
fn holds_foreign_within(wait: std::time::Duration, folder: &Path, foreign: impl Fn(&str) -> bool + Send + 'static) -> Result<bool, thumb_limit::NoAnswer> {
    let f = folder.to_path_buf();
    thumb_limit::run_within(wait, folder, move || holds_foreign(&f, foreign))
}

/// How many names of a folder are looked at by [`holds_foreign`]; a folder with more counts as holding such a file.
const FOREIGN_LOOK: usize = 2000;

/// Whether a file directly in `folder` (the shell does not look deeper) has an extension that `foreign` says yes to.
fn holds_foreign(folder: &Path, foreign: impl Fn(&str) -> bool) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    // Each type is asked about once in a folder: a folder of JPEGs otherwise lowercases the same extension and takes the
    // provider map's lock for every file, to learn the same answer up to `FOREIGN_LOOK` times.
    let mut answered: Vec<(String, bool)> = Vec::new();
    for (i, e) in entries.flatten().enumerate() {
        if i >= FOREIGN_LOOK {
            return true;
        }
        let name = e.file_name();
        let Some(ext) = Path::new(&name).extension().and_then(|x| x.to_str()).filter(|x| x.len() <= 32) else { continue };
        // The kept names are lowercased, and `eq_ignore_ascii_case` folds only ASCII, so a repeat in any case finds its
        // answer without a new string and a non-ASCII extension is told from another exactly as the lowercasing told it.
        let yes = match answered.iter().find(|(seen, _)| seen.eq_ignore_ascii_case(ext)) {
            Some((_, yes)) => *yes,
            None => {
                let lowered = ext.to_ascii_lowercase();
                let yes = foreign(&lowered);
                answered.push((lowered, yes));
                yes
            }
        };
        if yes && e.file_type().is_ok_and(|t| !t.is_dir()) {
            return true;
        }
    }
    false
}

/// The folder of [`stand_in`]s.
fn stand_in_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("rustyfiles-icon-types")
}

/// A local stand-in whose icon is a type's, for an item the shell cannot be asked about: one on an SFTP server, whose
/// `sftp://` address the shell takes for a web address and draws as a globe (issue 1379). An empty folder, or an empty file with
/// the item's extension; made by the worker that asks for its icon. Pure.
pub fn stand_in(is_dir: bool, ext: &str) -> std::path::PathBuf {
    // (a server's name may hold what a Windows name cannot: such an extension is left out, and the file has the plain file's icon)
    let fits = !ext.is_empty() && ext.len() <= 32 && !ext.chars().any(|c| c.is_control() || r#"<>:"/\|?*. "#.contains(c));
    stand_in_dir().join(match (is_dir, fits) {
        (true, _) => "folder".to_string(),
        (false, true) => format!("item.{ext}"),
        (false, false) => "item".to_string(),
    })
}

pub fn get_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
    sourced_image(path, size, kind).map(|(image, _)| image)
}

type SourcedImage = (Bgra, Option<PictureSource>);

fn sourced_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<SourcedImage> {
    if path.starts_with(stand_in_dir()) && !path.exists() {
        let _ = std::fs::create_dir_all(stand_in_dir());
        let _ = if path.file_name().is_some_and(|n| n == "folder") { std::fs::create_dir(path) } else { std::fs::write(path, b"") };
    }
    // A cloud placeholder is never read for a picture, whoever asks (issue 1745): our own decoders below and Windows' own
    // thumbnail handlers would read the file, and reading it downloads it. Its picture comes from Windows' cache or its provider.
    if !matches!(kind, Kind::Icon) && is_online_only_path(path) {
        let p = path.to_path_buf();
        let picture = match thumb_limit::run(path, move || cloud_picture(&p, size)) {
            Ok(picture) => picture,
            Err(why) => {
                log::warn!("cloud picture: the shell gave no answer for {} ({why:?})", path.display());
                None
            }
        };
        return match (picture, kind) {
            (Some(b), _) => Ok((b, Some(PictureSource::Thumbnail))),
            (None, Kind::ThumbnailOnly) => Err(anyhow::anyhow!("no cloud picture for {}", path.display())),
            (None, _) => shell_image(path, size, Kind::Icon),
        };
    }
    // (a placeholder that was downloaded since it was asked for: an ordinary file now)
    let kind = if matches!(kind, Kind::Cloud) { Kind::Thumbnail } else { kind };
    if matches!(kind, Kind::Thumbnail) {
        if let Some(b) = design_thumbnail(path, size) {
            return Ok((b, Some(PictureSource::Document)));
        }
        // an HDR screenshot kept as RGB: the shell's picture of it is red (issue 5334)
        if let Some(b) = crate::look::avif_rgb::thumbnail(path, size) {
            return Ok((b, Some(PictureSource::File)));
        }
        // a camera JPEG or RAW from the preview the camera put inside the file (see `embedded_thumb`): tens of times faster than
        // the shell's decode of the whole picture; a file without such a preview goes on to the shell
        if crate::embedded_thumb::handles(path)
            && let Some(b) = crate::embedded_thumb::thumbnail(path, size)
        {
            return Ok((b, Some(PictureSource::Embedded)));
        }
        // a big JPEG without such a preview from the average of its 8x8 blocks (see `dc_thumb`): 20-28 ms against the shell's
        // 166-244 ms; a small, progressive or otherwise unusual file goes on to the shell
        if let Some(b) = crate::dc_thumb::thumbnail(path, size) {
            return Ok((b, Some(PictureSource::File)));
        }
        // a video's first picture decoded on the graphics card by our own engine (4K HEVC 24 ms against the shell's ~400 ms); a
        // file or codec it cannot do, a black first picture, an error, a timeout and a panic all go on to the shell
        if crate::embedded_thumb::enabled()
            && let Some(f) = VIDEO_THUMBNAIL.get()
            && let Some(b) = f(path, size)
        {
            return Ok((b, Some(PictureSource::Thumbnail)));
        }
        // SVG drawings from the file itself (issue 1001): Windows has no thumbnail provider for them either
        if is_drawing(path)
            && let Some(b) = crate::look::decode::svg_thumbnail(path, size)
        {
            return Ok((b, Some(PictureSource::File)));
        }
        // Photoshop files from the file itself: Windows has no thumbnail provider for them
        if crate::psd_thumb::handles(path)
            && let Some(b) = crate::psd_thumb::thumbnail(path, size)
        {
            return Ok((b, Some(PictureSource::Document)));
        }
        // An ordinary picture file (JPEG, PNG, BMP, GIF, TIFF, WebP) decoded where the call is made: the shell hands a
        // thumbnail of such a file over through its thumbnail cache, a handler and another apartment, and with several
        // tiles asked for at once it is both slower and unsteadier (issue 1342). 48 cold tiles at 256 px, five
        // alternating runs: PNG 1.4 s through the shell and 0.65 s here (2.2x), progressive JPEG 9.8 s and 3.7 s
        // (2.6x), baseline JPEG 0.56 s and 0.47 s.
        //
        // Read by our own decoder rather than by WIC's: on a 6 MP progressive JPEG zune-jpeg took 130 to 230 ms a tile
        // where WIC took 200 to 2400 ms, the same picture in the same process. Only while the folder's first tiles are
        // being made at normal priority (`Burst`): in background mode the shell is the better deal, because it decodes
        // in another process at its own priority.
        if in_burst() && crate::pane_picture::handles(path) && !four_colour_jpeg(path) && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size) {
            return Ok((b, Some(PictureSource::File)));
        }
    }
    // A picture type Windows has no thumbnails for. A file we cannot read is left to the shell: another program may know it.
    if matches!(kind, Kind::Thumbnail | Kind::ThumbnailOnly)
        && is_own_picture(path)
        && let Some(b) = OUTSIDE_PICTURE.get().and_then(|make| make(path, size))
    {
        return Ok((b, Some(PictureSource::File)));
    }
    // A customised folder's icon straight from the file its desktop.ini names. The shell keeps a folder's desktop.ini in this
    // process: asked again after the icon was changed a second time, it gave the first icon back (issue 65). A file that gives no
    // picture leaves it to the shell, as before. Only a folder the shell itself would read it for: a plain folder's picture fills the
    // one slot every plain folder shares, and a NAS's `#recycle` with the Recycle Bin in its desktop.ini gave all of them that icon
    // (issue 917).
    if matches!(kind, Kind::Icon | Kind::Thumbnail)
        && std::fs::metadata(path).is_ok_and(|m| folder_has_own_icon(std::os::windows::fs::MetadataExt::file_attributes(&m)))
        && let Some((file, index)) = crate::folder_custom::folder_icon(path)
    {
        let file = std::path::PathBuf::from(crate::folder_custom::expand_env(&file));
        let file = if file.is_relative() { path.join(file) } else { file };
        // (never from another computer than the folder's own: `folder_custom::icon_on_another_computer`)
        if !crate::folder_custom::icon_on_another_computer(&file, Some(path))
            && let Some(b) = crate::dock::icons::extract_resource(&file, index, size)
        {
            return Ok((b, None));
        }
    }
    // A .url shortcut's IconFile read directly instead of through IShellItemImageFactory: above 48 px (e.g. 60 px at 125%
    // scaling, rounded up to icon_step 64) the shell's .url handler frames local .ico icons in a 1 px gray square (issue 6472).
    if matches!(kind, Kind::Icon | Kind::Thumbnail)
        && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("url"))
        && let Some(b) = url_icon(path, size)
    {
        return Ok((b, None));
    }
    // A picture type whose thumbnail provider is a DLL from outside Windows is decoded here first, so that DLL is not loaded into this
    // process for a picture we can read ourselves (issue 3004: a NAS manager's provider crashed the program while a big folder of
    // JPEGs was scrolled). A file our decoders cannot read still goes to the shell, as before.
    if matches!(kind, Kind::Thumbnail)
        && is_common_picture(path)
        && path.extension().and_then(|e| e.to_str()).is_some_and(foreign_picture_provider)
        && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size)
    {
        return Ok((b, Some(PictureSource::File)));
    }
    // The same for a PDF with a provider from outside Windows: Adobe's PDFShell64.dll ended the program seven times on one folder
    // of PDFs (issue 5483). A PDF Windows cannot draw (a password) goes to the shell in the helper process below.
    if matches!(kind, Kind::Thumbnail | Kind::ThumbnailOnly)
        && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        && foreign_picture_provider("pdf")
        && let Some(b) = pdf_first_page(path, size)
    {
        return Ok((b, Some(PictureSource::Document)));
    }
    // What is left that would load such a DLL is asked of the shell in a process of its own: a crash there costs one picture.
    if matches!(kind, Kind::Thumbnail | Kind::ThumbnailOnly)
        && let Some(outside) = OUTSIDE_SHELL.get()
    {
        // (a folder on the network always goes there: see `network_folder`)
        match if network_folder(path) { Ok(true) } else { loads_foreign_provider(path) } {
            Ok(false) => {}
            Ok(true) => {
                return match (outside(path, size), kind) {
                    (Some(b), _) => Ok((b, Some(PictureSource::Thumbnail))),
                    (None, Kind::Thumbnail) => shell_image(path, size, Kind::Icon),
                    (None, _) => Err(anyhow::anyhow!("no picture for {}", path.display())),
                };
            }
            // (the helper is not asked either: it would wait for the same share, and a few such waits switch it off for every folder)
            Err(why) => {
                log::warn!("thumbnail: the folder {} was not listed ({why:?})", path.display());
                return Err(anyhow::anyhow!("the folder did not answer: {why:?}"));
            }
        }
    }
    keep_gdiplus_alive();
    // A provider that never answers must not hold a worker for good (issue 2193): the shell call is made on a thread of its own,
    // with a time limit, and a root that gave two calls that never came back is left alone (see `thumb_limit`).
    match kind {
        Kind::Icon => shell_image(path, size, kind),
        Kind::Thumbnail | Kind::ThumbnailOnly | Kind::Cloud | Kind::CachedThumbnail => {
            let p = path.to_path_buf();
            // (a phone's picture comes over USB, one request at a time, and slowly while the PC is busy: see `DEVICE_LIMIT`)
            let wait = if on_device(path) { DEVICE_LIMIT } else { thumb_limit::LIMIT };
            match thumb_limit::run_within(wait, path, move || shell_image(&p, size, kind)) {
                Ok(answer) => answer,
                Err(why) => {
                    log::warn!("thumbnail: the shell gave no answer for {} ({why:?})", path.display());
                    // a common picture still gets its thumbnail from our own decoders: left to the icon, every picture
                    // asked after a stuck provider showed none, while the preview pane drew the same file
                    if kind != Kind::CachedThumbnail && is_common_picture(path)
                        && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size)
                    {
                        return Ok((b, Some(PictureSource::File)));
                    }
                    Err(anyhow::anyhow!("the shell thumbnail did not answer: {why:?}"))
                }
            }
        }
    }
}

/// Asks the shell for an icon, a few times more while it answers E_PENDING ("not ready yet"): another thread is just extracting the
/// same icon (the dock and a folder ask for many at once), and the answer is there a moment later. A few short waits are worth more
/// than a missing icon.
fn once_ready<T>(mut ask: impl FnMut() -> windows::core::Result<T>) -> windows::core::Result<T> {
    const E_PENDING: windows::core::HRESULT = windows::core::HRESULT(0x8000000A_u32 as i32);
    for _ in 0..8 {
        match ask() {
            Err(e) if e.code() == E_PENDING => std::thread::sleep(std::time::Duration::from_millis(25)),
            other => return other,
        }
    }
    ask()
}

/// The shell's picture for `path`: blocking, so only from a worker thread (see [`get_image`]).
fn shell_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<SourcedImage> {
    if matches!(kind, Kind::Icon)
        && let Some(b) = fallback_type_icon(path, size)
    {
        return Ok((b, None));
    }
    ensure_com();
    let w = wide(path);
    let started = std::time::Instant::now();
    let listed = path.to_str().and_then(crate::shellfolder::listed_on_device).and_then(|item| windows::core::Interface::cast(&item).ok());
    let by_name = || unsafe { SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(w.as_ptr()), None) };
    let factory: IShellItemImageFactory = match listed.map_or_else(by_name, Ok) {
        Ok(f) => f,
        // A phone's photo (issue 2978: every one stayed an icon, an Android phone over MTP in the report, an iPhone here): its folder
        // does not take its parsing name back, so it is found the way a phone's folder is opened (see `shellfolder::bind`).
        Err(e) => match path.to_str().filter(|s| s.starts_with("::")) {
            Some(name) => windows::core::Interface::cast(&crate::shellfolder::bind(name).map_err(|_| e)?)?,
            None => return Err(e.into()),
        },
    };
    let found = started.elapsed();
    // A folder preview is drawn by the shell at 256 px. Asked at a medium tile size it can come back flattened with no
    // see through ground and the alpha check below then takes it for a black square and shows the plain folder instead
    // (issue 2495: previews stood at small and large grid sizes and vanished at the medium ones). It is asked at its own
    // size here and brought to the tile by fit_to on the worker.
    let folder = matches!(kind, Kind::Thumbnail) && path.is_dir();
    let thumb_px = thumbnail_ask_px(size, folder);
    let thumb_sz = SIZE { cx: thumb_px as i32, cy: thumb_px as i32 };
    // A folder's preview is made anew, not taken from the copy Windows keeps (issue 7296): that copy is not made again when files
    // are moved out of the folder or added to it, F5 included, and it was then kept here under the folder's new date too.
    let network = crate::drives::is_network_path(path);
    if folder && let Some(b) = remade_folder_preview(&factory, thumb_px) {
        return Ok((b, None));
    }
    // An icon asked at a size it has no image for (53, 105 px: a tile at 175 %) is stretched by the shell itself, with a dark rim
    // around its edges; it is asked at the next size icons are drawn at and brought down here with a proper filter (issue 253).
    let icon_px = icon_step(size);
    let icon_sz = SIZE { cx: icon_px as i32, cy: icon_px as i32 };
    let get_icon = || once_ready(|| unsafe { factory.GetImage(icon_sz, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK) });
    let get_thumb = || {
        if network && !folder { unkept_thumbnail(&factory, thumb_px) } else { unsafe { factory.GetImage(thumb_sz, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0)) } }
    };

    // Sync providers can return one cached thumbnail for different files of the same type.
    // Force extraction for local files so each shell item gets its own preview.
    if !network
        && !folder
        && matches!(kind, Kind::Thumbnail | Kind::ThumbnailOnly)
        && crate::syncroots::thumbnail_provider(path).is_some()
        && on_this_pc(path)
        && let Some(b) = fresh_sync_root_thumbnail(&factory, thumb_px)
    {
        return Ok((b, Some(PictureSource::Thumbnail)));
    }

    let (hbmp, icon) = match kind {
        Kind::Icon => (get_icon()?, true),
        Kind::Thumbnail => match get_thumb() {
            Ok(h) => (h, false),
            Err(_) => {
                // A common picture the shell gives no thumbnail for is decoded here before it falls back to its icon (issue 1440:
                // some JPGs and PNGs showed only their icon on one PC, where Windows' own thumbnail of them failed: thumbnails
                // switched off in Explorer, or a broken codec installed over Windows' own). The same file gets a thumbnail here.
                if is_common_picture(path)
                    && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size)
                {
                    return Ok((b, Some(PictureSource::File)));
                }
                if let Some(b) = fallback_type_icon(path, size) {
                    return Ok((b, None));
                }
                (get_icon()?, true)
            }
        },
        // (`Cloud` comes here only for a file that is no longer a placeholder: see `get_image`)
        Kind::ThumbnailOnly | Kind::Cloud => (get_thumb()?, false),
        Kind::CachedThumbnail => (unsafe { factory.GetImage(thumb_sz, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_INCACHEONLY.0 | SIIGBF_BIGGERSIZEOK.0))? }, false),
    };
    // (says which half was slow for a phone whose pictures do not come in time: finding the photo or making its picture, issue 4916)
    if on_device(path) && started.elapsed() >= thumb_limit::LIMIT {
        log::warn!("thumbnail: a device's picture came after {:?}, of which finding the item took {found:?}", started.elapsed());
    }
    let r = hbitmap_to_bgra(hbmp, icon || folder);
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    if matches!(kind, Kind::Icon) {
        return r.map(|b| (fit_to(without_empty_border(b, size), size), None));
    }
    // A folder's preview is the folder drawn with its first pictures in it, on a transparent ground. For some folders (a hidden one,
    // some with programs' pictures in them) the shell hands it over with no alpha at all, and it came out as a black square with the
    // folder in it; for others it hands over a small icon in the middle of a big empty picture (see `is_folder_preview`). A new one
    // was asked for above (issue 4116: often only the copy Windows keeps is wrong), so such a folder gets its icon instead.
    if folder && !icon && r.as_ref().is_ok_and(|b| !is_folder_preview(b)) {
        let hbmp = get_icon()?;
        let r = hbitmap_to_bgra(hbmp, true);
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        return r.map(|b| (b, None));
    }
    // Windows turns a JPEG's thumbnail upright but not a TIFF's.
    // (`CachedThumbnail` is for files that are not on this PC: a look into one would download it)
    if !icon && !matches!(kind, Kind::CachedThumbnail) && is_tiff(path) {
        return r.map(|b| (crate::look::decode::tiff_upright(path, b), shell_source(icon)));
    }
    r.map(|b| (b, shell_source(icon)))
}

/// Whether a synced file's data is on this PC: a picture forced out of one that is only online could download it.
fn on_this_pc(path: &Path) -> bool {
    use rf_core::entry::attrs;
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & (attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS) == 0)
}

/// A synced file's thumbnail extracted by its registered provider, ignoring Windows' shared thumbnail cache.
fn fresh_sync_root_thumbnail(factory: &IShellItemImageFactory, size: u32) -> Option<Bgra> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{IShellItem, IThumbnailCache, LocalThumbnailCache, WTS_FORCEEXTRACTION};
    use windows::core::Interface;

    let item: IShellItem = factory.cast().ok()?;
    let mut shared = None;
    // SAFETY: COM is initialized on this worker thread; shared stays alive until its bitmap has been read.
    unsafe {
        let cache: IThumbnailCache = CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER).ok()?;
        cache.GetThumbnail(&item, size, WTS_FORCEEXTRACTION, Some(&mut shared), None, None).ok()?;
    }
    let shared = shared?;
    // SAFETY: the bitmap belongs to shared, which remains alive through the read; it must not be deleted here.
    hbitmap_to_bgra(unsafe { shared.GetSharedBitmap() }.ok()?, false).ok()
}

fn shell_source(icon: bool) -> Option<PictureSource> {
    (!icon).then_some(PictureSource::Thumbnail)
}

#[cfg(test)]
mod source_tests {
    /// Issue 7439. This PC's own disk through its share stands for a network folder; where the account may not open that, nothing is tried.
    #[test]
    fn a_thumbnail_on_the_network_leaves_no_file_behind_and_the_folder_free() {
        let dir = std::env::temp_dir().join(format!("rf-net-thumb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.to_string_lossy().into_owned();
        let share = std::path::PathBuf::from(format!(r"\\localhost\{}${}", &local[..1], &local[2..]));
        if local.as_bytes().get(1) != Some(&b':') || std::fs::read_dir(&share).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        // (a BMP needs no encoder: 400 x 300, 24 bit, one colour)
        let (w, h) = (400u32, 300u32);
        let mut bmp = Vec::new();
        bmp.extend(b"BM");
        for v in [54 + w * h * 3, 0, 54, 40, w, h, 1 | 24 << 16, 0, w * h * 3, 0, 0, 0, 0] {
            bmp.extend(v.to_le_bytes());
        }
        bmp.extend([40u8, 120, 200].repeat((w * h) as usize));
        std::fs::write(dir.join("a.bmp"), &bmp).unwrap();
        let (picture, source) = super::shell_image(&share.join("a.bmp"), 256, super::Kind::Thumbnail).unwrap();
        assert_eq!(source, Some(super::PictureSource::Thumbnail));
        assert_eq!((picture.width, picture.height), (256, 192));
        assert_eq!(picture.data[picture.data.len() / 2 + 512..][..4], [40, 120, 200, 255]);
        assert!(super::picture_only_shell(&share.join("a.bmp"), 256).is_some());
        std::thread::sleep(std::time::Duration::from_secs(3));
        assert!(!dir.join("Thumbs.db").exists());
        let moved = dir.with_extension("moved");
        std::fs::rename(&dir, &moved).expect("nothing holds the folder");
        let _ = std::fs::remove_dir_all(&moved);
    }

    #[test]
    fn a_shell_icon_is_never_a_photo_even_after_a_thumbnail_request() {
        assert_eq!(super::shell_source(true), None);
        assert_eq!(super::shell_source(false), Some(super::PictureSource::Thumbnail));
    }
}

/// The thumbnail of a file on the network, which Windows is told not to keep. It keeps those in a `Thumbs.db` in the file's own folder,
/// and the process that asked (this one) holds that file open: the folder could then not be renamed or deleted (issue 7439; measured on a
/// share: refused for as long as the test ran, 40 s, and not at all without the file). One that is there already is still read.
/// (A folder's preview is another matter: see [`network_folder`].)
fn unkept_thumbnail(factory: &IShellItemImageFactory, size: u32) -> windows::core::Result<HBITMAP> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{IShellItem, IThumbnailCache, LocalThumbnailCache, WTS_EXTRACTDONOTCACHE};
    use windows::core::Interface;
    let item: IShellItem = factory.cast()?;
    let mut shared = None;
    // SAFETY: COM is up on this thread (both callers), and `shared` outlives the call that fills it. `Detach` hands the bitmap over (a
    // copy when somebody else holds it too): the caller deletes it, as it does one of `GetImage`.
    unsafe {
        let cache: IThumbnailCache = CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER)?;
        cache.GetThumbnail(&item, size, WTS_EXTRACTDONOTCACHE, Some(&mut shared), None, None)?;
        shared.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?.Detach()
    }
}

/// A folder's preview made anew, not taken from the copy Windows keeps. The new one takes that copy's place, so the next request (and
/// the next start) gets it at once. `None` when the new one is no preview either ([`is_folder_preview`]).
fn remade_folder_preview(factory: &IShellItemImageFactory, size: u32) -> Option<Bgra> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{IShellItem, IThumbnailCache, LocalThumbnailCache, WTS_FORCEEXTRACTION};
    use windows::core::Interface;
    let item: IShellItem = factory.cast().ok()?;
    let mut shared = None;
    // SAFETY: COM is up on this thread (`shell_image`), and `shared` outlives the call that fills it.
    unsafe {
        let cache: IThumbnailCache = CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER).ok()?;
        cache.GetThumbnail(&item, size, WTS_FORCEEXTRACTION, Some(&mut shared), None, None).ok()?;
    }
    let shared = shared?;
    // SAFETY: the bitmap stays `shared`'s, which is alive until it was read, and it is not deleted here.
    let b = hbitmap_to_bgra(unsafe { shared.GetSharedBitmap() }.ok()?, true).ok()?;
    is_folder_preview(&b).then_some(b)
}

/// Whether a picture the shell gave when asked for a folder's preview is one: the folder drawn large, on a see-through ground.
/// Two answers are not. One has no see-through pixel at all (the black square of the comment in `get_image`). The other is a
/// small icon in the middle of a big empty picture: measured on a folder that holds only folders (2026-12-18), whose row in Details
/// showed a yellow dot a few pixels wide next to its neighbours' folders; rustyfiles' kept picture of it was 32 x 32 with 91 % of
/// it see-through, the shrunk copy of such an answer (asked again later, the shell gave the black square for the same folder).
/// A real preview fills 224 of its 256 pixels; anything drawn in less than half of the picture's longer side is not one. Pure.
fn is_folder_preview(b: &Bgra) -> bool {
    let (w, h) = (b.width as usize, b.height as usize);
    if w == 0 || h == 0 || b.data.len() != w * h * 4 {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    let mut see_through = false;
    for (i, p) in b.data.chunks_exact(4).enumerate() {
        if p[3] != 255 {
            see_through = true;
        }
        // (a faint rim of a shadow is not what is drawn)
        if p[3] > 16 {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if !see_through || x1 < x0 || y1 < y0 {
        return false;
    }
    (x1 - x0 + 1).max(y1 - y0 + 1) * 2 >= w.max(h)
}

/// A program whose icon has only small pictures in it (32 or 48 px, some games) is answered with that small picture alone in the
/// middle of a big empty one, and it was drawn as a dot among full sized icons (a Discord report with Squad's in the search). The
/// empty border is cut off, but never so far that the picture is stretched to more than twice its own pixels at `size`: it would only
/// be a blur then. A picture that fills half of its square or more is handed back as it is, and so is a small one (its border is
/// drawn on purpose). Pure.
fn without_empty_border(b: Bgra, size: u32) -> Bgra {
    let (w, h) = (b.width as usize, b.height as usize);
    if w != h || w < 96 || b.data.len() != w * h * 4 {
        return b;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for (i, p) in b.data.chunks_exact(4).enumerate() {
        if p[3] > 16 {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x1 < x0 || y1 < y0 {
        return b;
    }
    let drawn = (x1 - x0 + 1).max(y1 - y0 + 1);
    // (the sizes a program's small icon comes in; a bigger one is not what this is about)
    let Some(frame) = [16, 24, 32, 48, 64].into_iter().find(|&f| f >= drawn) else { return b };
    let side = frame.max(size as usize / 2);
    if side * 2 > w {
        return b;
    }
    // the cut square lies around the middle of what is drawn, and inside the picture
    let from = |lo: usize, hi: usize| ((lo + hi + 1) / 2).saturating_sub(side / 2).min(w - side);
    let (left, top) = (from(x0, x1), from(y0, y1));
    let mut data = Vec::with_capacity(side * side * 4);
    for y in top..top + side {
        let row = (y * w + left) * 4;
        data.extend_from_slice(&b.data[row..row + side * 4]);
    }
    Bgra { width: side as u32, height: side as u32, data }
}

/// A cloud placeholder's picture without reading the file (issue 1745). Blocking, so only from a worker (see [`get_image`]).
///
/// First the picture Windows already keeps in its thumbnail cache (`SIIGBF_INCACHEONLY`: File Explorer made it before): that never
/// reaches the file. Then the thumbnail handler the sync root's provider registered (OneDrive does), asked directly: it fetches the
/// picture the provider keeps on its server into that cache, and the file stays in the cloud. The shell's own
/// call cannot do this: for a file that is not on this PC it answers `WTS_E_DATAFILEUNAVAILABLE` without asking the provider. A file
/// under a root without such a handler keeps its icon.
fn cloud_picture(path: &Path, size: u32) -> Option<Bgra> {
    use windows::Win32::Graphics::Gdi::HBITMAP;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{IInitializeWithItem, IShellItem, IThumbnailProvider, WTS_ALPHATYPE};
    use windows::core::Interface;
    ensure_com();
    let w = wide(path);
    let started = std::time::Instant::now();
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.ok()?;
    let sz = SIZE { cx: size as i32, cy: size as i32 };
    let in_cache = SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0 | SIIGBF_INCACHEONLY.0);
    let from_cache = || -> Option<Bgra> {
        let hbmp = unsafe { factory.GetImage(sz, in_cache) }.ok()?;
        let r = hbitmap_to_bgra(hbmp, false).ok();
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        r
    };
    if let Some(b) = from_cache() {
        log::debug!("cloud picture: {} from Windows' cache after {:?}", path.display(), started.elapsed());
        return Some(b);
    }
    log::debug!("cloud picture: {} not in Windows' cache", path.display());
    let Some(clsid) = crate::syncroots::thumbnail_provider(path) else {
        log::debug!("cloud picture: no thumbnail provider for {}, its icon stays", path.display());
        return None;
    };
    let provider = || -> windows::core::Result<HBITMAP> {
        let item: IShellItem = factory.cast()?;
        let handler: IThumbnailProvider = unsafe { CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER) }?;
        // (read only: STGM_READ)
        unsafe { handler.cast::<IInitializeWithItem>()?.Initialize(&item, 0) }?;
        let (mut hbmp, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
        unsafe { handler.GetThumbnail(size, &mut hbmp, &mut alpha) }?;
        Ok(hbmp)
    };
    // The handler answers E_PENDING (issue 1745: every answer of OneDrive's was this): it has started to fetch the picture from
    // the provider's server, and it hands it to Windows' thumbnail cache, not to us. So the cache is asked again a few times, less
    // often each time, and the handler with it; well within `thumb_limit::LIMIT`. A picture that comes later is there the next time.
    // (E_PENDING: its constant lives in the Urlmon bindings, which the workspace does not build)
    const E_PENDING: windows::core::HRESULT = windows::core::HRESULT(0x8000000A_u32 as i32);
    let mut answer = provider();
    for wait_ms in [250, 500, 1000, 1500, 2000] {
        if !answer.as_ref().is_err_and(|e| e.code() == E_PENDING) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        if let Some(b) = from_cache() {
            log::debug!("cloud picture: {} from Windows' cache, as the provider put it there, after {:?}", path.display(), started.elapsed());
            return Some(b);
        }
        answer = provider();
    }
    match answer {
        Ok(hbmp) if !hbmp.is_invalid() => {
            let r = hbitmap_to_bgra(hbmp, false).ok();
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
            }
            log::debug!("cloud picture: {} from the provider after {:?}", path.display(), started.elapsed());
            r
        }
        Ok(_) => None,
        Err(e) => {
            log::debug!("cloud picture: {}: the provider gave no picture ({e}) after {:?}", path.display(), started.elapsed());
            None
        }
    }
}

/// The picture types every PC can show, which our own decoders read without Windows' codecs. Pure.
fn is_common_picture(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["jpg", "jpeg", "jfif", "png", "bmp", "gif", "webp", "tif", "tiff"].iter().any(|x| e.eq_ignore_ascii_case(x))
    })
}

pub(crate) fn is_tiff(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
}

/// The sizes icons come in (Windows' image lists and the usual .ico sizes): an icon asked at another size is asked at the next one up.
const ICON_STEPS: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

/// The size a thumbnail is asked of the shell at. A folder preview is asked at 256 px at the least so it keeps its
/// see through ground at every tile size (issue 2495). Every other picture is asked at the size wanted. Pure.
fn thumbnail_ask_px(size: u32, folder: bool) -> u32 {
    if folder { size.max(256) } else { size }
}

/// The icon size to ask the shell for, for a picture `size` px big.
fn icon_step(size: u32) -> u32 {
    ICON_STEPS.iter().copied().find(|&s| s >= size).unwrap_or(size)
}

/// How many pixels of a picture are kept (its longer side), for a request of `size` that may name its box (`fit`).
///
/// The box's own pixels when the asker knows them. Otherwise up to three times what was asked: the askers that give their size in
/// the interface's pixels count on a bigger picture to stay sharp on a scaled display (three times covers 300 %, and leaves
/// Windows' usual 256 px thumbnails alone for anything asked at 86 px and up), but not on ANY size. The first time a video's
/// thumbnail is made, Windows hands back the frame it took, 1280 x 720 and 3.6 MB for a request of 144 px (measured on four new
/// videos; asked a second time it gives 256 x 144). A screenful of those filled the 64 MB the pictures may take, the ones in
/// view were thrown out and asked for again, and the tiles went back to their icons and to their pictures over and over until
/// each had been asked for twice (a Discord report on 1.0.0: "thumbnails ... keep switching back to the file icon").
fn kept_px(size: u32, fit: Option<u32>) -> u32 {
    fit.unwrap_or(size.saturating_mul(3))
}

/// A picture that came out bigger than its box on the screen, made to fit `size` (its longer side); any other is handed back as it
/// is. Done for the requests that name their box's pixels (`Request::fit`), on the worker's thread.
///
/// The shell may answer with more pixels than asked (`SIIGBF_BIGGERSIZEOK`), and for a folder's preview it always does: 256 x 256,
/// whatever the size. Such a picture went to the screen as it was and the graphics card squeezed it into the tile, from four
/// neighbouring pixels a point and nothing else: jagged at 100 % (256 into 96) and soft at 175 % (256 into 168), "blurred and
/// pixelated" in the report (issue 253). Here, on the worker's thread, every pixel of the result is the weighted mean of all the
/// pixels it stands for, and the tile then draws it one to one.
///
/// The mean is taken with the colours weighted by their alpha: a transparent pixel's colour is black, and it would darken the
/// picture's edge otherwise.
fn fit_to(b: Bgra, size: u32) -> Bgra {
    let longest = b.width.max(b.height);
    if size == 0 || longest <= size || b.data.len() != (b.width as usize) * (b.height as usize) * 4 {
        return b;
    }
    let side = |v: u32| ((v as u64 * size as u64 + longest as u64 / 2) / longest as u64).max(1) as u32;
    let (w, h) = (side(b.width), side(b.height));
    let mut data = b.data;
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 255 {
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
    }
    let Some(src) = image::RgbaImage::from_raw(b.width, b.height, data) else { return Bgra { width: 0, height: 0, data: Vec::new() } };
    let mut data = image::imageops::resize(&src, w, h, image::imageops::FilterType::CatmullRom).into_raw();
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            p[0] = ((p[0] as u32 * 255 + a / 2) / a).min(255) as u8;
            p[1] = ((p[1] as u32 * 255 + a / 2) / a).min(255) as u8;
            p[2] = ((p[2] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
    Bgra { width: w, height: h, data }
}

/// The file's own picture only (a song's cover art, a video's frame), never its type's icon: `None` when it has none. Blocking.
pub fn picture_only(path: &Path, size: u32) -> Option<Bgra> {
    keep_gdiplus_alive();
    // (a provider that never answers must not hold the preview's lane for good either: as in `get_image`)
    let p = path.to_path_buf();
    thumb_limit::run(path, move || picture_only_shell(&p, size)).ok().flatten()
}

fn picture_only_shell(path: &Path, size: u32) -> Option<Bgra> {
    ensure_com();
    let w = wide(path);
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.ok()?;
    let sz = SIZE { cx: size as i32, cy: size as i32 };
    let hbmp = if crate::drives::is_network_path(path) {
        unkept_thumbnail(&factory, size)
    } else {
        unsafe { factory.GetImage(sz, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0)) }
    }
    .ok()?;
    let r = hbitmap_to_bgra(hbmp, false).ok();
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    r
}

/// How many bytes a 32-bit picture takes; `None` for one past 1 GB. A thumbnail handler can hand over any size, and in 32 bits the
/// product wrapped to a small buffer that Windows then wrote past (reported privately).
pub(crate) fn bgra_bytes(w: u32, h: u32) -> Option<usize> {
    (w as usize).checked_mul(h as usize)?.checked_mul(4).filter(|n| *n <= 1 << 30)
}

fn hbitmap_to_bgra(hbmp: HBITMAP, icon_or_folder: bool) -> anyhow::Result<Bgra> {
    unsafe {
        let mut ds = DIBSECTION::default();
        let n = GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<DIBSECTION>() as i32, Some(&mut ds as *mut _ as *mut _));
        anyhow::ensure!(n as usize >= std::mem::size_of::<BITMAP>(), "GetObject failed");
        let bm = ds.dsBm;
        // (`bmBits` is null for a bitmap that came from another process, issue 8080: `GetDIBits` below reads that one as well)
        anyhow::ensure!(bm.bmBitsPixel == 32, "unsupported bitmap");
        let w = bm.bmWidth as u32;
        let h = bm.bmHeight.unsigned_abs();
        // Let GDI hand the rows over top-down: the DIB's own row order can't be trusted (for
        // EXIF-rotated photos the shell returns a top-down section that GetObject reports as
        // bottom-up, which turned those thumbnails upside down).
        let mut data = vec![0u8; bgra_bytes(w, h).ok_or_else(|| anyhow::anyhow!("picture of {w} x {h}"))?];
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbmp, 0, h, Some(data.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        anyhow::ensure!(lines as u32 == h, "GetDIBits failed");
        shell_alpha(&mut data, icon_or_folder);
        Ok(Bgra { width: w, height: h, data })
    }
}

/// Windows can give icons and folder previews in straight alpha already. At 48 px the Recycle Bin had
/// 996 translucent pixels with a channel above alpha, impossible for premultiplied colour. Dividing again
/// bleached the edges. Decide for the whole bitmap, including darker pixels that don't give it away.
fn shell_alpha(data: &mut [u8], icon_or_folder: bool) {
    if !data.chunks_exact(4).any(|p| p[3] != 0) {
        // Opaque thumbnails often come with alpha = 0.
        for p in data.chunks_exact_mut(4) {
            p[3] = 255;
        }
        return;
    }
    if icon_or_folder && data.chunks_exact(4).any(|p| p[3] != 0 && p[0].max(p[1]).max(p[2]) > p[3]) {
        return;
    }
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            p[0] = ((p[0] as u32 * 255 + a / 2) / a).min(255) as u8;
            p[1] = ((p[1] as u32 * 255 + a / 2) / a).min(255) as u8;
            p[2] = ((p[2] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

/// Whether a folder with these attributes can have an icon of its own. The shell looks into a folder's `desktop.ini` (an icon the
/// user chose under Properties > Customize, the pictures of Downloads, Documents and the like) only when the folder is read-only or
/// a system folder: that is how Windows marks a customised folder. Such a folder is asked for its own icon; every other folder shares
/// one picture. (A user on Discord, 2026-11-14: "there is an option to make folder icons ... in this new app the folder icons are
/// gone": all folders shared the one picture.)
pub fn folder_has_own_icon(attrs: u32) -> bool {
    const READONLY: u32 = 0x1;
    const SYSTEM: u32 = 0x4;
    attrs & (READONLY | SYSTEM) != 0
}

/// Maximum size of a `.url` shortcut file read when extracting its `IconFile` (guards against bogus huge `.url` files).
const MAX_URL_ICON_FILE_BYTES: u64 = 64 * 1024;

/// Parses `IconFile` and optional `IconIndex` (default 0) from the `[InternetShortcut]` section of a `.url` file (issue 6472).
///
/// Ignores comments (`;`, `#`) and other sections, strips surrounding quotes from `IconFile`, and returns `None` when
/// `IconFile` is missing or empty.
fn parse_url_icon(text: &str) -> Option<(String, i32)> {
    let mut in_section = false;
    let mut icon_file: Option<String> = None;
    let mut icon_index: i32 = 0;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line[1..line.len() - 1].trim().eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("IconFile") {
            let cleaned = val.trim_matches('"').trim();
            if !cleaned.is_empty() {
                icon_file = Some(cleaned.to_string());
            }
        } else if key.eq_ignore_ascii_case("IconIndex")
            && let Ok(idx) = val.parse::<i32>()
        {
            icon_index = idx;
        }
    }
    icon_file.map(|f| (f, icon_index))
}

/// Resolves a `.url` shortcut's `IconFile` path safely relative to `url_path` (issue 6472).
///
/// Expands environment variables only through the allowlisted `folder_custom::expand_env` list, rejects URL schemes and
/// remote UNC/device paths on another computer via `folder_custom::icon_on_another_computer`, and resolves relative paths
/// against `url_path.parent()`.
fn resolve_url_icon_path(url_path: &Path, raw_icon_file: &str) -> Option<PathBuf> {
    let trimmed = raw_icon_file.trim().trim_matches('"').trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return None;
    }
    let expanded = crate::folder_custom::expand_env(trimmed);
    let candidate = PathBuf::from(&expanded);
    let resolved = if candidate.is_relative() {
        url_path.parent()?.join(candidate)
    } else {
        candidate
    };
    if crate::folder_custom::icon_on_another_computer(&resolved, Some(url_path)) {
        return None;
    }
    Some(resolved)
}

/// Loads a `.url` shortcut's local `IconFile` directly at `icon_step(size)` without shell framing (issue 6472).
///
/// Returns `None` if either the `.url` or its `IconFile` is an online-only cloud placeholder (so it is never hydrated),
/// if the `.url` has no local `IconFile`, exceeds [`MAX_URL_ICON_FILE_BYTES`], points to another computer, or fails to
/// decode, so callers fall back cleanly to `shell_image`.
fn url_icon(path: &Path, size: u32) -> Option<Bgra> {
    if is_online_only_path(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_URL_ICON_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let text = crate::localized::decode_with_codepage(&bytes, crate::encoding::legacy_ansi_codepage());
    let (raw_file, index) = parse_url_icon(&text)?;
    let icon_path = resolve_url_icon_path(path, &raw_file)?;
    if is_online_only_path(&icon_path) {
        return None;
    }
    crate::dock::iconload::extract_icon_file(&icon_path, index, icon_step(size))
}

/// Extensions whose icon differs per file. They must not be cached by extension. CorelDRAW gives each CDR file a picture of its own design as its icon (issue 1966). Cached by extension the first design stood for every CDR file.
/// A type that says so in the registry is one too (issue 2692: Cimatron `.elt` files each carry an icon of their own, and the first
/// one stood for all of them).
pub fn has_unique_icon(ext: &str) -> bool {
    // One blank shell icon must not stand for every installer of that type (issue 6436).
    matches!(ext, "exe" | "msi" | "appinstaller" | "lnk" | "ico" | "url" | "cur" | "ani" | "scr" | "cpl" | "msc" | "appref-ms" | "website" | "cdr") || registered_per_file_icon(ext)
}

/// Whether a type's registered `DefaultIcon` is `%1` (the file itself holds its icon, as an .exe does), or a program registered an
/// icon handler for it (`ShellEx\IconHandler`, asked for each file). Read once for each extension and kept until a default app
/// changes ([`forget_icon_registrations`]). A type with neither keeps one shared icon for all its files, as before.
fn registered_per_file_icon(ext: &str) -> bool {
    if ext.is_empty() || ext.len() > 32 || !ext.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '+' | '~')) {
        return false;
    }
    if let Some(&known) = PER_FILE_ICON.lock().get_or_insert_with(Default::default).get(ext) {
        return known;
    }
    // (asked outside the lock, as `has_provider` does)
    let found = icon_registration(ext);
    PER_FILE_ICON.lock().get_or_insert_with(Default::default).insert(ext.to_string(), found);
    found
}

/// [`registered_per_file_icon`]'s answers.
static PER_FILE_ICON: Mutex<Option<std::collections::HashMap<String, bool>>> = Mutex::new(None);

/// Cached fallback `(icon_file, index)` per lower-case extension for types without `UserChoice` (#3766).
static FALLBACK_TYPE_ICON: Mutex<Option<std::collections::HashMap<String, Option<(PathBuf, i32)>>>> = Mutex::new(None);

/// A default app changed: whether a type's files have icons of their own is read again (the new app may give them one).
pub fn forget_icon_registrations() {
    *PER_FILE_ICON.lock() = None;
    *FALLBACK_TYPE_ICON.lock() = None;
}

/// Registry and shell-association reads needed by [`resolve_fallback_icon_with`] (#3766), isolated behind a trait so unit
/// tests can verify every branch without mutating the live registry.
trait FallbackReg {
    fn hkcu_string(&self, subkey: &str, value: &str) -> Option<String>;
    fn hkcr_string(&self, subkey: &str, value: &str) -> Option<String>;
    fn hkcr_key_exists(&self, subkey: &str) -> bool;
    fn assoc_default_icon(&self, ext: &str) -> Option<String>;
}

struct WindowsFallbackReg;

impl FallbackReg for WindowsFallbackReg {
    fn hkcu_string(&self, subkey: &str, value: &str) -> Option<String> {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        crate::bench::reg_string(HKEY_CURRENT_USER, subkey, value)
            .map(|s| s.split('\0').next().unwrap_or("").to_string())
    }

    fn hkcr_string(&self, subkey: &str, value: &str) -> Option<String> {
        use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
        crate::bench::reg_string(HKEY_CLASSES_ROOT, subkey, value)
            .map(|s| s.split('\0').next().unwrap_or("").to_string())
    }

    fn hkcr_key_exists(&self, subkey: &str) -> bool {
        windows_registry::CLASSES_ROOT.open(subkey).is_ok()
    }

    fn assoc_default_icon(&self, ext: &str) -> Option<String> {
        use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_DEFAULTICON, AssocQueryStringW};
        let dotted = wide(&format!(".{ext}"));
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        // SAFETY: `dotted` ends in a zero and `len` is the buffer's size in characters.
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_DEFAULTICON,
                PCWSTR(dotted.as_ptr()),
                PCWSTR::null(),
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (hr == windows::Win32::Foundation::S_OK && end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
    }
}

/// Splits a `DefaultIcon` string into `(raw_path, icon_index)` handling quoted paths (`"C:\a.dll",0`, `"C:\a.dll,0"`,
/// `"C:\a,b\c.dll",-5`), unquoted paths, negative resource IDs, and missing indices (default `0`). Pure (#3766).
fn split_icon_spec(raw: &str) -> Option<(&str, i32)> {
    let trimmed = raw.split('\0').next().unwrap_or("").trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(close) = rest.find('"') {
            let inside = rest[..close].trim();
            let after = rest[close + 1..].trim();
            if inside.is_empty() {
                return None;
            }
            if after.is_empty() {
                if let Some((left, right)) = inside.rsplit_once(',')
                    && let Ok(idx) = right.trim().parse::<i32>()
                {
                    let p = left.trim();
                    return (!p.is_empty()).then_some((p, idx));
                }
                return Some((inside, 0));
            }
            if let Some(idx_str) = after.strip_prefix(',') {
                let idx_str = idx_str.trim();
                let idx = if idx_str.is_empty() { 0 } else { idx_str.parse::<i32>().ok()? };
                return Some((inside, idx));
            }
            return None;
        }
    }
    if let Some((left, right)) = trimmed.rsplit_once(',')
        && let Ok(idx) = right.trim().parse::<i32>()
    {
        let p = left.trim().trim_matches('"').trim();
        return (!p.is_empty()).then_some((p, idx));
    }
    let p = trimmed.trim_matches('"').trim();
    (!p.is_empty()).then_some((p, 0))
}

/// Whether `(path, index)` is one of Windows' generic document icons that the shell falls back to when no `UserChoice`
/// is set (#3766). Pure.
fn is_generic_icon(path: &Path, index: i32) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).map(|n| n.to_ascii_lowercase());
    matches!((name.as_deref(), index), (Some("shell32.dll"), 0 | -1) | (Some("imageres.dll"), -2 | 1))
}

/// Whether a raw `DefaultIcon` string resolves to one of Windows' generic document icons (#3766).
fn is_generic_icon_spec(raw: &str) -> bool {
    let Some((path, index)) = split_icon_spec(raw) else { return false };
    let expanded = crate::folder_custom::expand_env(path);
    is_generic_icon(Path::new(&expanded), index)
}

/// Parses a registry `DefaultIcon` string into a safe local `(PathBuf, index)` (#3766).
///
/// Rejects empty values, per-file `%1` specs, indirect `@...` resource strings, generic Windows document icons, URL
/// schemes, and remote UNC/device paths. Expands allowlisted environment variables (`%SystemRoot%`, `%ProgramFiles%`,
/// etc.) and resolves bare system DLL names (such as `zipfldr.dll,-101`) under `%SystemRoot%\System32`.
fn parse_default_icon(raw: &str) -> Option<(PathBuf, i32)> {
    let trimmed = raw.split('\0').next().unwrap_or("").trim();
    if trimmed.is_empty() || is_file_icon_value(trimmed) {
        return None;
    }
    if trimmed.starts_with('@') || trimmed.trim_matches('"').trim().starts_with('@') {
        return None;
    }
    let (raw_path, index) = split_icon_spec(trimmed)?;
    if is_file_icon_value(raw_path) || raw_path.starts_with('@') || raw_path.contains("://") {
        return None;
    }
    let expanded = crate::folder_custom::expand_env(raw_path);
    if expanded.is_empty() || expanded.contains("://") {
        return None;
    }
    let mut path = PathBuf::from(&expanded);
    if crate::folder_custom::icon_on_another_computer(&path, None) {
        return None;
    }
    if is_generic_icon(&path, index) {
        return None;
    }
    // Bare system DLL names like `zipfldr.dll,-101` live in System32; resolve them explicitly instead of rejecting them.
    if !expanded.contains('\\') && !expanded.contains('/') && !expanded.contains(':') {
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        path = PathBuf::from(sysroot).join("System32").join(&expanded);
    }
    Some((path, index))
}

/// Resolves a fallback `(icon_file, index)` for a lower-case extension `ext` when `UserChoice` is absent and the shell
/// only offers a missing or generic icon (#3766).
///
/// WHY (#3766): When a program such as 7-Zip registers `HKCR\.<ext>` -> `<ProgId>` and `HKCR\<ProgId>\DefaultIcon`
/// without creating a `UserChoice` entry, `IShellItemImageFactory::GetImage` falls back to the generic white document
/// icon while File Explorer displays the ProgId's `DefaultIcon`.
fn resolve_fallback_icon_with(ext: &str, reg: &impl FallbackReg) -> Option<(PathBuf, i32)> {
    let file_exts = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.{ext}");
    if reg.hkcu_string(&format!(r"{file_exts}\UserChoice"), "ProgId").is_some_and(|s| !s.trim().is_empty()) {
        return None;
    }
    // Windows 11 24H2/26H2 (UCPD) stores the user's choice under `UserChoiceLatest\ProgId` (value `"ProgId"`).
    if reg.hkcu_string(&format!(r"{file_exts}\UserChoiceLatest\ProgId"), "ProgId").is_some_and(|s| !s.trim().is_empty()) {
        return None;
    }
    if let Some(assoc) = reg.assoc_default_icon(ext) {
        let trimmed = assoc.split('\0').next().unwrap_or("").trim();
        if !trimmed.is_empty() && (is_file_icon_value(trimmed) || !is_generic_icon_spec(trimmed)) {
            return None;
        }
    }
    if reg.hkcr_key_exists(&format!(r".{ext}\ShellEx\IconHandler")) {
        return None;
    }
    if let Some(prog_id) = reg.hkcr_string(&format!(".{ext}"), "").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        if reg.hkcr_key_exists(&format!(r"{prog_id}\ShellEx\IconHandler")) {
            return None;
        }
        if let Some(cur_ver) = reg.hkcr_string(&format!(r"{prog_id}\CurVer"), "").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            if reg.hkcr_key_exists(&format!(r"{cur_ver}\ShellEx\IconHandler")) {
                return None;
            }
            if let Some(raw) = reg.hkcr_string(&format!(r"{cur_ver}\DefaultIcon"), "").filter(|s| !s.trim().is_empty()) {
                if is_file_icon_value(&raw) {
                    return None;
                }
                if let Some(parsed) = parse_default_icon(&raw) {
                    return Some(parsed);
                }
            }
        }
        if let Some(raw) = reg.hkcr_string(&format!(r"{prog_id}\DefaultIcon"), "").filter(|s| !s.trim().is_empty()) {
            if is_file_icon_value(&raw) {
                return None;
            }
            if let Some(parsed) = parse_default_icon(&raw) {
                return Some(parsed);
            }
        }
    }
    if let Some(raw) = reg.hkcr_string(&format!(r".{ext}\DefaultIcon"), "").filter(|s| !s.trim().is_empty()) {
        if is_file_icon_value(&raw) {
            return None;
        }
        if let Some(parsed) = parse_default_icon(&raw) {
            return Some(parsed);
        }
    }
    None
}

/// Cached lookup of [`resolve_fallback_icon_with`] for a validated lower-case extension (#3766).
/// Registry queries run outside the mutex lock so workers never block each other.
fn fallback_icon_location(ext: &str) -> Option<(PathBuf, i32)> {
    if let Some(known) = FALLBACK_TYPE_ICON.lock().get_or_insert_with(Default::default).get(ext) {
        return known.clone();
    }
    let found = resolve_fallback_icon_with(ext, &WindowsFallbackReg);
    FALLBACK_TYPE_ICON.lock().get_or_insert_with(Default::default).insert(ext.to_string(), found.clone());
    found
}

/// Extracts and fits a fallback file-type icon for `path` when `UserChoice` is missing and the shell would only return a
/// generic icon (#3766). Returns `None` for directories, unique-icon extensions, types with `UserChoice` or a real shell
/// icon, or when extraction fails, so callers fall through cleanly to `IShellItemImageFactory::GetImage`.
fn fallback_type_icon(path: &Path, size: u32) -> Option<Bgra> {
    if path.is_dir() || path.to_str().is_some_and(|s| s.starts_with("::")) {
        return None;
    }
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 32 || !ext.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '+' | '~')) {
        return None;
    }
    if has_unique_icon(&ext) {
        return None;
    }
    let (icon_path, index) = fallback_icon_location(&ext)?;
    crate::dock::iconload::extract_icon_file(&icon_path, index, icon_step(size)).map(|b| fit_to(b, size))
}

/// Whether the text of a `DefaultIcon` value says that the icon is in the file itself: `%1`, with or without quotes or an icon index.
fn is_file_icon_value(text: &str) -> bool {
    let t = text.trim().trim_matches('"');
    let t = t.strip_prefix('@').unwrap_or(t);
    t == "%1" || t.strip_prefix("%1,").is_some_and(|i| i.trim().trim_start_matches('-').chars().all(|c| c.is_ascii_digit()))
}

fn icon_registration(ext: &str) -> bool {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR, ASSOCSTR_DEFAULTICON, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW};
    let dotted = wide(&format!(".{ext}"));
    let query = |what: ASSOCSTR, extra: Option<&[u16]>| -> Option<String> {
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let extra = extra.map_or(PCWSTR::null(), |e| PCWSTR(e.as_ptr()));
        // SAFETY: the strings end in a zero and `len` is the buffer's size in characters
        let hr = unsafe { AssocQueryStringW(ASSOCF_NONE, what, PCWSTR(dotted.as_ptr()), extra, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (hr == windows::Win32::Foundation::S_OK && end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
    };
    if query(ASSOCSTR_DEFAULTICON, None).is_some_and(|v| is_file_icon_value(&v)) {
        return true;
    }
    // IExtractIconW: the handler a program registered to give each file its icon
    query(ASSOCSTR_SHELLEXTENSION, Some(&wide("{000214FA-0000-0000-C000-000000000046}"))).is_some()
}

pub struct Request {
    pub key: u64,
    pub path: PathBuf,
    pub size: u32,
    pub kind: Kind,
    /// The picture the user is looking at right now (the preview pane's): see `ThumbPool` lanes.
    pub urgent: bool,
    /// Both sides of the preview pane's picture box in device pixels, when known.
    pub pane_bounds: Option<(u32, u32)>,
    /// The pixels the picture's box has on the screen, when the asker knows them: a picture that comes out bigger is made to fit
    /// them (`fit_to`). `None` leaves the picture as Windows gave it, which is what every asker that gives its size in the
    /// interface's own pixels counts on (on a scaled display the bigger picture is what keeps it sharp there).
    pub fit: Option<u32>,
    /// A per-file icon (a shortcut's, a program's, a `.url`'s) that may be kept in our thumbnail files (`make_or_read`).
    pub keep_icon: bool,
    /// If `path` turns out to be a folder, its icon is wanted and not the pictures in it (issue 4899). Asked of the worker: whoever
    /// draws a bookmark or a pin has only its path, and looking on the disk what it is could hold up the window.
    pub plain_folder: bool,
    /// The Recycle Bin's state when the picture was requested. None asks for the shell's current picture.
    pub recycle_full: Option<bool>,
    /// When it was handed to the pool (for `Response::waited`).
    queued: std::time::Instant,
}

impl Request {
    pub fn new(key: u64, path: PathBuf, size: u32, kind: Kind) -> Self {
        Self { key, path, size, kind, urgent: false, pane_bounds: None, fit: None, keep_icon: false, plain_folder: false, recycle_full: None, queued: std::time::Instant::now() }
    }
}

pub struct Response {
    pub key: u64,
    pub image: Option<Arc<Bgra>>,
    pub source: Option<PictureSource>,
    /// Request was discarded (backlog) — not a failure; may be retried.
    pub dropped: bool,
    /// How long the request stood in the queue, and how long making the picture took (zero when dropped).
    pub waited: std::time::Duration,
    pub took: std::time::Duration,
    /// Made by the lane of urgent requests.
    pub urgent: bool,
}

/// How many urgent requests may stand waiting. The preview pane asks for one picture and Quick Look (over it) for
/// another, so two are live at the same time; more than that is arrow-keying through files, and only the newest matter.
const URGENT_KEEP: usize = 2;

/// How many of the `waiting` urgent requests must go (the oldest) to make room for one more.
fn urgent_overflow(waiting: usize) -> usize {
    (waiting + 1).saturating_sub(URGENT_KEEP)
}

/// How many threads serve the lane. The pane's picture and Quick Look's are live together, and one file whose thumbnail
/// handler hangs (a share that does not answer) must not keep the other from being made.
const LANE_THREADS: usize = 2;

/// The picture of an urgent request. An ordinary picture file is decoded in this process (`pane_picture`) and not by the
/// shell: with every core of a 16-thread machine busy, the shell's way of making a 1920 x 1080 JPEG's thumbnail took 63 ms
/// to 2.5 s on a warm thread (up to 30 s on a lane thread while the list's workers made their tiles through the shell
/// at the same moment) and WIC's 12 ms; on an idle machine 23 to 75 ms and 9 ms. Everything else, and a file WIC cannot
/// read, is the shell's.
fn urgent_image(path: &Path, size: u32, kind: Kind, bounds: Option<(u32, u32)>) -> Option<Bgra> {
    // (not a cloud placeholder: decoding it would download it; `get_image` asks for its picture without reading it)
    // The shell's cached JPEG XL thumbnail can lose the frame's ICC profile (#4858).
    // Try the optional Windows codec here only, leaving list thumbnails and Compare alone.
    let jxl = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jxl"));
    if matches!(kind, Kind::Thumbnail) && (crate::pane_picture::handles(path) || jxl) && !is_online_only_path(path) {
        if let Ok((b, _)) = crate::pane_picture::decode_in(path, size, bounds) {
            return Some(b);
        }
    }
    None
}

/// The picture of a worker's request: from our own thumbnail files when they have it (`thumb_disk`), else made as always and,
/// when that cost something, written there for next time. Only thumbnails (not plain icons) and only what the disk cache
/// accepts (a file or a folder, not too big); anything wrong with the cache ends in making the picture the old way. A folder's
/// own picture is kept too (issue 1342).
///
/// A per-file icon (`keep_icon`) is kept too. WHY (the user's PC, 2026-12-11, rustyfiles as the shell): at every sign-in the desktop
/// asked the shell for all of its 124 shortcuts' icons again, while everything else was starting, and 109 of them still had none
/// 1.5 s after the shell host had started. Read back from a file, an icon costs well under a millisecond. A shortcut's icon can
/// change while the shortcut file does not (its program was updated), so an icon served from the file is made again once the
/// workers have nothing else to do (`REFRESH`), and the file then holds the new one: a changed icon is late by one start at most.
/// Normalised folder/file key for per-folder F5 refresh tracking (case-insensitive on Windows, without trailing slash).
fn refresh_path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    let trimmed = if s.len() > 3 { s.trim_end_matches(['\\', '/']) } else { s.as_ref() };
    trimmed.to_ascii_lowercase()
}

#[derive(Clone, Default)]
struct PictureRefresh {
    folder: u32,
    files: std::collections::HashMap<Arc<str>, u32>,
}

impl PictureRefresh {
    fn generation(&self, name: &str) -> u32 {
        self.files.get(name).copied().unwrap_or(self.folder)
    }
}

static REFRESHED: Mutex<Option<std::collections::HashMap<String, Arc<PictureRefresh>>>> = Mutex::new(None);
static REFRESH_EPOCH: AtomicU64 = AtomicU64::new(0);
/// How many folders [`REFRESHED`] remembers. Past that it starts anew and every folder counts as refreshed at that moment
/// ([`REFRESH_FLOOR`]): a picture made before it is made once more, and none that is out of date is shown.
const REFRESHED_LIMIT: usize = 4096;
static REFRESH_FLOOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
thread_local! {
    // Scrolling a folder reuses one snapshot without taking a lock or allocating per tile.
    static REFRESH_GEN_CACHE: RefCell<(u64, PathBuf, Option<Arc<PictureRefresh>>)> = const { RefCell::new((0, PathBuf::new(), None)) };
}
/// Requests `(normalised path, size, fit, kind)` already rebuilt for a given folder refresh generation so F5 forces a fresh
/// decode once without permanently bypassing the on-disk thumbnail cache on subsequent scrolls.
static REBUILT_FOR_GEN: Mutex<Option<std::collections::HashMap<(String, u32, u32, u8), u32>>> = Mutex::new(None);
const REBUILT_FOR_GEN_LIMIT: usize = 8192;

/// F5 in `dir`. Invalidates cached thumbnails and per-file icons for `dir` so images rewritten externally (even when
/// `Date Modified` is preserved, issue #4192) and replaced programs/shortcuts are decoded freshly from disk.
pub fn refresh_pictures_of(dir: &Path) {
    refresh_named_pictures(dir, &[]);
}

/// A watcher patch lists the exact names from the directory. An empty list means F5.
/// Bound the exceptions per folder by falling back to one folder refresh after a large batch.
pub fn refresh_named_pictures(dir: &Path, names: &[Arc<str>]) {
    let mut map = REFRESHED.lock();
    let map = map.get_or_insert_with(Default::default);
    let key = refresh_path_key(dir);
    if map.len() >= REFRESHED_LIMIT && !map.contains_key(&key) {
        map.clear();
        REFRESH_FLOOR.store((REFRESH_EPOCH.fetch_add(1, Ordering::Release).wrapping_add(1) as u32).max(1), Ordering::Release);
    }
    let folder = REFRESH_FLOOR.load(Ordering::Acquire);
    let entry = map.entry(key).or_insert_with(|| Arc::new(PictureRefresh { folder, ..Default::default() }));
    let generation = (REFRESH_EPOCH.fetch_add(1, Ordering::Release).wrapping_add(1) as u32).max(1);
    if names.is_empty() || entry.files.len() + names.len() > 1024 {
        *entry = Arc::new(PictureRefresh { folder: generation, ..Default::default() });
    } else {
        let state = Arc::make_mut(entry);
        state.files.extend(names.iter().map(|name| (name.clone(), generation)));
    }
}

pub fn refresh_generation(dir: &Path) -> u32 {
    picture_generation(dir, "")
}

pub fn picture_generation(dir: &Path, name: &str) -> u32 {
    let epoch = REFRESH_EPOCH.load(Ordering::Acquire);
    if epoch == 0 { return 0; }
    if let Ok(Some(cached)) = REFRESH_GEN_CACHE.try_with(|cell| {
        let c = cell.borrow();
        (c.0 == epoch && c.1.as_path() == dir).then(|| c.2.as_ref().map_or_else(|| REFRESH_FLOOR.load(Ordering::Acquire), |s| s.generation(name)))
    }) {
        return cached;
    }
    let (state, snap_epoch) = {
        let map = REFRESHED.lock();
        let snap = REFRESH_EPOCH.load(Ordering::Acquire);
        (map.as_ref().and_then(|m| m.get(&refresh_path_key(dir)).cloned()), snap)
    };
    let generation = state.as_ref().map_or_else(|| REFRESH_FLOOR.load(Ordering::Acquire), |s| s.generation(name));
    let _ = REFRESH_GEN_CACHE.try_with(|cell| {
        let mut c = cell.borrow_mut();
        c.0 = snap_epoch;
        c.1.clear();
        c.1.push(dir);
        c.2 = state;
    });
    generation
}

/// Whether `(path, size, fit, kind)` still needs a forced rebuild for `dir_gen`.
fn needs_rebuild_for_gen(path: &Path, size: u32, fit: u32, kind: u8, dir_gen: u32) -> bool {
    if dir_gen == 0 {
        return false;
    }
    let rk = (refresh_path_key(path), size, fit, kind);
    REBUILT_FOR_GEN.lock().as_ref().and_then(|m| m.get(&rk).copied()) != Some(dir_gen)
}

/// Marks `(path, size, fit, kind)` as rebuilt for `dir_gen`.
fn mark_rebuilt_for_gen(path: &Path, size: u32, fit: u32, kind: u8, dir_gen: u32) {
    let mut g = REBUILT_FOR_GEN.lock();
    let map = g.get_or_insert_with(Default::default);
    if map.len() >= REBUILT_FOR_GEN_LIMIT {
        map.clear();
    }
    map.insert((refresh_path_key(path), size, fit, kind), dir_gen);
}

/// Whether the file is a JPEG in CMYK (four colour parts), as print programs save it. Our own decoder turns those into RGB without
/// their colour profile, far too vivid; the shell reads the profile, so it is asked for them first (issue 7627). Reads the file's
/// header only.
fn four_colour_jpeg(path: &Path) -> bool {
    std::fs::File::open(path).ok().and_then(|f| jpeg_parts(&mut std::io::BufReader::new(f))) == Some(4)
}

/// How many colour parts a JPEG has, from its frame header; `None` for any other file.
fn jpeg_parts(r: &mut (impl std::io::Read + std::io::Seek)) -> Option<u8> {
    let mut two = [0u8; 2];
    r.read_exact(&mut two).ok()?;
    if two != [0xFF, 0xD8] {
        return None;
    }
    // (a real file has a few dozen parts before the frame header; a broken one must not be walked for ever)
    for _ in 0..1000 {
        r.read_exact(&mut two).ok()?;
        // (any number of FF may stand before a marker)
        while two[0] == 0xFF && two[1] == 0xFF {
            r.read_exact(&mut two[1..]).ok()?;
        }
        let [0xFF, marker] = two else { return None };
        match marker {
            0x01 | 0xD0..=0xD7 => continue,
            0xD8..=0xDA => return None,
            _ => {}
        }
        r.read_exact(&mut two).ok()?;
        let rest = u16::from_be_bytes(two).checked_sub(2)?;
        // (C4, C8 and CC are tables, not frame headers)
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let mut head = [0u8; 6];
            r.read_exact(&mut head).ok()?;
            return Some(head[5]);
        }
        r.seek(std::io::SeekFrom::Current(rest.into())).ok()?;
    }
    None
}

/// Decodes a picture directly from disk on a manual F5 refresh, bypassing Windows' thumbnail cache and any stale EXIF
/// embedded thumbnail for common image formats before falling back to [`get_image`].
fn remade_thumbnail(req: &Request) -> Option<Arc<Bgra>> {
    use windows::Win32::UI::Shell::{SHCNE_UPDATEITEM, SHCNF_FLUSHNOWAIT, SHCNF_PATHW, SHChangeNotify};
    let w = crate::wide::wide(&req.path);
    unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW | SHCNF_FLUSHNOWAIT, Some(w.as_ptr().cast()), None) };
    let direct = (!req.path.is_dir()
        && matches!(req.kind, Kind::Thumbnail | Kind::ThumbnailOnly)
        && is_common_picture(&req.path)
        && !four_colour_jpeg(&req.path))
        .then(|| crate::look::decode::own_picture_thumbnail(&req.path, req.size))
        .flatten();
    let made = direct.or_else(|| get_image(&req.path, req.size, req.kind).ok())?;
    Some(Arc::new(fit_to(made, kept_px(req.size, req.fit))))
}

/// Whether `name` is a file whose picture is its own (a program, an icon, a shortcut).
pub fn has_own_picture(name: &str) -> bool {
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| ["exe", "ico", "lnk", "url", "msi"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

// Pictures kept under 4 and 5 had the colours of straight-alpha icons divided by their alpha a second time.
// Pictures kept under 6 could be .url shortcut icons framed in a 1 px gray square by the shell above 48 px (issue 6472).
// (7 and 9 were earlier KEPT_FOLDER; 8 was an earlier KEPT_VIDEO; 11 is KEPT_FOLDER, 12 is KEPT_TIFF, 13 was an earlier KEPT_VIDEO, 14 is KEPT_VIDEO.)
const KEPT_ICON: u8 = 10;
// Folders kept under 7 could be the plain folder, where the shell had kept their preview without alpha (issue 4116).
// Folders kept under 9 could be Windows' copy from before the folder's files changed (issue 7296).
const KEPT_FOLDER: u8 = 11;
// Videos kept under 1 that start black had Windows' choice: the player's icon, or the same intro on every episode (issue 5878).
// Videos kept under 8 that start black lack the cover the file carries (issue 7677); under 13 all the others do.
const KEPT_VIDEO: u8 = 14;
// TIFFs kept under 1 lay as the pixels do in the file, without its orientation.
const KEPT_TIFF: u8 = 12;

/// Whether `path` has the name of a video our own engine makes the picture of (`rustdecoder::container::EXTENSIONS`).
fn is_video_name(path: &Path) -> bool {
    const EXTS: [&str; 17] = ["mp4", "m4v", "mov", "3gp", "3g2", "lrf", "mkv", "webm", "ts", "m2ts", "mts", "avi", "mpg", "mpeg", "m2v", "vob", "mxf"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// The picture of a refreshed program or shortcut: Windows is told the file changed, and a program's icon is read from the
/// file itself.
fn remade(req: &Request) -> Option<Arc<Bgra>> {
    use windows::Win32::UI::Shell::{SHCNE_UPDATEITEM, SHCNF_FLUSHNOWAIT, SHCNF_PATHW, SHChangeNotify};
    let w = crate::wide::wide(&req.path);
    unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW | SHCNF_FLUSHNOWAIT, Some(w.as_ptr().cast()), None) };
    let ext = req.path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let from_file = (ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("ico"))
        .then(|| crate::dock::icons::extract_resource(&req.path, 0, req.size))
        .flatten();
    let made = from_file.or_else(|| get_image(&req.path, req.size, req.kind).ok())?;
    let made = Arc::new(fit_to(made, kept_px(req.size, req.fit)));
    let kind = if matches!(req.kind, Kind::Icon) { KEPT_ICON } else { 1 };
    if let Some((store, key)) = crate::thumb_disk::key_for(&req.path, req.size, req.fit.unwrap_or(0), kind) {
        crate::thumb_disk::put_later(store, key, made.clone());
    }
    Some(made)
}

fn make_or_read(req: &Request) -> Option<Arc<Bgra>> {
    make_or_read_with_cache(req, |path, size, fit, kind| crate::thumb_disk::key_for(path, size, fit, kind))
}

/// Shared implementation of [`make_or_read`] accepting a disk-cache lookup closure so tests can exercise F5 cache bypass
/// against an isolated [`crate::thumb_disk::Store`] without mutating the process-wide store.
fn make_or_read_with_cache(
    req: &Request,
    disk_key: impl FnOnce(&Path, u32, u32, u8) -> Option<(Arc<crate::thumb_disk::Store>, crate::thumb_disk::Key)>,
) -> Option<Arc<Bgra>> {
    if req.plain_folder && req.path.is_dir() {
        return get_image(&req.path, req.size, Kind::Icon).ok().map(|b| Arc::new(fit_to(b, kept_px(req.size, req.fit))));
    }
    let make = || get_image(&req.path, req.size, req.kind).ok().map(|b| Arc::new(fit_to(b, kept_px(req.size, req.fit))));
    if let Some(full) = req.recycle_full {
        // The shell can still show the previous state (issue 887). Like the Dock, ask for the user's
        // full or empty picture directly, or that old picture stays cached under the new state.
        if let Some(crate::dock::IconSource::Resource { file, index }) = crate::dock::model::recycle_bin_icon(full)
            && !crate::folder_custom::icon_on_another_computer(&file, None)
            && let Some(b) = crate::dock::icons::extract_resource(&file, index, req.size)
        {
            return Some(Arc::new(fit_to(b, kept_px(req.size, req.fit))));
        }
        return make();
    }
    // A cloud placeholder's picture is not kept in our files: Windows keeps the provider's picture itself, and the type's icon it
    // falls back to would stay there under the same key once the file is downloaded (a download changes neither its size nor its
    // time).
    if matches!(req.kind, Kind::Cloud) || (!matches!(req.kind, Kind::Icon) && is_online_only_path(&req.path)) {
        return make();
    }
    // The icon that stands in for the picture of such a file is not kept: its maker may only have been busy, or ended by the file
    // before, and a kept icon would stay until the file changes.
    if matches!(req.kind, Kind::Thumbnail) && is_own_picture(&req.path) && !req.path.is_dir() {
        let only = Request { path: req.path.clone(), kind: Kind::ThumbnailOnly, ..*req };
        return make_or_read_with_cache(&only, disk_key)
            .or_else(|| get_image(&req.path, req.size, Kind::Icon).ok().map(|b| Arc::new(fit_to(b, kept_px(req.size, req.fit)))));
    }
    let dir_gen = req.path.parent().map(|dir| {
        picture_generation(dir, req.path.file_name().and_then(|s| s.to_str()).unwrap_or(""))
    }).unwrap_or(0);
    if !matches!(req.kind, Kind::ThumbnailOnly | Kind::CachedThumbnail)
        && req.path.to_str().is_some_and(has_own_picture)
        && dir_gen > 0
    {
        return remade(req);
    }
    let kind = match req.kind {
        Kind::Thumbnail if is_video_name(&req.path) => KEPT_VIDEO,
        Kind::Thumbnail if is_tiff(&req.path) => KEPT_TIFF,
        Kind::Thumbnail => 1,
        Kind::ThumbnailOnly => 2,
        // Windows already keeps these pictures. Do not query file metadata or write another disk-cache entry.
        Kind::CachedThumbnail => return make(),
        Kind::Cloud => return make(),
        Kind::Icon if req.keep_icon => KEPT_ICON,
        Kind::Icon => return make(),
    };
    // a folder is not a file: the shell keeps no picture of it, so a tile of a folder of albums was drawn again on every
    // visit, 43 ms a tile against 1.7 ms read back (issue 1342)
    let kind = if req.path.is_dir() { KEPT_FOLDER } else { kind };
    let fit = req.fit.unwrap_or(0);
    let force_rebuild = needs_rebuild_for_gen(&req.path, req.size, fit, kind, dir_gen);
    let cache_entry = disk_key(&req.path, req.size, fit, kind);
    if force_rebuild {
        let made = remade_thumbnail(req);
        if let Some(b) = &made {
            if let Some((store, key)) = cache_entry {
                crate::thumb_disk::put_safe(&store, &key, b);
            }
            mark_rebuilt_for_gen(&req.path, req.size, fit, kind, dir_gen);
        }
        return made;
    }
    let Some((store, key)) = cache_entry else { return make() };
    if let Some(b) = crate::thumb_disk::get_safe(&store, &key) {
        if kind == KEPT_ICON {
            let mut r = REFRESH.lock();
            if r.len() < 1024 {
                r.push(Request::new(0, req.path.clone(), req.size, req.kind));
                if let Some(last) = r.last_mut() {
                    last.fit = req.fit;
                    last.keep_icon = true;
                }
            }
        }
        return Some(Arc::new(b));
    }
    let started = std::time::Instant::now();
    let made = make();
    // (a kept icon is written however fast it was made now: it is a cold sign-in, not this moment, that it is kept for)
    if let Some(b) = &made
        && (started.elapsed() >= crate::thumb_disk::MIN_COST || kind == KEPT_ICON)
    {
        crate::thumb_disk::put_later(store, key, b.clone());
    }
    made
}

/// Per-file icons served from our files, to be made again when the workers are idle (see `make_or_read`).
static REFRESH: Mutex<Vec<Request>> = Mutex::new(Vec::new());

/// Makes the icons of `REFRESH` again and writes them over the kept ones, one at a time, while `stack` has no request waiting.
/// Always in background mode, also on a worker that is not (the desktop's): right after a sign-in it must not compete with it.
fn refresh_kept_icons(stack: &Mutex<Vec<Request>>, foreground: bool) {
    if REFRESH.lock().is_empty() {
        return;
    }
    if foreground {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
        thumb_limit::set_background(true);
    }
    while stack.lock().is_empty() {
        let Some(req) = REFRESH.lock().pop() else { break };
        let Ok(b) = get_image(&req.path, req.size, req.kind) else { continue };
        let b = fit_to(b, kept_px(req.size, req.fit));
        if let Some((store, key)) = crate::thumb_disk::key_for(&req.path, req.size, req.fit.unwrap_or(0), KEPT_ICON) {
            crate::thumb_disk::put_safe(&store, &key, &b);
        }
    }
    if foreground {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
        thumb_limit::set_background(false);
    }
}

/// The lane for the picture the user is looking at (see `ThumbPool`): its own queue and a thread or two.
struct Lane {
    queue: Arc<Mutex<Vec<Request>>>,
    wake: Sender<()>,
}

impl Lane {
    fn spawn(on_done: Arc<dyn Fn(Response) + Send + Sync>) -> Self {
        let queue: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let (wake, rx): (Sender<()>, Receiver<()>) = crossbeam_channel::unbounded();
        for i in 0..LANE_THREADS {
            let (q, rx, on_done) = (queue.clone(), rx.clone(), on_done.clone());
            std::thread::Builder::new()
                .name(format!("rf-thumb-urgent-{i}"))
                .spawn(move || {
                    // Normal priority on purpose, and not background mode: the workers below run at the lowest CPU and I/O
                    // priority so that a folder of thousands of tiles never slows the user down; the picture the user waits
                    // for is the user's work.
                    ensure_com();
                    while rx.recv().is_ok() {
                        loop {
                            let req = q.lock().pop();
                            let Some(req) = req else { break };
                            let started = std::time::Instant::now();
                            let (image, source) = urgent_image(&req.path, req.size, req.kind, req.pane_bounds)
                                .map(|b| (b, Some(PictureSource::File)))
                                .or_else(|| sourced_image(&req.path, req.size, req.kind).ok())
                                .map_or((None, None), |(b, source)| (Some(Arc::new(b)), source));
                            on_done(Response { key: req.key, image, source, dropped: false, waited: started - req.queued, took: started.elapsed(), urgent: true });
                        }
                    }
                })
                .ok();
        }
        Self { queue, wake }
    }
}

/// Requests made within this long of the newest one belong to the same frame of the same view.
const ONE_FRAME: std::time::Duration = std::time::Duration::from_millis(12);

/// How many pictures of a portable device ([`on_device`]: a phone over USB) the workers make at once.
///
/// WHY: the phone hands its files over one request at a time (MTP), so a worker more that asks it mostly waits in the phone's
/// queue, and while it waits it is not making the tiles of another folder or another tab. Measured on a Galaxy A52s over USB, the
/// same 40 photos of its Camera folder at 256 px through a pool, twice each: 4 at once 1.35 and 1.37 s, 2 at once 1.54 and 1.62 s,
/// 1 at a time 1.86 and 2.0 s. Two make the phone's pictures nearly as fast as four, and leave the other workers free.
const DEVICE_AT_ONCE: usize = 2;

/// How long a portable device's picture may take before the worker gives up waiting for it (`thumb_limit::LIMIT`, 8 s, for the
/// others). WHY: the phone answers over USB one request at a time, and while the PC is busy its videos' thumbnails take seconds,
/// though at rest they came in 0.1 to 0.3 s (Galaxy A52s). With two builds running and the 8 s limit, 20 of 35 videos got no
/// picture: two were given up on, which was enough for `thumb_limit` to leave the device alone, and every picture of it asked
/// meanwhile stayed an icon. With one build running and this limit, 18 of 18 came, the slowest in 8.2 s. Only [`DEVICE_AT_ONCE`]
/// workers wait on the device, so the others go on with the pictures of other places meanwhile.
const DEVICE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether `path` is an item of a portable device (a phone or a camera below This PC, see `shellfolder::device_of`). Pure.
fn on_device(path: &Path) -> bool {
    path.to_str().is_some_and(|s| crate::shellfolder::device_of(s).is_some())
}

/// The request to serve next: the newest frame's first. Newest first across frames keeps what was
/// scrolled to ahead of what was scrolled past, but a frame asks for its tiles top to bottom, and
/// taken newest first they filled a freshly opened folder from the bottom row up (#2396).
///
/// A portable device's item is taken only while fewer than [`DEVICE_AT_ONCE`] of them are being made (`device_busy`, counted up
/// here under the stack's lock and down by the worker when its picture is made): past that the worker takes another place's
/// picture, or waits.
fn take_next(stack: &mut Vec<Request>, quick_only: bool, device_busy: &AtomicUsize) -> Option<Request> {
    let device_full = device_busy.load(Ordering::SeqCst) >= DEVICE_AT_ONCE;
    let i = next_index(stack, |r| r.queued, |r| (!quick_only || is_quick(r)) && !(device_full && on_device(&r.path)))?;
    let req = stack.remove(i);
    if on_device(&req.path) {
        device_busy.fetch_add(1, Ordering::SeqCst);
    }
    Some(req)
}

/// Whether a request is made here or by a picture type Windows reads quickly, rather than by a
/// thumbnail handler a program registered for its type. A handler can answer slowly for seconds
/// (a Rhino or SketchUp file, issue 2397), so these requests get a worker of their own below and
/// are never left waiting behind as many slow handlers as there are workers.
fn is_quick(req: &Request) -> bool {
    // (a cloud placeholder's picture may come from the provider's server: never quick)
    if matches!(req.kind, Kind::Cloud) {
        return false;
    }
    matches!(req.kind, Kind::Icon)
        || is_common_picture(&req.path)
        || crate::embedded_thumb::handles(&req.path)
        || crate::psd_thumb::handles(&req.path)
        || is_drawing(&req.path)
}

/// A drawing [`crate::look::decode::svg_thumbnail`] is asked for.
fn is_drawing(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svghmi"))
}

/// The index `take_next` serves: the first request the caller may take in the newest frame that
/// holds one, so a worker that takes only quick requests keeps the frame order of the rest.
fn next_index<T>(stack: &[T], at: impl Fn(&T) -> std::time::Instant, may_take: impl Fn(&T) -> bool) -> Option<usize> {
    let mut end = stack.len();
    while end > 0 {
        let start = frame_start(&stack[..end], &at)?;
        if let Some(i) = (start..end).find(|&i| may_take(&stack[i])) {
            return Some(i);
        }
        end = start;
    }
    None
}

fn frame_start<T>(stack: &[T], at: impl Fn(&T) -> std::time::Instant) -> Option<usize> {
    let newest = at(stack.last()?);
    let mut i = stack.len() - 1;
    while i > 0 && newest.saturating_duration_since(at(&stack[i - 1])) <= ONE_FRAME {
        i -= 1;
    }
    Some(i)
}

/// Worker pool for icon/thumbnail extraction. Newest requests are served first (they belong to what the user is
/// looking at right now). The workers run in background mode (lowest CPU and I/O priority), all alike, so one slow
/// file (a video, a big PDF) can hold a worker for seconds. One worker more than asked for takes only the quick
/// requests (`is_quick`): with every worker held by a slow thumbnail handler, the pictures of the same folder
/// still fill in (issue 2397), and the slow files keep all the workers they had. A request marked `urgent` goes
/// to a lane of its own instead: a couple of normal-priority threads that are started by the first such request,
/// only a couple of requests deep.
pub struct ThumbPool {
    stack: Arc<Mutex<Vec<Request>>>,
    wake: Sender<()>,
    /// Wakes the quick worker alone, so it cannot take the wake a slow request sent the others.
    wake_quick: Sender<()>,
    on_done: Arc<dyn Fn(Response) + Send + Sync>,
    lane: std::sync::OnceLock<Lane>,
    burst: Arc<Burst>,
}

impl ThumbPool {
    pub fn new(workers: usize, on_done: impl Fn(Response) + Send + Sync + 'static) -> Self {
        Self::with_priority(workers, false, on_done)
    }

    /// `new` with workers at normal priority when `foreground`. For the desktop of rustyfiles as the shell: at sign-in everything
    /// starts at once, and workers in background mode (lowest CPU and I/O priority) left the desktop, which is all the user looks at
    /// then, without its icons for seconds (the user's PC, 2026-12-11).
    pub fn with_priority(workers: usize, foreground: bool, on_done: impl Fn(Response) + Send + Sync + 'static) -> Self {
        let stack: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let (wake, rx): (Sender<()>, Receiver<()>) = crossbeam_channel::unbounded();
        let (wake_quick, rx_quick): (Sender<()>, Receiver<()>) = crossbeam_channel::unbounded();
        let on_done: Arc<dyn Fn(Response) + Send + Sync> = Arc::new(on_done);
        // (the pictures of a portable device being made by the workers right now: see `DEVICE_AT_ONCE`)
        let device_busy = Arc::new(AtomicUsize::new(0));
        keep_gdiplus_alive();
        let burst = Arc::new(Burst::default());
        for i in 0..=workers {
            let quick_only = i == workers;
            let stack = stack.clone();
            let device_busy = device_busy.clone();
            let rx = if quick_only { rx_quick.clone() } else { rx.clone() };
            let on_done = on_done.clone();
            let burst = burst.clone();
            std::thread::Builder::new()
                .name(if quick_only { "rf-thumb-quick".to_string() } else { format!("rf-thumb-{i}") })
                .spawn(move || {
                    // Background mode lowers CPU *and* I/O priority: never compete with the user's work. Except for
                    // the first tiles of a folder the user has just opened, which are the ones they are looking at
                    // (`Burst`): a tile made while the burst lasts is decoded here, which is the point of it (issue 1342).
                    // A pool made for the foreground (`with_priority`, the desktop at sign-in) stays at normal priority
                    // throughout, burst or not, and never decodes in-process — these are shell icons, not a folder's
                    // tiles: `want` below holds such a worker at normal priority and off the burst.
                    let mut normal = foreground;
                    let set = |want: bool| {
                        unsafe {
                            let _ = SetThreadPriority(GetCurrentThread(), if want { THREAD_MODE_BACKGROUND_END } else { THREAD_MODE_BACKGROUND_BEGIN });
                            let _ = SetThreadPriority(GetCurrentThread(), if want { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL });
                        }
                        // (the shell calls this worker makes run on threads of their own: they follow this too)
                        thumb_limit::set_background(!want);
                    };
                    set(foreground);
                    ensure_com();
                    while rx.recv().is_ok() {
                        loop {
                            let req = take_next(&mut stack.lock(), quick_only, &device_busy);
                            let Some(req) = req else {
                                burst.quiet();
                                // Going idle ends this worker's part in the burst, whatever is left in the folder: its
                                // next request is a new frame or a new folder, and `arm`/`start` decide then whether
                                // that one is a burst. Without this the thread-local would stay set and the worker
                                // would decode in-process at background priority — the case the burst exists to avoid.
                                // A foreground worker instead returns to the priority it was made with.
                                BURST_TILE.with(|c| c.set(false));
                                if foreground {
                                    set(true);
                                    normal = true;
                                } else {
                                    set(false);
                                    normal = false;
                                }
                                break;
                            };
                            let want = foreground || burst.wanted();
                            if want != normal {
                                set(want);
                                normal = want;
                                // In-process decoding is the burst's, not the foreground pool's: the desktop's workers
                                // are at normal priority already and make shell icons, so the flag stays off for them.
                                BURST_TILE.with(|c| c.set(!foreground && want));
                            }
                            let started = std::time::Instant::now();
                            let image = make_or_read(&req);
                            if on_device(&req.path) {
                                device_busy.fetch_sub(1, Ordering::SeqCst);
                            }
                            on_done(Response { key: req.key, image, source: None, dropped: false, waited: started - req.queued, took: started.elapsed(), urgent: false });
                        }
                        // (not the quick worker: refreshing a kept icon can hold it as a slow handler would)
                        if !quick_only {
                            refresh_kept_icons(&stack, foreground);
                        }
                    }
                })
                .ok();
        }
        Self { stack, wake, wake_quick, on_done, lane: std::sync::OnceLock::new(), burst }
    }

    pub fn request(&self, req: Request) {
        if req.urgent {
            return self.request_urgent(req);
        }
        self.burst.arm();
        let quick = is_quick(&req);
        let mut s = self.stack.lock();
        // Bound the backlog: drop the oldest (scrolled-away) requests.
        let dropped: Vec<Request> = if s.len() > 512 { s.drain(0..256).collect() } else { Vec::new() };
        s.push(req);
        drop(s);
        // Tell the cache so those slots don't stay "pending" forever (they will be re-requested).
        for d in dropped {
            (self.on_done)(Response { key: d.key, image: None, source: None, dropped: true, waited: d.queued.elapsed(), took: std::time::Duration::ZERO, urgent: d.urgent });
        }
        let _ = self.wake.send(());
        if quick {
            let _ = self.wake_quick.send(());
        }
    }

    /// The newest request goes first. Do not put a neighbour ahead of a waiting preview.
    pub fn urgent_waiting(&self) -> bool {
        self.lane.get().is_some_and(|lane| !lane.queue.lock().is_empty())
    }

    fn request_urgent(&self, req: Request) {
        let lane = self.lane.get_or_init(|| Lane::spawn(self.on_done.clone()));
        let mut q = lane.queue.lock();
        // Arrow keys through many files ask for one picture per file: only the newest are kept, a decode per file is never queued.
        let over = urgent_overflow(q.len());
        let dropped: Vec<Request> = q.drain(0..over).collect();
        q.push(req);
        drop(q);
        for d in dropped {
            (self.on_done)(Response { key: d.key, image: None, source: None, dropped: true, waited: d.queued.elapsed(), took: std::time::Duration::ZERO, urgent: true });
        }
        let _ = lane.wake.send(());
    }

    /// Drops queued work (e.g. on navigation).
    pub fn clear(&self) {
        self.stack.lock().clear();
        if let Some(l) = self.lane.get() {
            l.queue.lock().clear();
        }
        // Navigating to another folder: what it asks for next is what the user is about to look at (issue 1342).
        self.burst.start();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pane_converts_the_jxl_frame_profile_when_the_codec_is_installed() {
        use crate::look::decode::{JxlProblem, decode_jxl};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/linear8.jxl");
        assert!(super::urgent_image(&path, 8, super::Kind::Icon, None).is_none());
        if matches!(decode_jxl(&path, 8), Err(JxlProblem::NoCodec)) {
            // The urgent lane will try the shell instead.
            assert!(super::urgent_image(&path, 8, super::Kind::Thumbnail, None).is_none());
            return;
        }
        // Lossless 8 x 8 RGB (128, 64, 32) with the linear profile from linear16.png.
        assert_eq!(crate::pane_picture::source_colour(&path).as_deref(), Some("Linear test RGB (ICC)"));
        for size in [8, 4] {
            let picture = super::urgent_image(&path, size, super::Kind::Thumbnail, None).unwrap();
            assert_eq!((picture.width, picture.height), (size, size));
            for pixel in picture.data.chunks_exact(4) {
                assert!(pixel[2].abs_diff(188) <= 2 && pixel[1].abs_diff(137) <= 2 && pixel[0].abs_diff(99) <= 2, "{pixel:?}");
                assert_eq!(pixel[3], 255);
            }
        }
    }

    /// Issue 4116: a folder's preview can be made anew when the copy Windows keeps is no preview.
    #[test]
    fn a_folders_preview_can_be_made_anew() {
        crate::shell::ensure_com();
        let dir = std::env::temp_dir().join(format!("rf-remade-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_pixel(64, 48, image::Rgb([200, 40, 40])).save(dir.join("a.png")).unwrap();
        let w = crate::wide::wide(&dir);
        let factory: windows::Win32::UI::Shell::IShellItemImageFactory =
            unsafe { windows::Win32::UI::Shell::SHCreateItemFromParsingName(windows::core::PCWSTR(w.as_ptr()), None) }.unwrap();
        let made = super::remade_folder_preview(&factory, 256);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(made.is_some_and(|b| super::is_folder_preview(&b)));
    }

    /// A size that wraps in 32 bits is refused, not read into a buffer of what is left of it.
    #[test]
    fn a_picture_too_big_for_its_size_to_be_counted_is_refused() {
        assert_eq!(super::bgra_bytes(256, 256), Some(262_144));
        assert_eq!(super::bgra_bytes(65_536, 16_385), None, "in 32 bits this came to 262144");
        assert_eq!(super::bgra_bytes(u32::MAX, u32::MAX), None);
    }

    /// Issue 1342: the tiles of a folder just opened are made at normal priority, and asking for them a frame at a time
    /// (which empties the queue between frames) must not end that early.
    #[test]
    fn a_folder_just_opened_keeps_its_tiles_at_normal_priority() {
        let b = super::Burst::default();
        assert!(!b.wanted(), "a pool with nothing to do runs in background mode");
        b.start();
        assert!(b.wanted(), "an opened folder starts the burst");
        b.quiet();
        assert!(b.wanted(), "the queue empty between two frames is not the end of it");
        b.start();
        assert!(b.wanted(), "a second clear does not push the end further out");
    }

    /// A burst whose deadline has run out while the queue was empty is replaced when the next folder opens, rather
    /// than leaving that folder with no burst until a worker happens to call `wanted` (issue 1342).
    #[test]
    fn an_expired_burst_is_replaced_when_the_next_folder_opens() {
        let b = super::Burst::default();
        b.start();
        let expired = std::time::Instant::now() - std::time::Duration::from_millis(1);
        *b.until.lock() = Some(expired);
        b.start();
        assert!(b.wanted(), "the next folder opens with a burst of its own");
    }

    #[test]
    fn the_newest_frame_is_served_first_and_in_the_order_it_asked() {
        use std::time::{Duration, Instant};
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        // an older frame (0..2 ms), then a newer one (100..103 ms) asked top to bottom
        let stack = [ms(0), ms(1), ms(2), ms(100), ms(101), ms(103)];
        assert_eq!(super::frame_start(&stack, |x| *x), Some(3));
        assert_eq!(super::frame_start(&stack[..3], |x| *x), Some(0));
        assert_eq!(super::frame_start(&[ms(5)], |x| *x), Some(0));
        assert_eq!(super::frame_start::<Instant>(&[], |x| *x), None);
        // the quick worker takes the first quick request of the newest frame that holds one
        let timed = [(ms(0), true), (ms(100), false), (ms(101), true), (ms(102), true)];
        assert_eq!(super::next_index(&timed, |x| x.0, |x| x.1), Some(2));
        assert_eq!(super::next_index(&timed[..2], |x| x.0, |x| x.1), Some(0), "an older frame still serves");
        assert_eq!(super::next_index(&timed[1..2], |x| x.0, |x| x.1), None, "nothing quick is waiting");
    }

    #[test]
    fn installer_icons_are_looked_up_per_file() {
        assert!(super::has_unique_icon("msi"));
        assert!(super::has_unique_icon("appinstaller"));
    }

    #[test]
    fn a_corel_design_has_an_icon_of_its_own() {
        assert!(super::has_unique_icon("cdr"));
        assert!(!super::has_unique_icon("txt"));
    }

    #[test]
    fn a_type_whose_icon_is_in_the_file_has_one_per_file() {
        // issue 2692: a registered "%1" icon is the file's own
        assert!(super::is_file_icon_value("%1"));
        assert!(super::is_file_icon_value("\"%1\""));
        assert!(super::is_file_icon_value("%1,0"));
        assert!(super::is_file_icon_value("@%1"));
        assert!(!super::is_file_icon_value(r"%SystemRoot%\system32\imageres.dll,-102"));
        assert!(!super::is_file_icon_value(r"C:\x\app.exe,1"));
        assert!(!super::is_file_icon_value(""));
        // a text file has one icon for all
        assert!(!super::registered_per_file_icon("txt"));
        assert!(!super::registered_per_file_icon(""));
        assert!(!super::registered_per_file_icon(r"a\b"));
    }

    #[test]
    fn a_stand_in_has_the_type_and_nothing_a_windows_name_cannot_hold() {
        use super::stand_in;
        assert!(stand_in(true, "txt").ends_with("rustyfiles-icon-types/folder"));
        assert!(stand_in(false, "txt").ends_with("item.txt"));
        assert!(stand_in(false, "").ends_with("item"));
        for odd in ["t:x", "a/b", "x?", "..", "a b", "\u{1}"] {
            assert!(stand_in(false, odd).ends_with("item"), "{odd}");
        }
    }

    /// Issue 1440: a JPG the shell gave no thumbnail for showed its icon. Our own decoders make one from the file alone, at the asked
    /// size, upright, whatever Windows' codecs do; only picture types every PC reads are tried this way.
    #[test]
    fn a_picture_the_shell_cannot_thumbnail_is_decoded_here() {
        use std::path::Path;
        let dir = std::env::temp_dir().join(format!("rf-own-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Armadura 59656325.jpg");
        image::RgbImage::from_fn(192, 268, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])).save(&file).unwrap();
        let b = super::super::look::decode::own_picture_thumbnail(&file, 64).expect("a thumbnail");
        assert!(b.width.max(b.height) <= 64 && b.height > b.width, "{}x{}", b.width, b.height);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(super::is_common_picture(Path::new("a.JPG")) && super::is_common_picture(Path::new("b.png")));
        assert!(!super::is_common_picture(Path::new("c.mp4")) && !super::is_common_picture(Path::new("d")));
    }

    /// Issue 7627: a CMYK JPEG is told by its frame header, whatever stands before it, and a broken file is just not one.
    #[test]
    fn a_cmyk_jpeg_is_told_by_its_header() {
        let parts = |bytes: &[u8]| super::jpeg_parts(&mut std::io::Cursor::new(bytes));
        let file = |frame: u8, colours: u8| {
            let mut v = vec![0xFF, 0xD8, 0xFF, 0xE2, 0, 6, 0xFF, 0xC0, 1, 2, 0xFF, 0xC4, 0, 3, 9, 0xFF, 0xFF, frame, 0, 8 + 3 * colours, 8, 0, 16, 0, 16, colours];
            v.resize(v.len() + 3 * colours as usize, 1);
            v
        };
        assert_eq!(parts(&file(0xC0, 4)), Some(4));
        assert_eq!((parts(&file(0xC2, 3)), parts(&file(0xC0, 1))), (Some(3), Some(1)), "progressive RGB, and grey");
        let whole = file(0xC0, 4);
        assert!((0..20).all(|n| parts(&whole[..n]).is_none()), "cut off before the frame header ends");
        assert_eq!(parts(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(parts(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 1]), None, "a length that cannot be");
        let real = std::env::temp_dir().join(format!("rf-cmyk-{}.jpg", std::process::id()));
        image::RgbImage::from_pixel(16, 16, image::Rgb([200, 40, 90])).save(&real).unwrap();
        assert!(!super::four_colour_jpeg(&real));
        assert_eq!(super::jpeg_parts(&mut std::fs::File::open(&real).unwrap()), Some(3));
        let _ = std::fs::remove_file(&real);
    }

    #[test]
    fn a_picture_type_windows_does_not_know_gets_a_thumbnail() {
        let dir = std::env::temp_dir().join(format!("rf-own-types-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in super::OWN_PICTURES {
            let file = dir.join(format!("a.{}", ext.to_uppercase()));
            let picture = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(200, 100, image::Rgb([200, 120, 40])));
            let picture = match ext {
                "exr" | "hdr" => image::DynamicImage::ImageRgb32F(picture.into_rgb32f()),
                "pbm" | "pgm" => image::DynamicImage::ImageLuma8(picture.into_luma8()),
                _ => picture,
            };
            picture.save_with_format(&file, image::ImageFormat::from_extension(ext).unwrap()).unwrap();
            let b = super::own_picture_here(&file, 64).expect(ext);
            assert_eq!((b.width, b.height, b.data[3]), (64, 32, 255), "{ext}");
            // a file cut in the middle is no picture, or what there is of it, and never more than that
            let bytes = std::fs::read(&file).unwrap();
            for part in [0, 7, 20, bytes.len() / 2] {
                std::fs::write(&file, &bytes[..part]).unwrap();
                let _ = super::own_picture_here(&file, 64);
            }
        }
        std::fs::write(dir.join("a.txt"), "no picture").unwrap();
        assert!(super::own_picture_here(&dir.join("a.txt"), 64).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The icon shown for want of a picture is not written to the disk, where it would stay; a picture is.
    #[test]
    fn an_icon_is_not_kept_for_a_picture_type_windows_does_not_know() {
        use super::{Arc, Kind, Request};
        let dir = std::env::temp_dir().join(format!("rf-own-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        super::set_outside_picture(super::own_picture_here);
        let (good, bad) = (dir.join("good.exr"), dir.join("bad.exr"));
        image::DynamicImage::new_rgb32f(400, 200).save_with_format(&good, image::ImageFormat::OpenExr).unwrap();
        std::fs::write(&bad, "no picture").unwrap();
        let store = Arc::new(crate::thumb_disk::Store::new(dir.join("kept"), 16 << 20));
        let ask = |file: &Path| {
            let req = Request::new(1, file.to_path_buf(), 64, Kind::Thumbnail);
            super::make_or_read_with_cache(&req, |path, px, fit, kind| Some((store.clone(), crate::thumb_disk::Key::new(path, 1, 1, px, fit, kind))))
        };
        let kept = |file: &Path| (0..=20).any(|kind| store.get(&crate::thumb_disk::Key::new(file, 1, 1, 64, 0, kind)).is_some());
        let icon = ask(&bad).expect("the icon of its type");
        assert_eq!(icon.width, icon.height);
        let picture = ask(&good).unwrap();
        assert_eq!((picture.width, picture.height), (64, 32));
        // (the writer works through its list in order: once the picture is there, the icon would be too)
        let started = std::time::Instant::now();
        while !kept(&good) && started.elapsed().as_secs() < 10 {
            // (a picture made in under two milliseconds is not written)
            let _ = ask(&good);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(kept(&good) && !kept(&bad));
        // (the writer may still be busy with another copy of the picture)
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue 5483: a folder is judged by the files directly in it, as the shell draws only those on its preview.
    #[test]
    fn a_folder_with_a_file_of_a_foreign_provider_is_told_from_one_without() {
        let dir = std::env::temp_dir().join(format!("rf-foreign-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        std::fs::create_dir_all(dir.join("a folder.pdf")).unwrap();
        std::fs::write(dir.join("deep").join("a.pdf"), b"").unwrap();
        std::fs::write(dir.join("a.txt"), b"").unwrap();
        let holds = || super::holds_foreign(&dir, |e| e == "pdf");
        assert!(!holds(), "only a folder of that name, and a file deeper down");
        std::fs::write(dir.join("b.PDF"), b"").unwrap();
        assert!(holds());
        assert!(!super::holds_foreign(&dir, |_| false));
        assert!(!super::holds_foreign(&dir.join("not there"), |_| true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder picture is checked by file type, not by file: many files of a few types in mixed case ask about each type
    /// once, and a file of a foreign type among them is still found.
    #[test]
    fn each_file_type_in_a_folder_is_asked_about_once() {
        let dir = std::env::temp_dir().join(format!("rf-foreign-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a folder.PDF")).unwrap();
        for i in 0..50 {
            std::fs::write(dir.join(format!("{i}.{}", ["JPG", "jpg", "JpG"][i % 3])), b"").unwrap();
        }
        std::fs::write(dir.join("b.PNG"), b"").unwrap();
        std::fs::write(dir.join("c.png"), b"").unwrap();
        std::fs::write(dir.join("d.txt"), b"").unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let foreign = |e: &str| {
            asked.borrow_mut().push(e.to_string());
            e == "pdf"
        };
        assert!(!super::holds_foreign(&dir, &foreign), "only a folder of the foreign type");
        let mut seen = asked.borrow().clone();
        seen.sort();
        assert_eq!(seen, ["jpg", "pdf", "png", "txt"], "each type once, in lower case");
        std::fs::write(dir.join("z.PdF"), b"").unwrap();
        asked.borrow_mut().clear();
        assert!(super::holds_foreign(&dir, &foreign), "a file of the foreign type among the plain ones");
        assert_eq!(asked.borrow().iter().filter(|e| *e == "pdf").count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Issue 7052: a file is judged by its own type, whatever that type is. Only PDFs were before, so the Insta360 provider for
    /// .insv and .insp ran in this process and its spinning threads could not be ended.
    #[test]
    fn a_file_of_a_foreign_provider_is_told_from_one_without() {
        use std::path::Path;
        let foreign = |e: &str| matches!(e, "insv" | "insp" | "pdf");
        assert!(super::file_loads_foreign(Path::new(r"C:\clips\a.INSV"), foreign));
        assert!(super::file_loads_foreign(Path::new(r"C:\clips\b.insp"), foreign));
        assert!(super::file_loads_foreign(Path::new(r"C:\docs\c.pdf"), foreign));
        assert!(!super::file_loads_foreign(Path::new(r"C:\docs\d.txt"), foreign));
        assert!(!super::file_loads_foreign(Path::new(r"C:\docs\no type"), foreign));
        assert!(!super::file_loads_foreign(Path::new(r"C:\docs\e.abcdefghijklmnopqrstuvwxyzabcdefg"), |_| true));
    }

    /// A folder whose list never comes must not hold the worker (issue 5483), and one that answers is still judged.
    #[test]
    fn a_folder_that_is_never_listed_is_given_up_on() {
        use std::time::{Duration, Instant};
        // (an ending of its own: calls given up on are counted by drive and ending, for every test here)
        let dir = std::env::temp_dir().join(format!("rf-stalled-folder.t{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"").unwrap();
        assert_eq!(super::holds_foreign_within(Duration::from_secs(5), &dir, |e| e == "pdf"), Ok(true));
        let started = Instant::now();
        let stalled = super::holds_foreign_within(Duration::from_millis(100), &dir, |_| {
            std::thread::sleep(Duration::from_secs(3));
            true
        });
        assert_eq!(stalled, Err(super::thumb_limit::NoAnswer::TooSlow));
        assert!(started.elapsed() < Duration::from_secs(2), "not waited out: {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_provider_dll_outside_windows_is_foreign() {
        let win = r"C:\Windows";
        assert!(dll_is_outside_windows(r#""D:\Synology\Thumb\thumb.dll""#, win));
        assert!(dll_is_outside_windows(r"C:\Program Files\Pack\codec.dll", win));
        assert!(!dll_is_outside_windows(r"C:\Windows\System32\windowscodecs.dll", win));
        assert!(!dll_is_outside_windows(r"c:\windows\system32\x.dll", r"C:\Windows\"));
        assert!(!dll_is_outside_windows("thumbcache.dll", win));
        assert!(!dll_is_outside_windows("", win));
        assert!(dll_is_outside_windows(r"C:\WindowsPack\x.dll", win));
    }

    #[test]
    fn an_icon_is_asked_at_the_next_size_it_comes_in() {
        use super::icon_step;
        assert_eq!(icon_step(32), 32);
        assert_eq!(icon_step(48), 48);
        assert_eq!(icon_step(53), 64);
        assert_eq!(icon_step(60), 64);
        assert_eq!(icon_step(72), 96);
        assert_eq!(icon_step(105), 128);
        assert_eq!(icon_step(168), 256);
        assert_eq!(icon_step(300), 300, "bigger than any step: as asked");
    }

    /// Issue 8080: a thumbnail handler that runs in a program of its own (Proton Drive) hands over a bitmap without a pointer to its
    /// pixels, because COM copies it from one process to the other.
    #[test]
    fn a_bitmap_from_another_process_is_a_picture_too() {
        use windows::Win32::Graphics::Gdi::{BITMAP, CreateBitmap, DeleteObject, GetObjectW, HGDIOBJ};
        let pixels: Vec<u8> = (0..6u8).flat_map(|i| [i, 100 + i, 200 + i, 255]).collect();
        // SAFETY: 2 x 3 pixels of 4 bytes are what `pixels` holds; the bitmap is deleted once it has been read.
        let (bits, picture) = unsafe {
            let hbmp = CreateBitmap(2, 3, 1, 32, Some(pixels.as_ptr() as *const _));
            let mut bm = BITMAP::default();
            GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
            let picture = super::hbitmap_to_bgra(hbmp, false);
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            (bm.bmBits, picture)
        };
        assert!(bits.is_null(), "a bitmap like the one COM hands over");
        let picture = picture.unwrap();
        assert_eq!((picture.width, picture.height, picture.data), (2, 3, pixels));
    }

    #[test]
    fn straight_icon_edges_keep_their_colour() {
        // Recycle Bin and Explorer at 48 px, with a darker pixel that would also be brightened.
        for edge in [[246, 243, 240, 85], [0, 159, 223, 64]] {
            let original = [edge, [40, 20, 10, 128]].concat();
            let mut data = original.clone();
            super::shell_alpha(&mut data, true);
            assert_eq!(data, original);
        }
    }

    #[test]
    fn premultiplied_icons_and_opaque_thumbnails_still_give_straight_bgra() {
        for icon in [true, false] {
            // Colour left in a fully transparent pixel says nothing about the visible pixels.
            let mut data = [255, 255, 255, 0, 64, 32, 16, 128, 20, 40, 80, 255];
            super::shell_alpha(&mut data, icon);
            assert_eq!(data, [255, 255, 255, 0, 128, 64, 32, 128, 20, 40, 80, 255]);
            let mut opaque = [10, 20, 30, 0];
            super::shell_alpha(&mut opaque, icon);
            assert_eq!(opaque, [10, 20, 30, 255]);
        }
    }

    /// Issue 2495: folder previews stood at small and large grid sizes and vanished at the medium ones. A folder is
    /// asked at the preview size the shell draws so no tile size gets a flattened copy.
    /// What the shell hands over for a folder's preview, as measured: the real one, the black square, and the small icon in an
    /// empty picture. Only the first is a preview.
    #[test]
    fn a_small_icon_in_an_empty_picture_is_no_folder_preview() {
        let picture = |size: usize, drawn: std::ops::Range<usize>, ground: u8| {
            let mut data = vec![0u8; size * size * 4];
            for y in 0..size {
                for x in 0..size {
                    let i = (y * size + x) * 4;
                    if drawn.contains(&x) && drawn.contains(&y) {
                        data[i..i + 4].copy_from_slice(&[40, 200, 250, 255]);
                    } else {
                        data[i + 3] = ground;
                    }
                }
            }
            Bgra { width: size as u32, height: size as u32, data }
        };
        // the folder drawn over 224 of 256 pixels, see-through around it
        assert!(is_folder_preview(&picture(256, 16..240, 0)));
        // the same at a tile's size
        assert!(is_folder_preview(&picture(96, 6..90, 0)));
        // no see-through ground at all: the black square
        assert!(!is_folder_preview(&picture(256, 100..140, 255)));
        // a 48 px icon in the middle of 256 empty pixels, and a 32 px one
        assert!(!is_folder_preview(&picture(256, 104..152, 0)));
        assert!(!is_folder_preview(&picture(256, 112..144, 0)));
        // nothing drawn, and a picture that is no picture
        assert!(!is_folder_preview(&picture(64, 0..0, 0)));
        assert!(!is_folder_preview(&Bgra { width: 4, height: 4, data: vec![0; 8] }));
        // exactly half of the longer side still counts (a narrow folder shape); a pixel less does not
        assert!(is_folder_preview(&picture(256, 64..192, 0)));
        assert!(!is_folder_preview(&picture(256, 64..191, 0)));
    }

    /// A program with only small pictures in its icon: the shell answers with the small one in the middle of a big empty picture.
    #[test]
    fn a_small_icon_alone_in_a_big_picture_loses_its_empty_border() {
        // `drawn` = the square that is painted, in a picture `side` px big
        let picture = |side: u32, drawn: std::ops::Range<u32>| {
            let mut data = vec![0u8; (side * side * 4) as usize];
            for y in drawn.clone() {
                for x in drawn.clone() {
                    data[((y * side + x) * 4) as usize..][..4].copy_from_slice(&[10, 20, 30, 255]);
                }
            }
            Bgra { width: side, height: side, data }
        };
        let painted = |b: &Bgra| b.data.chunks_exact(4).filter(|p| p[3] == 255).count();
        // 48 px in 256: cut to its own 48, or to half of what was asked when that is more
        let b = without_empty_border(picture(256, 104..152), 96);
        assert_eq!((b.width, b.height, painted(&b)), (48, 48, 48 * 48), "the whole icon is kept");
        let b = without_empty_border(picture(256, 104..152), 256);
        assert_eq!((b.width, painted(&b)), (128, 48 * 48), "no more than twice its own pixels");
        // in the corner, the way some answers have it: the cut stays inside the picture
        let b = without_empty_border(picture(256, 0..32), 64);
        assert_eq!((b.width, painted(&b)), (32, 32 * 32));
        // an ordinary icon, an empty picture and a small one stay as they are
        assert_eq!(without_empty_border(picture(256, 16..240), 96).width, 256);
        assert_eq!(without_empty_border(picture(256, 60..190), 96).width, 256);
        assert_eq!(without_empty_border(picture(256, 0..0), 96).width, 256);
        assert_eq!(without_empty_border(picture(48, 16..32), 48).width, 48);
    }

    #[test]
    fn a_folder_preview_is_asked_at_its_own_size() {
        use super::thumbnail_ask_px;
        for size in [64, 80, 128, 192, 272] {
            assert_eq!(thumbnail_ask_px(size, true), size.max(256), "{size}");
        }
        assert_eq!(thumbnail_ask_px(512, true), 512);
        assert_eq!(thumbnail_ask_px(128, false), 128);
    }

    /// What is kept of a picture: its box's pixels when the request names them, three times the asked size otherwise.
    #[test]
    fn a_videos_first_thumbnail_does_not_stay_at_the_frames_size() {
        use super::{Bgra, fit_to, kept_px};
        assert_eq!((kept_px(144, None), kept_px(144, Some(144)), kept_px(96, None)), (432, 144, 288));
        let frame = || Bgra { width: 1280, height: 720, data: vec![255; 1280 * 720 * 4] };
        let kept = fit_to(frame(), kept_px(144, None));
        assert_eq!((kept.width, kept.height), (432, 243), "a list that asked in the interface's pixels");
        let tile = fit_to(frame(), kept_px(144, Some(144)));
        assert_eq!((tile.width, tile.height), (144, 81), "a tile that named its box");
        // Windows' usual thumbnail for the same request is left as it is
        let usual = fit_to(Bgra { width: 256, height: 144, data: vec![9; 256 * 144 * 4] }, kept_px(144, None));
        assert_eq!((usual.width, usual.height, usual.data[0]), (256, 144, 9));
    }

    /// A picture bigger than asked for is made to fit, with its colours kept right up to a transparent edge (issue 253).
    #[test]
    fn a_picture_bigger_than_asked_is_made_to_fit() {
        use super::{Bgra, fit_to};
        // a yellow square with a transparent frame around it, as a folder's 256 px preview is
        let (w, h) = (256u32, 256u32);
        let mut data = vec![0u8; (w * h * 4) as usize];
        // (its edges between two of the smaller picture's pixels, so that those come out part see-through)
        for y in 37..219u32 {
            for x in 37..219u32 {
                let i = ((y * w + x) * 4) as usize;
                data[i..i + 4].copy_from_slice(&[40, 200, 250, 255]);
            }
        }
        let b = fit_to(Bgra { width: w, height: h, data }, 168);
        assert_eq!((b.width, b.height, b.data.len()), (168, 168, 168 * 168 * 4));
        let at = |x: u32, y: u32| -> [u8; 4] { b.data[((y * 168 + x) * 4) as usize..][..4].try_into().unwrap() };
        assert_eq!(at(84, 84), [40, 200, 250, 255], "the middle keeps its colour");
        assert_eq!(at(2, 2)[3], 0, "the frame stays transparent");
        // on the edge of the square the pixels are part see-through, and their colour is still the square's, not darkened by
        // the transparent ground's black
        let edge = (0..168).map(|x| at(x, 84)).find(|p| p[3] > 20 && p[3] < 235).expect("a part see-through pixel on the edge");
        assert!(edge[0].abs_diff(40) <= 12 && edge[1].abs_diff(200) <= 12 && edge[2].abs_diff(250) <= 12, "{edge:?}");
        // the longer side decides, and a picture that fits already is left as it is
        let wide = fit_to(Bgra { width: 200, height: 100, data: vec![255; 200 * 100 * 4] }, 100);
        assert_eq!((wide.width, wide.height), (100, 50));
        let small = fit_to(Bgra { width: 48, height: 48, data: vec![7; 48 * 48 * 4] }, 168);
        assert_eq!((small.width, small.height, small.data[0]), (48, 48, 7));
    }

    #[test]
    fn a_type_has_a_thumbnail_provider_only_when_one_is_registered_for_it() {
        // (Windows registers one for its own picture types; nothing does for a type nobody knows, a name that is no extension, or none)
        assert!(super::has_provider("jpg"), "{:?}", super::provider_of("jpg"));
        assert!(!super::has_provider("rustyfiles-another-unknown-type"));
        // (Windows has none for these; we make them)
        assert!(super::has_provider("exr") && super::has_provider("tga"));
        assert!(!super::has_provider(""));
        assert!(!super::has_provider(r"a\b"));
        // what this machine says about the types the list never asked for (printed for a look: `-- --nocapture`)
        for ext in ["mp3", "m4a", "opus", "flac", "wav", "ttf", "otf", "txt", "exe", "lnk", "url", "zip", "msi", "html", "svg", "docx", "swf", "pcraft"] {
            println!("{ext}: {:?}", super::provider_of(ext).filter(|p| Some(p) != super::none_provider().as_ref()));
        }
    }

    use super::*;

    /// A JPEG with a red top-left corner, turned clockwise via its EXIF tag: the shell
    /// thumbnail must show the red corner at the top right (it came out upside down once).
    #[test]
    fn exif_rotated_thumbnail_is_upright() {
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::*;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        ensure_com();
        let dir = std::env::temp_dir().join(format!("rf-thumb-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("r.jpg");
        let (w, h) = (64u32, 40u32);
        let mut px = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let red = x < 16 && y < 16;
                px[i..i + 3].copy_from_slice(if red { &[0, 0, 255] } else { &[200, 120, 40] });
            }
        }
        unsafe {
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let bmp = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat24bppBGR, w * 3, &px).unwrap();
            let stream = f.CreateStream().unwrap();
            let pw = wide(&p);
            stream.InitializeFromFilename(PCWSTR(pw.as_ptr()), GENERIC_WRITE.0).unwrap();
            let enc = f.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()).unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let (mut fe, mut props) = (None, None);
            enc.CreateNewFrame(&mut fe, &mut props).unwrap();
            let fe = fe.unwrap();
            fe.Initialize(props.as_ref()).unwrap();
            fe.SetSize(w, h).unwrap();
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            fe.SetPixelFormat(&mut fmt).unwrap();
            fe.WriteSource(&bmp, std::ptr::null()).unwrap();
            fe.Commit().unwrap();
            enc.Commit().unwrap();
        }
        crate::rotate::rotate(&p, true).unwrap();
        let img = get_image(&p, 64, Kind::Thumbnail).unwrap();
        assert!(img.height > img.width, "portrait after the turn: {}x{}", img.width, img.height);
        let at = |x: u32, y: u32| {
            let i = ((y * img.width + x) * 4) as usize;
            (img.data[i + 2], img.data[i + 1], img.data[i])
        };
        let (r, g, b) = at(img.width - 3, 3);
        assert!(r > 180 && g < 90 && b < 90, "top-right should be red, got {:?}", (r, g, b));
        let (r, _, _) = at(img.width - 3, img.height - 3);
        assert!(r < 120, "bottom-right should not be red");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a test pool's `on_done` saw: the answer and the priority of the thread that gave it.
    struct Seen {
        key: u64,
        dropped: bool,
        urgent: bool,
        priority: i32,
    }

    /// A pool whose answers for keys below 100 (the ones that were made, not dropped) stop the thread that gives them
    /// until `open` is called: a lane or a worker that is busy for a long time. `entered` hears when one has stopped.
    struct GatedPool {
        pool: ThumbPool,
        seen: Receiver<Seen>,
        entered: Receiver<u64>,
        gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl GatedPool {
        fn new(workers: usize) -> Self {
            let (tx, seen) = crossbeam_channel::unbounded();
            let (etx, entered) = crossbeam_channel::unbounded();
            let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
            let g = gate.clone();
            let pool = ThumbPool::new(workers, move |r| {
                let priority = unsafe { windows::Win32::System::Threading::GetThreadPriority(GetCurrentThread()) };
                if r.key < 100 && !r.dropped {
                    let _ = etx.send(r.key);
                    let (m, cv) = &*g;
                    let _guard = cv.wait_while(m.lock().unwrap(), |open| !*open).unwrap();
                }
                let _ = tx.send(Seen { key: r.key, dropped: r.dropped, urgent: r.urgent, priority });
            });
            Self { pool, seen, entered, gate }
        }

        fn open(&self) {
            *self.gate.0.lock().unwrap() = true;
            self.gate.1.notify_all();
        }

        fn ask(&self, key: u64, urgent: bool) {
            self.ask_named(key, urgent, "rf-thumb-no-such-file.jpg");
        }

        fn ask_named(&self, key: u64, urgent: bool, name: &str) {
            let mut r = Request::new(key, std::env::temp_dir().join(name), 64, Kind::Thumbnail);
            r.urgent = urgent;
            self.pool.request(r);
        }
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Arrow keys through many files must not queue a decode per file: while both lane threads are busy, a burst of
    /// urgent requests leaves exactly `URGENT_KEEP` waiting (the newest) and answers every older one as dropped.
    #[test]
    fn a_burst_of_urgent_requests_keeps_only_the_newest() {
        let t = GatedPool::new(1);
        for key in 1..=LANE_THREADS as u64 {
            t.ask(key, true);
            assert_eq!(t.entered.recv_timeout(WAIT).unwrap(), key, "the lane thread took it");
        }
        // (the lane is now full of work: nothing below can start)
        assert!(!t.pool.urgent_waiting());
        for key in 100..110u64 {
            t.ask(key, true);
        }
        assert!(t.pool.urgent_waiting());
        let mut dropped = Vec::new();
        for _ in 0..(10 - URGENT_KEEP) {
            let s = t.seen.recv_timeout(WAIT).unwrap();
            assert!(s.dropped && s.urgent, "an older request was answered as dropped");
            dropped.push(s.key);
        }
        dropped.sort_unstable();
        assert_eq!(dropped, (100..110 - URGENT_KEEP as u64).collect::<Vec<_>>(), "the oldest ones are the dropped");
        assert!(t.seen.try_recv().is_err(), "nothing else was answered while the lane was busy");
        t.open();
        let mut made = Vec::new();
        while made.len() < LANE_THREADS + URGENT_KEEP {
            let s = t.seen.recv_timeout(WAIT).unwrap();
            assert!(!s.dropped && s.urgent);
            made.push(s.key);
        }
        made.sort_unstable();
        let mut want: Vec<u64> = (1..=LANE_THREADS as u64).chain(110 - URGENT_KEEP as u64..110).collect();
        want.sort_unstable();
        assert_eq!(made, want, "the two that were being made and the newest waiting ones");
    }

    /// The picture the user looks at is not behind the list's tiles: with every worker stopped on one, an urgent
    /// request is still answered, by a thread at normal priority (a worker's is lower: it runs in background mode).
    #[test]
    fn an_urgent_request_does_not_wait_for_busy_workers() {
        let t = GatedPool::new(2);
        t.ask(1, false);
        t.ask(2, false);
        let mut stopped = [t.entered.recv_timeout(WAIT).unwrap(), t.entered.recv_timeout(WAIT).unwrap()];
        stopped.sort_unstable();
        assert_eq!(stopped, [1, 2], "both workers are stopped on a tile");
        t.ask(150, true);
        let s = t.seen.recv_timeout(WAIT).expect("the urgent request is answered while the workers are busy");
        assert_eq!((s.key, s.dropped, s.urgent), (150, false, true));
        assert_eq!(s.priority, 0, "the lane runs at normal priority");
        t.open();
        let mut workers = Vec::new();
        for _ in 0..2 {
            workers.push(t.seen.recv_timeout(WAIT).unwrap());
        }
        assert!(workers.iter().all(|w| !w.urgent && w.priority < 0), "the workers run below normal priority");
    }

    /// Issue 2397: as many slow thumbnail handlers as there are workers held every worker, and the
    /// pictures of the same folder waited behind them. With both workers stopped on such a file, a
    /// picture is still answered by the worker that takes only quick requests.
    #[test]
    fn a_picture_does_not_wait_for_slow_thumbnail_handlers() {
        let t = GatedPool::new(2);
        t.ask_named(1, false, "rf-thumb-no-such-file.skp");
        t.ask_named(2, false, "rf-thumb-no-such-file.3dm");
        let mut stopped = [t.entered.recv_timeout(WAIT).unwrap(), t.entered.recv_timeout(WAIT).unwrap()];
        stopped.sort_unstable();
        assert_eq!(stopped, [1, 2], "both workers are stopped on a slow handler file");
        t.ask_named(150, false, "rf-thumb-no-such-file.jpg");
        let s = t.seen.recv_timeout(WAIT).expect("the picture is answered while the workers are busy");
        assert_eq!((s.key, s.dropped, s.urgent), (150, false, false));
        t.open();
        for _ in 0..2 {
            assert!(t.seen.recv_timeout(WAIT).unwrap().key < 100, "the slow files are answered after the gate opens");
        }
    }

    #[test]
    fn only_a_read_only_or_system_folder_can_have_an_icon_of_its_own() {
        const DIR: u32 = 0x10;
        assert!(!folder_has_own_icon(DIR));
        assert!(!folder_has_own_icon(DIR | 0x2), "hidden");
        assert!(!folder_has_own_icon(DIR | 0x20 | 0x2000), "archive, not indexed");
        assert!(folder_has_own_icon(DIR | 0x1));
        assert!(folder_has_own_icon(DIR | 0x4));
        assert!(folder_has_own_icon(DIR | 0x1 | 0x4 | 0x2));
    }

    /// On the system the tests run on: a folder given an icon of its own (as Properties > Customize does) is marked the way
    /// `folder_has_own_icon` looks for, and the shell gives it a picture that is not the plain folder's.
    #[test]
    fn a_folder_with_its_own_icon_gets_its_own_picture() {
        let base = std::env::temp_dir().join(format!("rf-foldericon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (plain, own) = (base.join("plain"), base.join("own"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        // (shell32's icon 15 is the computer: nothing like a folder)
        crate::folder_custom::set_folder_icon(&own, Some((r"C:\Windows\System32\shell32.dll", 15))).unwrap();
        let attrs_of = |p: &Path| unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(windows::core::PCWSTR(crate::wide::wide(p).as_ptr())) };
        let (a_plain, a_own) = (attrs_of(&plain), attrs_of(&own));
        let (i_plain, i_own) = (get_image(&plain, 32, Kind::Icon).unwrap(), get_image(&own, 32, Kind::Icon).unwrap());
        let (t_plain, t_own) = (get_image(&plain, 32, Kind::Thumbnail).unwrap(), get_image(&own, 32, Kind::Thumbnail).unwrap());
        // (the folder is read-only now: take the mark off so that the scratch folder can be removed)
        let _ = crate::folder_custom::set_folder_icon(&own, None);
        let _ = std::fs::remove_dir_all(&base);
        assert!(!folder_has_own_icon(a_plain) && folder_has_own_icon(a_own), "plain {a_plain:#x}, customised {a_own:#x}");
        assert!(i_plain.data != i_own.data, "the customised folder's picture is the plain folder's");
        assert!(t_plain.data != t_own.data, "the customised folder's thumbnail must keep its custom icon");
    }

    /// A request that wants a folder plain gets the folder's icon though it asks for a thumbnail; a file asked for the same way
    /// keeps its picture (issue 4899: a bookmark is either).
    #[test]
    fn a_plain_folder_request_gets_the_icon_of_a_folder_and_the_picture_of_a_file() {
        let base = std::env::temp_dir().join(format!("rf-plainfolder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let photo = base.join("photo.png");
        image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 30, 30, 255])).save(&photo).unwrap();
        let ask = |path: &Path| {
            let mut r = Request::new(1, path.to_path_buf(), 32, Kind::Thumbnail);
            r.plain_folder = true;
            make_or_read(&r).unwrap()
        };
        let (folder, icon) = (ask(&base), get_image(&base, 32, Kind::Icon).unwrap());
        let (file, picture) = (ask(&photo), get_image(&photo, 32, Kind::Thumbnail).unwrap());
        let _ = std::fs::remove_dir_all(&base);
        assert!(folder.data == icon.data, "the folder is not its plain icon");
        assert!(file.data == picture.data, "the file lost its picture");
    }

    #[test]
    fn an_icon_that_is_not_ready_yet_is_asked_for_again() {
        let pending = || windows::core::Error::from_hresult(windows::core::HRESULT(0x8000000A_u32 as i32));
        let mut asked = 0;
        let got = super::once_ready(|| {
            asked += 1;
            if asked < 3 { Err(pending()) } else { Ok(asked) }
        });
        assert_eq!(got.unwrap(), 3);
        let mut asked = 0;
        assert!(super::once_ready(|| -> windows::core::Result<()> { asked += 1; Err(pending()) }).is_err());
        assert_eq!(asked, 9, "and not for ever");
        let mut asked = 0;
        assert!(super::once_ready(|| -> windows::core::Result<()> { asked += 1; Err(windows::core::Error::from_hresult(windows::core::HRESULT(-1))) }).is_err());
        assert_eq!(asked, 1, "another error is final");
    }

    /// A desktop.ini in a folder that is neither read-only nor a system folder is not read, as the shell does not read it: the
    /// folder is drawn as a plain one (issue 917, a Synology share's `#recycle` naming the Recycle Bin icon).
    #[test]
    fn an_unmarked_folder_with_a_desktop_ini_is_drawn_plain() {
        let base = std::env::temp_dir().join(format!("rf-foldericon-unmarked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (plain, recycle) = (base.join("plain"), base.join("#recycle"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&recycle).unwrap();
        std::fs::write(recycle.join("desktop.ini"), "[.ShellClassInfo]\r\nIconFile=%SystemRoot%\\system32\\SHELL32.dll\r\nIconIndex=32\r\n").unwrap();
        let (i_plain, i_recycle) = (get_image(&plain, 32, Kind::Icon).unwrap(), get_image(&recycle, 32, Kind::Icon).unwrap());
        let _ = std::fs::remove_dir_all(&base);
        assert!(i_plain.data == i_recycle.data, "an unmarked folder took the icon its desktop.ini names");
    }

    #[test]
    fn icon_for_exe_and_folder() {
        let exe = PathBuf::from(r"C:\Windows\explorer.exe");
        let img = get_image(&exe, 32, Kind::Icon).unwrap();
        assert!(img.width >= 32 && img.height >= 32);
        assert!(img.data.chunks_exact(4).any(|p| p[3] > 0));
        let dir = get_image(Path::new(r"C:\Windows"), 32, Kind::Icon).unwrap();
        assert!(dir.width > 0);
    }

    /// Builds a valid uncompressed 16x16 24-bit BMP filled with a solid `(r, g, b)` colour (always 822 bytes).
    fn solid_bmp_16x16(r: u8, g: u8, b: u8) -> Vec<u8> {
        let pixel_bytes = 16 * 16 * 3u32;
        let file_size = 54 + pixel_bytes;
        let mut out = Vec::with_capacity(file_size as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&file_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        out.extend_from_slice(&16i32.to_le_bytes());
        out.extend_from_slice(&16i32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&pixel_bytes.to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..(16 * 16) {
            out.extend_from_slice(&[b, g, r]);
        }
        out
    }

    #[test]
    fn named_refresh_leaves_neighbours_alone_until_f5() {
        let dir = Path::new("named-refresh-4192");
        let name = "a.b.JPG";
        refresh_named_pictures(dir, &[name.into()]);
        let first = picture_generation(dir, name);
        assert_ne!(first, 0);
        assert_eq!(picture_generation(dir, "a.b.NEF"), 0);
        refresh_named_pictures(dir, &[name.into()]);
        assert_ne!(picture_generation(dir, name), first);
        refresh_pictures_of(dir);
        assert_eq!(picture_generation(dir, name), refresh_generation(dir));
        assert_ne!(picture_generation(dir, "a.b.NEF"), 0);
    }

    /// Issue #4192: pressing F5 bumps the generation only for the refreshed folder (case-insensitive, trailing-slash safe).
    #[test]
    fn refresh_pictures_of_bumps_generation_for_that_folder_only() {
        let a = PathBuf::from(format!(r"C:\rf-refresh-gen-{}\AlbumA", std::process::id()));
        let a_slash = PathBuf::from(format!(r"c:\rf-refresh-gen-{}\albuma\", std::process::id()));
        let b = PathBuf::from(format!(r"C:\rf-refresh-gen-{}\AlbumB", std::process::id()));
        assert_eq!(refresh_generation(&a), 0);
        assert_eq!(refresh_generation(&b), 0);
        refresh_pictures_of(&a);
        let g1 = refresh_generation(&a);
        assert!(g1 >= 1);
        assert_eq!(refresh_generation(&a_slash), g1);
        assert_eq!(refresh_generation(&b), 0, "unrelated folders stay untouched");
        refresh_pictures_of(&a_slash);
        assert!(refresh_generation(&a) > g1);
    }

    /// Issue #4192: pressing F5 rebuilds an image thumbnail directly from disk and refreshes the disk cache entry even
    /// when an external batch tool overwrote the image while preserving both `Date Modified` and exact byte size.
    #[test]
    fn refresh_pictures_of_bypasses_stale_disk_cache_and_rebuilds_same_mtime_image() {
        let base = std::env::temp_dir().join(format!(
            "rf-thumb-f5-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let folder = base.join("photos");
        let cache_dir = base.join("cache");
        std::fs::create_dir_all(&folder).unwrap();
        let img_path = folder.join("shot.bmp");
        std::fs::write(&img_path, solid_bmp_16x16(240, 10, 10)).unwrap();
        let preserved_mtime = std::fs::metadata(&img_path).unwrap().modified().unwrap();
        let size = std::fs::metadata(&img_path).unwrap().len();
        let mtime_ns = preserved_mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;

        let store = Arc::new(crate::thumb_disk::Store::new(cache_dir, 16 << 20));
        let key = crate::thumb_disk::Key::new(&img_path, size, mtime_ns, 64, 0, 1);
        // Seed the disk cache with the initial red thumbnail.
        let red = crate::look::decode::own_picture_thumbnail(&img_path, 64).unwrap();
        assert!(store.put(&key, &red));

        // External tool overwrites the file with a blue image of identical byte size while preserving mtime.
        std::fs::write(&img_path, solid_bmp_16x16(10, 10, 240)).unwrap();
        std::fs::OpenOptions::new().write(true).open(&img_path).unwrap().set_modified(preserved_mtime).unwrap();
        assert_eq!(std::fs::metadata(&img_path).unwrap().len(), size);

        let req = Request::new(1, img_path.clone(), 64, Kind::Thumbnail);
        // Before F5, same path + size + mtime hits the disk cache and returns the red image.
        let before = make_or_read_with_cache(&req, |_, _, _, _| Some((store.clone(), key.clone()))).unwrap();
        assert!(before.data[2] > 180 && before.data[0] < 80, "expected cached red BGRA, got {:?}", &before.data[..4]);

        // After F5, make_or_read bypasses the stale cache, decodes the new blue image, and updates the disk cache.
        refresh_pictures_of(&folder);
        let after = make_or_read_with_cache(&req, |_, _, _, _| Some((store.clone(), key.clone()))).unwrap();
        assert!(after.data[0] > 180 && after.data[2] < 80, "expected rebuilt blue BGRA, got {:?}", &after.data[..4]);

        // Subsequent reads for the same generation hit the updated disk cache and still return blue.
        let cached_again = store.get(&key).unwrap();
        assert!(cached_again.data[0] > 180 && cached_again.data[2] < 80, "disk cache should hold the rebuilt blue image");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Which shell names are a portable device's items (a phone's photos over USB): below This PC, and not This PC itself.
    #[test]
    fn a_phones_items_are_told_from_other_names() {
        let phone = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_04e8&pid_6860&ms_comp_mtp&samsung_android#8&35eb5018&0&0000#{6ac27878-a6fa-4155-ba85-f98f491d4f33}\SID-{10001,,114154254336}\{88C035FA-0000-0000-0000-000000000000}";
        assert!(on_device(Path::new(phone)));
        assert!(on_device(Path::new(&phone.to_lowercase())), "letters' case does not matter");
        assert!(on_device(Path::new(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\uuid:7d5896dc-d2be-4a2a-919d-0355b639a99d")));
        for other in [
            r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            r"::{645FF040-5081-101B-9F08-00AA002F954E}",
            r"C:\DCIM\Camera\a.jpg",
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "",
        ] {
            assert!(!on_device(Path::new(other)), "{other}");
        }
    }

    /// A phone hands its files over one request at a time: its pictures are made `DEVICE_AT_ONCE` at a time, and a worker that
    /// would be one more takes another place's picture instead, or nothing, until one of the phone's is made.
    #[test]
    fn a_phones_pictures_are_made_two_at_a_time() {
        let phone = |n: u64| PathBuf::from(format!(r"::{{20D04FE0-3AEA-1069-A2D8-08002B30309D}}\\\?\usb#vid_04e8&pid_6860#{{6ac27878}}\SID-{{10001,,1}}\{{{n:08X}-0000-0000-0000-000000000000}}"));
        let mut stack: Vec<Request> = (1..=3).map(|n| Request::new(n, phone(n), 96, Kind::Thumbnail)).collect();
        stack.push(Request::new(9, std::env::temp_dir().join("a.jpg"), 96, Kind::Thumbnail));
        let busy = AtomicUsize::new(0);
        let take = |stack: &mut Vec<Request>| take_next(stack, false, &busy).map(|r| r.key);
        assert_eq!(take(&mut stack), Some(1));
        assert_eq!(take(&mut stack), Some(2));
        assert_eq!(take(&mut stack), Some(9), "a third of the phone's waits: the disk's picture goes first");
        assert_eq!(take(&mut stack), None, "only the phone's is left, and two of its are being made");
        busy.fetch_sub(1, Ordering::SeqCst);
        assert_eq!(take(&mut stack), Some(3), "one of the phone's was made: the next one is taken");
        assert_eq!(busy.load(Ordering::SeqCst), DEVICE_AT_ONCE);
    }

    #[test]
    fn url_icon_parses_internet_shortcut_section() {
        let steam = "\u{feff}[{000214A0-0000-0000-C000-000000000046}]\r\nProp3=19,0\r\n[InternetShortcut]\r\n; comment\r\n# another\r\nIconIndex=0\r\nURL=steam://rungameid/1948280\r\nIconFile=C:\\Program Files (x86)\\Steam\\steam\\games\\stacklands.ico\r\n[Other]\r\nIconFile=C:\\wrong.ico\r\n";
        assert_eq!(
            parse_url_icon(steam),
            Some((r"C:\Program Files (x86)\Steam\steam\games\stacklands.ico".to_string(), 0))
        );
        // quoted path, negative resource index, case-insensitive section/keys
        let quoted = "[internetshortcut]\niconfile = \"C:\\Icons\\my game.dll\"\niconindex = -101\n";
        assert_eq!(parse_url_icon(quoted), Some((r"C:\Icons\my game.dll".to_string(), -101)));
        // missing or empty IconFile returns None
        assert_eq!(parse_url_icon("[InternetShortcut]\nURL=https://example.com\n"), None);
        assert_eq!(parse_url_icon("[InternetShortcut]\nIconFile=\"\"\n"), None);
        assert_eq!(parse_url_icon("[OtherSection]\nIconFile=C:\\a.ico\n"), None);
    }

    #[test]
    fn url_icon_resolves_local_and_rejects_remote_paths() {
        let local_url = Path::new(r"C:\Users\alice\Desktop\Stacklands.url");
        // relative path resolves next to the .url file
        assert_eq!(
            resolve_url_icon_path(local_url, r"icons\game.ico"),
            Some(PathBuf::from(r"C:\Users\alice\Desktop\icons\game.ico"))
        );
        // allowlisted env var expands; unknown env var stays literal (security rule)
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        assert_eq!(
            resolve_url_icon_path(local_url, r"%SystemRoot%\System32\shell32.dll"),
            Some(PathBuf::from(format!(r"{sysroot}\System32\shell32.dll")))
        );
        let unexpanded = resolve_url_icon_path(local_url, r"%RF_NOT_ALLOWLISTED_SECRET%\icon.ico").unwrap();
        assert!(unexpanded.to_string_lossy().contains("%RF_NOT_ALLOWLISTED_SECRET%"));
        // remote UNC and URL schemes are rejected for local .url files
        assert_eq!(resolve_url_icon_path(local_url, r"\\evil\share\icon.ico"), None);
        assert_eq!(resolve_url_icon_path(local_url, "https://example.com/favicon.ico"), None);
        // same-share UNC is permitted
        let unc_url = Path::new(r"\\nas\games\Stacklands.url");
        assert_eq!(
            resolve_url_icon_path(unc_url, r"\\nas\games\stacklands.ico"),
            Some(PathBuf::from(r"\\nas\games\stacklands.ico"))
        );
        assert_eq!(resolve_url_icon_path(unc_url, r"\\other\share\stacklands.ico"), None);
    }

    #[test]
    fn url_icon_decodes_local_ico_without_gray_border_at_60px() {
        let base = std::env::temp_dir().join(format!(
            "rf-url-icon-6472-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        // Build a synthetic 256x256 PNG-in-ICO: opaque colored square in the center, fully transparent outer margin & corners.
        let mut rgba = image::RgbaImage::from_pixel(256, 256, image::Rgba([0, 0, 0, 0]));
        for y in 48..208 {
            for x in 48..208 {
                rgba.put_pixel(x, y, image::Rgba([40, 180, 90, 255]));
            }
        }
        let mut png_bytes = Vec::new();
        rgba.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png).unwrap();
        let mut ico = Vec::with_capacity(22 + png_bytes.len());
        ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        ico.extend_from_slice(&[0, 0, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(png_bytes.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&png_bytes);
        let ico_path = base.join("stacklands.ico");
        std::fs::write(&ico_path, &ico).unwrap();

        let url_path = base.join("Stacklands.url");
        let url_body = format!(
            "[InternetShortcut]\r\nURL=steam://rungameid/1948280\r\nIconIndex=0\r\nIconFile={}\r\n",
            ico_path.display()
        );
        std::fs::write(&url_path, url_body.as_bytes()).unwrap();

        // 125% scaling + Medium (48) desktop icon = 60 physical px (icon_step 64 > 48).
        // get_image returns the full borderless frame (preserving high-DPI sharpness when fit == None), and
        // fit_to(..., 60) matches make_or_read's single-pass scaling to the desktop's 60 px slot.
        let raw = get_image(&url_path, 60, Kind::Icon).expect("local .url icon should load");
        assert_eq!((raw.width, raw.height), (256, 256));
        let img = fit_to(raw, 60);
        assert_eq!((img.width, img.height), (60, 60));
        let alpha_at = |x: u32, y: u32| img.data[((y * img.width + x) * 4 + 3) as usize];
        // Center is opaque green (BGRA)
        let center_o = ((30 * img.width + 30) * 4) as usize;
        assert_eq!(img.data[center_o + 3], 255);
        assert!(img.data[center_o + 1] > 150, "expected green center pixel, got {:?}", &img.data[center_o..center_o + 4]);
        // Entire 1 px outer perimeter and all 4 corners remain fully transparent (no gray shell border)
        for i in 0..60 {
            assert_eq!(alpha_at(i, 0), 0, "top border pixel ({i}, 0) must stay transparent");
            assert_eq!(alpha_at(i, 59), 0, "bottom border pixel ({i}, 59) must stay transparent");
            assert_eq!(alpha_at(0, i), 0, "left border pixel (0, {i}) must stay transparent");
            assert_eq!(alpha_at(59, i), 0, "right border pixel (59, {i}) must stay transparent");
        }

        // Online-only .url or .ico placeholders must be skipped without reading/hydrating them.
        {
            use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
            let set_attr = |p: &Path, attr| {
                let w = wide(p);
                unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), attr) }.unwrap();
            };
            set_attr(&ico_path, FILE_ATTRIBUTE_OFFLINE);
            assert!(url_icon(&url_path, 60).is_none(), "online-only .ico must not be read");
            set_attr(&ico_path, FILE_ATTRIBUTE_NORMAL);
            assert!(url_icon(&url_path, 60).is_some());

            set_attr(&url_path, FILE_ATTRIBUTE_OFFLINE);
            assert!(url_icon(&url_path, 60).is_none(), "online-only .url must not be read");
            set_attr(&url_path, FILE_ATTRIBUTE_NORMAL);
        }

        // A .url without IconFile returns None from url_icon so callers fall back cleanly to the shell.
        let plain_url = base.join("Plain.url");
        std::fs::write(&plain_url, b"[InternetShortcut]\r\nURL=https://example.com\r\n").unwrap();
        assert!(url_icon(&plain_url, 60).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn kept_icon_cache_kind_is_distinct_from_other_kinds() {
        assert!(!matches!(KEPT_ICON, 1 | 2 | 6 | 7));
        assert_ne!(KEPT_ICON, KEPT_VIDEO);
        assert_ne!(KEPT_ICON, KEPT_FOLDER);
    }

    // ---- Issue #3766: fallback file-type icon when UserChoice is missing

    #[test]
    fn fallback_default_icon_parser_handles_paths_quotes_env_and_rejects_invalid() {
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let progfiles = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());

        // Standard path with index, negative resource ID, quoted variants, commas in path, missing index
        assert_eq!(
            parse_default_icon(r"C:\Program Files\7-Zip\7z.dll,0"),
            Some((PathBuf::from(r"C:\Program Files\7-Zip\7z.dll"), 0))
        );
        assert_eq!(
            parse_default_icon(r"C:\Windows\System32\zipfldr.dll,-101"),
            Some((PathBuf::from(r"C:\Windows\System32\zipfldr.dll"), -101))
        );
        assert_eq!(
            parse_default_icon(r#""C:\path\a.dll",0"#),
            Some((PathBuf::from(r"C:\path\a.dll"), 0))
        );
        assert_eq!(
            parse_default_icon(r#""C:\path\a.dll,0""#),
            Some((PathBuf::from(r"C:\path\a.dll"), 0))
        );
        assert_eq!(
            parse_default_icon(r#""C:\a,b\c.dll",-5"#),
            Some((PathBuf::from(r"C:\a,b\c.dll"), -5))
        );
        assert_eq!(
            parse_default_icon(r#""C:\a,b\c.dll""#),
            Some((PathBuf::from(r"C:\a,b\c.dll"), 0))
        );
        assert_eq!(
            parse_default_icon(r"C:\Program Files\7-Zip\7z.dll"),
            Some((PathBuf::from(r"C:\Program Files\7-Zip\7z.dll"), 0))
        );

        // Environment variable expansion and bare system DLL resolution
        assert_eq!(
            parse_default_icon(r"%SystemRoot%\System32\zipfldr.dll,-101"),
            Some((PathBuf::from(format!(r"{sysroot}\System32\zipfldr.dll")), -101))
        );
        assert_eq!(
            parse_default_icon(r"%ProgramFiles%\7-Zip\7z.dll,0"),
            Some((PathBuf::from(format!(r"{progfiles}\7-Zip\7z.dll")), 0))
        );
        assert_eq!(
            parse_default_icon("zipfldr.dll,-101"),
            Some((PathBuf::from(format!(r"{sysroot}\System32\zipfldr.dll")), -101))
        );
        assert_eq!(
            parse_default_icon("shell32.dll,3"),
            Some((PathBuf::from(format!(r"{sysroot}\System32\shell32.dll")), 3))
        );

        // Rejects empty, %1 variants, indirect @ strings, generic icons, and UNC/device paths
        for rejected in [
            "",
            "   ",
            "%1",
            "\"%1\"",
            "%1,0",
            "@%1",
            r"@%SystemRoot%\System32\shell32.dll,-100",
            "shell32.dll,0",
            "shell32.dll,-1",
            "imageres.dll,-2",
            "imageres.dll,1",
            r"C:\Windows\System32\SHELL32.DLL,0",
            r"%SystemRoot%\System32\imageres.dll,-2",
            r"\\server\share\x.dll,0",
            "//server/share/x.dll,0",
            r"\\.\pipe\x,0",
        ] {
            assert_eq!(parse_default_icon(rejected), None, "should reject {rejected:?}");
        }
    }

    #[derive(Default)]
    struct MockFallbackReg {
        hkcu: std::collections::HashMap<(String, String), String>,
        hkcr: std::collections::HashMap<(String, String), String>,
        hkcr_keys: std::collections::HashSet<String>,
        assoc: std::collections::HashMap<String, String>,
    }

    impl MockFallbackReg {
        fn set_hkcu(&mut self, subkey: &str, value: &str, data: &str) {
            self.hkcu.insert((subkey.to_ascii_lowercase(), value.to_ascii_lowercase()), data.to_string());
        }
        fn set_hkcr(&mut self, subkey: &str, value: &str, data: &str) {
            self.hkcr.insert((subkey.to_ascii_lowercase(), value.to_ascii_lowercase()), data.to_string());
            self.hkcr_keys.insert(subkey.to_ascii_lowercase());
        }
        fn add_hkcr_key(&mut self, subkey: &str) {
            self.hkcr_keys.insert(subkey.to_ascii_lowercase());
        }
        fn set_assoc(&mut self, ext: &str, icon: &str) {
            self.assoc.insert(ext.to_ascii_lowercase(), icon.to_string());
        }
    }

    impl FallbackReg for MockFallbackReg {
        fn hkcu_string(&self, subkey: &str, value: &str) -> Option<String> {
            self.hkcu.get(&(subkey.to_ascii_lowercase(), value.to_ascii_lowercase())).cloned()
        }
        fn hkcr_string(&self, subkey: &str, value: &str) -> Option<String> {
            self.hkcr.get(&(subkey.to_ascii_lowercase(), value.to_ascii_lowercase())).cloned()
        }
        fn hkcr_key_exists(&self, subkey: &str) -> bool {
            self.hkcr_keys.contains(&subkey.to_ascii_lowercase())
        }
        fn assoc_default_icon(&self, ext: &str) -> Option<String> {
            self.assoc.get(&ext.to_ascii_lowercase()).cloned()
        }
    }

    #[test]
    fn fallback_decision_respects_userchoice_assoc_iconhandler_curver_and_unique_exts() {
        // 1. No UserChoice, no UserChoiceLatest, missing/generic AssocQuery -> resolves HKCR\.7z -> 7-Zip.7z -> DefaultIcon
        let mut reg = MockFallbackReg::default();
        reg.set_hkcr(".7z", "", "7-Zip.7z");
        reg.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        assert_eq!(
            resolve_fallback_icon_with("7z", &reg),
            Some((PathBuf::from(r"C:\Program Files\7-Zip\7z.dll"), 0))
        );
        // Generic AssocQuery result still triggers fallback
        reg.set_assoc("7z", r"C:\Windows\System32\shell32.dll,0");
        assert_eq!(
            resolve_fallback_icon_with("7z", &reg),
            Some((PathBuf::from(r"C:\Program Files\7-Zip\7z.dll"), 0))
        );

        // 2. Classic UserChoice set -> returns None
        let mut with_uc = MockFallbackReg::default();
        with_uc.set_hkcr(".7z", "", "7-Zip.7z");
        with_uc.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        with_uc.set_hkcu(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.7z\UserChoice", "ProgId", "WinRAR");
        assert_eq!(resolve_fallback_icon_with("7z", &with_uc), None);

        // 3. Win11 24H2/26H2 UserChoiceLatest\ProgId set -> returns None
        let mut with_ucl = MockFallbackReg::default();
        with_ucl.set_hkcr(".7z", "", "7-Zip.7z");
        with_ucl.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        with_ucl.set_hkcu(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.7z\UserChoiceLatest\ProgId", "ProgId", "7-Zip.7z");
        assert_eq!(resolve_fallback_icon_with("7z", &with_ucl), None);

        // 4. AssocQuery returns a real non-generic icon -> returns None
        let mut with_assoc = MockFallbackReg::default();
        with_assoc.set_hkcr(".7z", "", "7-Zip.7z");
        with_assoc.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        with_assoc.set_assoc("7z", r"C:\Program Files\WinRAR\WinRAR.exe,0");
        assert_eq!(resolve_fallback_icon_with("7z", &with_assoc), None);

        // 5. ShellEx\IconHandler on <ProgId> or .<ext> -> returns None
        let mut with_prog_handler = MockFallbackReg::default();
        with_prog_handler.set_hkcr(".7z", "", "7-Zip.7z");
        with_prog_handler.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        with_prog_handler.add_hkcr_key(r"7-Zip.7z\ShellEx\IconHandler");
        assert_eq!(resolve_fallback_icon_with("7z", &with_prog_handler), None);

        let mut with_ext_handler = MockFallbackReg::default();
        with_ext_handler.set_hkcr(".7z", "", "7-Zip.7z");
        with_ext_handler.set_hkcr(r"7-Zip.7z\DefaultIcon", "", r"C:\Program Files\7-Zip\7z.dll,0");
        with_ext_handler.add_hkcr_key(r".7z\ShellEx\IconHandler");
        assert_eq!(resolve_fallback_icon_with("7z", &with_ext_handler), None);

        // 6. CurVer indirection resolves <CurVer>\DefaultIcon first
        let mut with_curver = MockFallbackReg::default();
        with_curver.set_hkcr(".abc", "", "App.Doc");
        with_curver.set_hkcr(r"App.Doc\CurVer", "", "App.Doc.2");
        with_curver.set_hkcr(r"App.Doc\DefaultIcon", "", r"C:\App\old.dll,0");
        with_curver.set_hkcr(r"App.Doc.2\DefaultIcon", "", r"C:\App\new.dll,2");
        assert_eq!(
            resolve_fallback_icon_with("abc", &with_curver),
            Some((PathBuf::from(r"C:\App\new.dll"), 2))
        );

        // 7. DefaultIcon is %1 or generic -> returns None
        let mut pct1 = MockFallbackReg::default();
        pct1.set_hkcr(".custom", "", "Custom.File");
        pct1.set_hkcr(r"Custom.File\DefaultIcon", "", "%1");
        assert_eq!(resolve_fallback_icon_with("custom", &pct1), None);

        let mut generic = MockFallbackReg::default();
        generic.set_hkcr(".custom", "", "Custom.File");
        generic.set_hkcr(r"Custom.File\DefaultIcon", "", "imageres.dll,-2");
        assert_eq!(resolve_fallback_icon_with("custom", &generic), None);

        // 8. Unique-icon extensions never take the fallback
        for ext in ["exe", "msi", "appinstaller", "lnk", "ico", "url", "cdr"] {
            assert!(has_unique_icon(ext), "{ext} must remain a unique-icon extension");
        }
    }

    #[test]
    fn fallback_extracts_system_icon_at_multiple_sizes_and_forget_clears_cache() {
        let (path, idx) = parse_default_icon("shell32.dll,3").expect("shell32.dll,3 should parse");
        for size in [16u32, 32, 64] {
            let bgra = crate::dock::iconload::extract_icon_file(&path, idx, icon_step(size))
                .map(|b| fit_to(b, size))
                .expect("system icon should extract");
            assert!(bgra.width > 0 && bgra.height > 0 && bgra.width.max(bgra.height) <= size, "size={size}, got {}x{}", bgra.width, bgra.height);
            assert_eq!(bgra.data.len(), (bgra.width as usize) * (bgra.height as usize) * 4);
            assert!(bgra.data.chunks_exact(4).any(|p| p[3] > 0), "extracted icon should have visible pixels");
        }

        // Cache invalidation via forget_icon_registrations()
        let key = "rf_test_fallback_cache_3766".to_string();
        FALLBACK_TYPE_ICON.lock().get_or_insert_with(Default::default).insert(key.clone(), Some((path, idx)));
        assert!(FALLBACK_TYPE_ICON.lock().as_ref().is_some_and(|m| m.contains_key(&key)));
        forget_icon_registrations();
        assert!(FALLBACK_TYPE_ICON.lock().is_none(), "forget_icon_registrations must clear FALLBACK_TYPE_ICON");
    }
}
