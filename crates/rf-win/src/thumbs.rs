//! Shell icons and thumbnails via IShellItemImageFactory, decoded to BGRA pixels.
//! Blocking + COM: call from the worker pool (`ThumbPool`), never the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DIBSECTION, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
    HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::core::PCWSTR;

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

/// Whether the thumbnail provider the shell would load for a picture type is a DLL from outside Windows (a NAS vendor's, a codec
/// pack's), looked up once per extension. Only then are the pictures of that type decoded here first (see `get_image`).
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
    // Windows' PDF engine on a thread of its own (it wants a multithreaded apartment)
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
    if path.starts_with(stand_in_dir()) && !path.exists() {
        let _ = std::fs::create_dir_all(stand_in_dir());
        let _ = if path.file_name().is_some_and(|n| n == "folder") { std::fs::create_dir(path) } else { std::fs::write(path, b"") };
    }
    if matches!(kind, Kind::Thumbnail) {
        if let Some(b) = design_thumbnail(path, size) {
            return Ok(b);
        }
        // a camera JPEG or RAW from the preview the camera put inside the file (see `embedded_thumb`): tens of times faster than
        // the shell's decode of the whole picture; a file without such a preview goes on to the shell
        if crate::embedded_thumb::handles(path)
            && let Some(b) = crate::embedded_thumb::thumbnail(path, size)
        {
            return Ok(b);
        }
        // a big JPEG without such a preview from the average of its 8x8 blocks (see `dc_thumb`): 20-28 ms against the shell's
        // 166-244 ms; a small, progressive or otherwise unusual file goes on to the shell
        if let Some(b) = crate::dc_thumb::thumbnail(path, size) {
            return Ok(b);
        }
        // a video's first picture decoded on the graphics card by our own engine (4K HEVC 24 ms against the shell's ~400 ms); a
        // file or codec it cannot do, a black first picture, an error, a timeout and a panic all go on to the shell
        if crate::embedded_thumb::enabled()
            && let Some(f) = VIDEO_THUMBNAIL.get()
            && let Some(b) = f(path, size)
        {
            return Ok(b);
        }
        // SVG drawings from the file itself (issue 1001): Windows has no thumbnail provider for them either
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            && let Some(b) = crate::look::decode::svg_thumbnail(path, size)
        {
            return Ok(b);
        }
        // Photoshop files from the file itself: Windows has no thumbnail provider for them
        if crate::psd_thumb::handles(path)
            && let Some(b) = crate::psd_thumb::thumbnail(path, size)
        {
            return Ok(b);
        }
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
            return Ok(b);
        }
    }
    // A picture type whose thumbnail provider is a DLL from outside Windows is decoded here first, so that DLL is not loaded into this
    // process for a picture we can read ourselves (issue 3004: a NAS manager's provider crashed the program while a big folder of
    // JPEGs was scrolled). A file our decoders cannot read still goes to the shell, as before.
    if matches!(kind, Kind::Thumbnail)
        && is_common_picture(path)
        && path.extension().and_then(|e| e.to_str()).is_some_and(foreign_picture_provider)
        && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size)
    {
        return Ok(b);
    }
    keep_gdiplus_alive();
    // A provider that never answers must not hold a worker for good (issue 2193): the shell call is made on a thread of its own,
    // with a time limit, and a root that gave two calls that never came back is left alone (see `thumb_limit`).
    match kind {
        Kind::Icon => shell_image(path, size, kind),
        Kind::Thumbnail | Kind::ThumbnailOnly => {
            let p = path.to_path_buf();
            match thumb_limit::run(path, move || shell_image(&p, size, kind)) {
                Ok(answer) => answer,
                Err(why) => {
                    log::warn!("thumbnail: the shell gave no answer for {} ({why:?})", path.display());
                    // a common picture still gets its thumbnail from our own decoders: left to the icon, every picture
                    // asked after a stuck provider showed none, while the preview pane drew the same file
                    if is_common_picture(path)
                        && let Some(b) = crate::look::decode::own_picture_thumbnail(path, size)
                    {
                        return Ok(b);
                    }
                    Err(anyhow::anyhow!("the shell thumbnail did not answer: {why:?}"))
                }
            }
        }
    }
}

/// The shell's picture for `path`: blocking, so only from a worker thread (see [`get_image`]).
fn shell_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
    ensure_com();
    let w = wide(path);
    let factory: IShellItemImageFactory = match unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) } {
        Ok(f) => f,
        // A phone's photo (issue 2978: every one stayed an icon, an Android phone over MTP in the report, an iPhone here): its folder
        // does not take its parsing name back, so it is found the way a phone's folder is opened (see `shellfolder::bind`).
        Err(e) => match path.to_str().filter(|s| s.starts_with("::")) {
            Some(name) => windows::core::Interface::cast(&crate::shellfolder::bind(name).map_err(|_| e)?)?,
            None => return Err(e.into()),
        },
    };
    // A folder preview is drawn by the shell at 256 px. Asked at a medium tile size it can come back flattened with no
    // see through ground and the alpha check below then takes it for a black square and shows the plain folder instead
    // (issue 2495: previews stood at small and large grid sizes and vanished at the medium ones). It is asked at its own
    // size here and brought to the tile by fit_to on the worker.
    let folder = matches!(kind, Kind::Thumbnail) && path.is_dir();
    let thumb_px = thumbnail_ask_px(size, folder);
    let thumb_sz = SIZE { cx: thumb_px as i32, cy: thumb_px as i32 };
    // An icon asked at a size it has no image for (53, 105 px: a tile at 175 %) is stretched by the shell itself, with a dark rim
    // around its edges; it is asked at the next size icons are drawn at and brought down here with a proper filter (issue 253).
    let icon_px = icon_step(size);
    let icon_sz = SIZE { cx: icon_px as i32, cy: icon_px as i32 };
    let get_icon = || unsafe { factory.GetImage(icon_sz, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK) };
    let get_thumb = || unsafe { factory.GetImage(thumb_sz, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0)) };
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
                    return Ok(b);
                }
                (get_icon()?, true)
            }
        },
        Kind::ThumbnailOnly => (get_thumb()?, false),
    };
    let r = hbitmap_to_bgra(hbmp, icon || folder);
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    if matches!(kind, Kind::Icon) {
        return r.map(|b| fit_to(b, size));
    }
    // A folder's preview is the folder drawn with its first pictures in it, on a transparent ground. For some folders (a hidden one,
    // some with programs' pictures in them) the shell hands it over with no alpha at all, and it came out as a black square with the
    // folder in it; for others it hands over a small icon in the middle of a big empty picture (see `is_folder_preview`). Such a
    // folder gets its icon instead.
    if folder && !icon && r.as_ref().is_ok_and(|b| !is_folder_preview(b)) {
        let hbmp = get_icon()?;
        let r = hbitmap_to_bgra(hbmp, true);
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        return r;
    }
    r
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

/// The picture types every PC can show, which our own decoders read without Windows' codecs. Pure.
fn is_common_picture(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["jpg", "jpeg", "jfif", "png", "bmp", "gif", "webp", "tif", "tiff"].iter().any(|x| e.eq_ignore_ascii_case(x))
    })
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
    let hbmp = unsafe { factory.GetImage(sz, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0)) }.ok()?;
    let r = hbitmap_to_bgra(hbmp, false).ok();
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    r
}

fn hbitmap_to_bgra(hbmp: HBITMAP, icon_or_folder: bool) -> anyhow::Result<Bgra> {
    unsafe {
        let mut ds = DIBSECTION::default();
        let n = GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<DIBSECTION>() as i32, Some(&mut ds as *mut _ as *mut _));
        anyhow::ensure!(n as usize >= std::mem::size_of::<BITMAP>(), "GetObject failed");
        let bm = ds.dsBm;
        anyhow::ensure!(!bm.bmBits.is_null() && bm.bmBitsPixel == 32, "unsupported bitmap");
        let w = bm.bmWidth as u32;
        let h = bm.bmHeight.unsigned_abs();
        // Let GDI hand the rows over top-down: the DIB's own row order can't be trusted (for
        // EXIF-rotated photos the shell returns a top-down section that GetObject reports as
        // bottom-up, which turned those thumbnails upside down).
        let mut data = vec![0u8; (w * h * 4) as usize];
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

/// Extensions whose icon differs per file. They must not be cached by extension. CorelDRAW gives each CDR file a picture of its own design as its icon (issue 1966). Cached by extension the first design stood for every CDR file.
/// A type that says so in the registry is one too (issue 2692: Cimatron `.elt` files each carry an icon of their own, and the first
/// one stood for all of them).
pub fn has_unique_icon(ext: &str) -> bool {
    matches!(ext, "exe" | "lnk" | "ico" | "url" | "cur" | "ani" | "scr" | "cpl" | "msc" | "appref-ms" | "website" | "cdr") || registered_per_file_icon(ext)
}

/// Whether a type's registered `DefaultIcon` is `%1` (the file itself holds its icon, as an .exe does), or a program registered an
/// icon handler for it (`ShellEx\IconHandler`, asked for each file). Read once for each extension and kept until the program ends. A
/// type with neither keeps one shared icon for all its files, as before.
fn registered_per_file_icon(ext: &str) -> bool {
    static KNOWN: Mutex<Option<std::collections::HashMap<String, bool>>> = Mutex::new(None);
    if ext.is_empty() || ext.len() > 32 || !ext.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '+' | '~')) {
        return false;
    }
    if let Some(&known) = KNOWN.lock().get_or_insert_with(Default::default).get(ext) {
        return known;
    }
    // (asked outside the lock, as `has_provider` does)
    let found = icon_registration(ext);
    KNOWN.lock().get_or_insert_with(Default::default).insert(ext.to_string(), found);
    found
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
    /// The pixels the picture's box has on the screen, when the asker knows them: a picture that comes out bigger is made to fit
    /// them (`fit_to`). `None` leaves the picture as Windows gave it, which is what every asker that gives its size in the
    /// interface's own pixels counts on (on a scaled display the bigger picture is what keeps it sharp there).
    pub fit: Option<u32>,
    /// A per-file icon (a shortcut's, a program's, a `.url`'s) that may be kept in our thumbnail files (`make_or_read`).
    pub keep_icon: bool,
    /// When it was handed to the pool (for `Response::waited`).
    queued: std::time::Instant,
}

impl Request {
    pub fn new(key: u64, path: PathBuf, size: u32, kind: Kind) -> Self {
        Self { key, path, size, kind, urgent: false, fit: None, keep_icon: false, queued: std::time::Instant::now() }
    }
}

pub struct Response {
    pub key: u64,
    pub image: Option<Arc<Bgra>>,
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
fn urgent_image(path: &Path, size: u32, kind: Kind) -> Option<Bgra> {
    if matches!(kind, Kind::Thumbnail) && crate::pane_picture::handles(path) {
        if let Ok(b) = crate::pane_picture::decode(path, size) {
            return Some(b);
        }
    }
    get_image(path, size, kind).ok()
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
/// The folders refreshed (F5) since the start: the pictures of their programs and shortcuts are made again, not read back.
static REFRESHED: Mutex<Option<std::collections::HashSet<PathBuf>>> = Mutex::new(None);

/// F5 in `dir`. A program or a shortcut replaced by another of the same name can keep its old icon twice over: in our kept
/// pictures and in Windows' own icon cache.
pub fn refresh_pictures_of(dir: &Path) {
    REFRESHED.lock().get_or_insert_with(Default::default).insert(dir.to_path_buf());
}

/// Whether `name` is a file whose picture is its own (a program, an icon, a shortcut).
pub fn has_own_picture(name: &str) -> bool {
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| ["exe", "ico", "lnk", "url", "msi"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

// Pictures kept under 4 and 5 had the colours of straight-alpha icons divided by their alpha a second time.
const KEPT_ICON: u8 = 6;
const KEPT_FOLDER: u8 = 7;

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
    let make = || get_image(&req.path, req.size, req.kind).ok().map(|b| Arc::new(fit_to(b, kept_px(req.size, req.fit))));
    if !matches!(req.kind, Kind::ThumbnailOnly)
        && req.path.to_str().is_some_and(has_own_picture)
        && req.path.parent().is_some_and(|d| REFRESHED.lock().as_ref().is_some_and(|r| r.contains(d)))
    {
        return remade(req);
    }
    let kind = match req.kind {
        Kind::Thumbnail => 1,
        Kind::ThumbnailOnly => 2,
        Kind::Icon if req.keep_icon => KEPT_ICON,
        Kind::Icon => return make(),
    };
    // a folder is not a file: the shell keeps no picture of it, so a tile of a folder of albums was drawn again on every
    // visit, 43 ms a tile against 1.7 ms read back (issue 1342)
    let kind = if req.path.is_dir() { KEPT_FOLDER } else { kind };
    let Some((store, key)) = crate::thumb_disk::key_for(&req.path, req.size, req.fit.unwrap_or(0), kind) else { return make() };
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
                            let image = urgent_image(&req.path, req.size, req.kind).map(Arc::new);
                            on_done(Response { key: req.key, image, dropped: false, waited: started - req.queued, took: started.elapsed(), urgent: true });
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

/// The request to serve next: the newest frame's first. Newest first across frames keeps what was
/// scrolled to ahead of what was scrolled past, but a frame asks for its tiles top to bottom, and
/// taken newest first they filled a freshly opened folder from the bottom row up (#2396).
fn take_next(stack: &mut Vec<Request>, quick_only: bool) -> Option<Request> {
    let i = next_index(stack, |r| r.queued, |r| !quick_only || is_quick(r))?;
    Some(stack.remove(i))
}

/// Whether a request is made here or by a picture type Windows reads quickly, rather than by a
/// thumbnail handler a program registered for its type. A handler can answer slowly for seconds
/// (a Rhino or SketchUp file, issue 2397), so these requests get a worker of their own below and
/// are never left waiting behind as many slow handlers as there are workers.
fn is_quick(req: &Request) -> bool {
    matches!(req.kind, Kind::Icon)
        || is_common_picture(&req.path)
        || crate::embedded_thumb::handles(&req.path)
        || crate::psd_thumb::handles(&req.path)
        || req.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"))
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
        keep_gdiplus_alive();
        for i in 0..=workers {
            let quick_only = i == workers;
            let stack = stack.clone();
            let rx = if quick_only { rx_quick.clone() } else { rx.clone() };
            let on_done = on_done.clone();
            std::thread::Builder::new()
                .name(if quick_only { "rf-thumb-quick".to_string() } else { format!("rf-thumb-{i}") })
                .spawn(move || {
                    if !foreground {
                        unsafe {
                            // Background mode lowers CPU *and* I/O priority: never compete with the user's work.
                            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
                            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                        }
                        // (the shell calls this worker makes run on threads of their own: they start in background mode too)
                        thumb_limit::set_background(true);
                    }
                    ensure_com();
                    while rx.recv().is_ok() {
                        loop {
                            let req = take_next(&mut stack.lock(), quick_only);
                            let Some(req) = req else { break };
                            let started = std::time::Instant::now();
                            let image = make_or_read(&req);
                            on_done(Response { key: req.key, image, dropped: false, waited: started - req.queued, took: started.elapsed(), urgent: false });
                        }
                        // (not the quick worker: refreshing a kept icon can hold it as a slow handler would)
                        if !quick_only {
                            refresh_kept_icons(&stack, foreground);
                        }
                    }
                })
                .ok();
        }
        Self { stack, wake, wake_quick, on_done, lane: std::sync::OnceLock::new() }
    }

    pub fn request(&self, req: Request) {
        if req.urgent {
            return self.request_urgent(req);
        }
        let quick = is_quick(&req);
        let mut s = self.stack.lock();
        // Bound the backlog: drop the oldest (scrolled-away) requests.
        let dropped: Vec<Request> = if s.len() > 512 { s.drain(0..256).collect() } else { Vec::new() };
        s.push(req);
        drop(s);
        // Tell the cache so those slots don't stay "pending" forever (they will be re-requested).
        for d in dropped {
            (self.on_done)(Response { key: d.key, image: None, dropped: true, waited: d.queued.elapsed(), took: std::time::Duration::ZERO, urgent: d.urgent });
        }
        let _ = self.wake.send(());
        if quick {
            let _ = self.wake_quick.send(());
        }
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
            (self.on_done)(Response { key: d.key, image: None, dropped: true, waited: d.queued.elapsed(), took: std::time::Duration::ZERO, urgent: true });
        }
        let _ = lane.wake.send(());
    }

    /// Drops queued work (e.g. on navigation).
    pub fn clear(&self) {
        self.stack.lock().clear();
        if let Some(l) = self.lane.get() {
            l.queue.lock().clear();
        }
    }
}

#[cfg(test)]
mod tests {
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
        for key in 100..110u64 {
            t.ask(key, true);
        }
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
}
