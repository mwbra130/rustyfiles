//! Selectable file-icon packs. The default (`Windows`) asks the shell as before; a freedesktop pack
//! installed in `icon-themes/` overrides generic icons by extension or [`Category`] before the shell request is made.

use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}, time::SystemTime};

use gpui::RenderImage;

use crate::icons::Category;
#[cfg(test)]
use crate::settings::IconThemePref;

/// Rasterize SVGs at the size the row asks for: fixed-size artwork differs from `scalable`.
fn raster_px(requested: u32) -> u32 {
    requested.max(16)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DirKind {
    Fixed,
    Scalable,
    Threshold,
}

#[derive(Clone, Debug)]
struct ThemeDir {
    rel: String,
    size: u32,
    scale: u32,
    min_size: u32,
    max_size: u32,
    threshold: u32,
    kind: DirKind,
}

#[derive(Clone)]
struct Theme {
    inherits: Vec<String>,
    dirs: Vec<ThemeDir>,
}

fn themes_dir() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("icon-themes"))
}

/// Parsed packs are few and small; keep them instead of re-reading `index.theme` for every row.
static THEME_CACHE: OnceLock<Mutex<HashMap<String, Option<(PathBuf, Theme)>>>> = OnceLock::new();
/// Light/dark variant chosen for each selected pack and app appearance.
static EFFECTIVE_CACHE: OnceLock<Mutex<HashMap<(String, bool), String>>> = OnceLock::new();
/// Resolved asset path per pack, icon names and size. Without this every visible row repeats
/// dozens of `is_file` calls over the pack's directories.
static RESOLVED_CACHE: OnceLock<Mutex<HashMap<(String, String, u32), Option<PathBuf>>>> = OnceLock::new();
/// Rasterized artwork. Cleared with the other caches when the pack or the OS appearance changes.
static DECODE_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();
/// How many resolved paths and decoded pictures are kept before a cache starts over, the same
/// cap the shared generic icons use: within one pack every distinct name and size otherwise
/// stayed for the whole session, decoded raster included.
const CACHE_LIMIT: usize = 4096;

/// Puts `value` in a cache, starting the cache over when it is full: what is drawn again is
/// resolved and decoded again, which is the cost the cache was saving, not a wrong picture.
fn insert_capped<K: std::hash::Hash + Eq, V>(cache: &Mutex<HashMap<K, V>>, key: K, value: V) {
    let mut cache = cache.lock().unwrap();
    if cache.len() >= CACHE_LIMIT && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(key, value);
}
/// The installed-pack list is read at most once per directory change, not on every Settings render.
static PACKS_CACHE: OnceLock<Mutex<Option<(Option<SystemTime>, Vec<String>)>>> = OnceLock::new();

/// Drop everything derived from installed packs and from the app appearance. A pack added while the app runs
/// then shows up at the next Settings render, and a light/dark switch resolves to a different variant.
pub fn clear_caches() {
    for clear in [
        || {
            if let Some(c) = THEME_CACHE.get() { c.lock().unwrap().clear(); }
        },
        || {
            if let Some(c) = EFFECTIVE_CACHE.get() { c.lock().unwrap().clear(); }
        },
        || {
            if let Some(c) = RESOLVED_CACHE.get() { c.lock().unwrap().clear(); }
        },
        || {
            if let Some(c) = DECODE_CACHE.get() { c.lock().unwrap().clear(); }
        },
    ] {
        clear();
    }
    if let Some(c) = PACKS_CACHE.get() {
        *c.lock().unwrap() = None;
    }
}

/// Rescan the pack folder. Called when the Settings dropdown opens: a pack installed while the app runs shows at once.
pub fn refresh_packs() {
    if let Some(c) = THEME_CACHE.get() { c.lock().unwrap().clear(); }
    if let Some(c) = EFFECTIVE_CACHE.get() { c.lock().unwrap().clear(); }
    if let Some(c) = RESOLVED_CACHE.get() { c.lock().unwrap().clear(); }
    if let Some(c) = PACKS_CACHE.get() { *c.lock().unwrap() = None; }
}

/// Folder names of installed freedesktop packs. A pack is a directory with an `index.theme`.
pub fn available_packs() -> Vec<String> {
    let cache = PACKS_CACHE.get_or_init(|| Mutex::new(None));
    let mut cache = cache.lock().unwrap();
    if let Some((_, packs)) = cache.as_ref() {
        return packs.clone();
    }
    let packs = available_packs_in(themes_dir());
    *cache = Some((None, packs.clone()));
    packs
}

fn available_packs_in(root: Option<PathBuf>) -> Vec<String> {
    let Some(root) = root else { return Vec::new() };
    let mut out: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().join("index.theme").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// Installed variants of a theme family. Papirus ships each colour as a sibling pack
/// (`Papirus`, `Papirus-Dark`): the base pack is the family, the suffix is the variant. Returns
/// `(label, pack)` pairs, base first. Families without a second installed pack return one item.
pub fn theme_variants(pack: &str) -> Vec<(String, String)> {
    // The raw selection is the label: resolving it through `effective_pack` would show `Dark` as selected
    // even when the user picked `Light`, and the explicit choice could not be kept.
    variants_from(pack, &available_packs())
}

fn variants_from(pack: &str, packs: &[String]) -> Vec<(String, String)> {
    let base = pack
        .rsplit_once('-')
        .filter(|(base, suffix)| !base.is_empty() && !suffix.is_empty() && packs.iter().any(|p| p == base))
        .map(|(base, _)| base)
        .unwrap_or(pack);
    let mut out: Vec<(String, String)> = packs
        .iter()
        .filter(|p| p.as_str() == base || p.strip_prefix(base).is_some_and(|s| s.starts_with('-')))
        .map(|p| {
            let label = match p.strip_prefix(base).and_then(|s| s.strip_prefix('-')) {
                None | Some("") => format!("{base} ({})", crate::t!("varsayılan")),
                Some(suffix) => {
                    let mut chars = suffix.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                        None => p.clone(),
                    }
                }
            };
            (label, p.clone())
        })
        .collect();
    out.sort_by(|a, b| (a.1 != base, &a.1).cmp(&(b.1 != base, &b.1)));
    if out.is_empty() {
        out.push((pack.to_string(), pack.to_string()));
    }
    out
}

/// Pick the family member that matches the app appearance. Only a base pack follows Settings → Appearance.
/// Any explicit suffix (`Papirus-Light`, `Papirus-Dark`, `Papirus-Blue`) is a deliberate choice and stays put.
fn appearance_pack(pack: &str, dark: bool, packs: &[String]) -> String {
    let variants = variants_from(pack, packs);
    if variants.len() < 2 {
        return pack.to_string();
    }
    let base = variants[0].1.clone();
    let suffix = |p: &str| p.strip_prefix(&base).and_then(|s| s.strip_prefix('-')).unwrap_or("").to_ascii_lowercase();
    if !suffix(pack).is_empty() {
        return pack.to_string();
    }
    let members = if dark {
        variants.iter().find(|(_, p)| matches!(suffix(p).as_str(), "dark" | "black"))
    } else {
        variants.iter().find(|(_, p)| suffix(p) == "light")
    };
    members
        .or_else(|| variants.iter().find(|(_, p)| p == &base))
        .map(|(_, p)| p.clone())
        .unwrap_or_else(|| pack.to_string())
}

/// The installed pack `pack` is a variant of: `Papirus` for `Papirus-Dark`.
fn base_pack(pack: &str, packs: &[String]) -> Option<String> {
    let (base, suffix) = pack.rsplit_once('-')?;
    (!suffix.is_empty() && packs.iter().any(|p| p == base)).then(|| base.to_string())
}

/// Resolve the selected pack through `appearance_pack` once per pack and appearance.
fn effective_pack(pack: &str, dark: bool) -> String {
    if pack.is_empty() {
        return String::new();
    }
    let cache = EFFECTIVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (pack.to_owned(), dark);
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let resolved = appearance_pack(pack, key.1, &available_packs());
    cache.lock().unwrap().insert(key, resolved.clone());
    resolved
}

/// A pack name is a single folder name, never a path: a setting from an old config cannot escape `icon-themes`.
fn pack_root(name: &str) -> Option<PathBuf> {
    pack_root_in(themes_dir(), name)
}

fn pack_root_in(root: Option<PathBuf>, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return None;
    }
    root.map(|d| d.join(name)).filter(|p| p.join("index.theme").is_file())
}

#[derive(Default)]
struct RawDirSection {
    size: Option<u32>,
    scale: Option<u32>,
    min_size: Option<u32>,
    max_size: Option<u32>,
    threshold: Option<u32>,
    kind: Option<DirKind>,
    context: String,
}

/// Symbolic subtrees and UI-chrome contexts (`actions`, `status`, `panel`, ...) hold monochrome toolbar
/// glyphs (`actions/16/directory.svg`, `places/symbolic/folder.svg`), not file-manager item icons.
fn is_item_icon_dir(rel: &str, context: &str) -> bool {
    if matches!(context, "actions" | "animations" | "status" | "emblems" | "emotes" | "panel" | "stock" | "intl") {
        return false;
    }
    for seg in rel.split(['/', '\\']) {
        let s = seg.to_ascii_lowercase();
        if s == "symbolic" || s.starts_with("symbolic-") || s.ends_with("-symbolic") {
            return false;
        }
        if matches!(s.as_str(), "actions" | "animations" | "status" | "emblems" | "emotes" | "panel") {
            return false;
        }
    }
    true
}

fn parse_index(root: &Path) -> Option<Theme> {
    let bytes = read_asset(&root.join("index.theme"))?;
    let text = String::from_utf8(bytes).ok()?;
    let mut section = String::new();
    let mut directories = Vec::new();
    let mut scaled_directories = Vec::new();
    let mut inherits = Vec::new();
    let mut sections: HashMap<String, RawDirSection> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        if section == "icon theme" {
            match key.as_str() {
                "directories" => directories.extend(split_names(value)),
                "scaleddirectories" => scaled_directories.extend(split_names(value)),
                "inherits" => inherits = split_names(value),
                _ => {}
            }
        } else if !section.is_empty() {
            let entry = sections.entry(section.clone()).or_default();
            match key.as_str() {
                "size" => entry.size = value.parse().ok(),
                "scale" => entry.scale = value.parse().ok(),
                "minsize" => entry.min_size = value.parse().ok(),
                "maxsize" => entry.max_size = value.parse().ok(),
                "threshold" => entry.threshold = value.parse().ok(),
                "context" => entry.context = value.to_ascii_lowercase(),
                "type" => {
                    entry.kind = match value.to_ascii_lowercase().as_str() {
                        "fixed" => Some(DirKind::Fixed),
                        "scalable" => Some(DirKind::Scalable),
                        "threshold" => Some(DirKind::Threshold),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
    }
    let mut seen = Vec::new();
    let dirs = directories
        .into_iter()
        .chain(scaled_directories)
        // `Directories` comes from a third-party pack: never let it point outside the pack folder.
        .filter(|rel| Path::new(rel).components().all(|c| matches!(c, std::path::Component::Normal(_))))
        .filter(|rel| {
            let low = rel.to_ascii_lowercase();
            if seen.contains(&low) {
                false
            } else {
                seen.push(low);
                true
            }
        })
        .filter_map(|rel| {
            let low = rel.to_ascii_lowercase();
            let raw = sections.get(&low);
            let context = raw.map_or("", |r| r.context.as_str());
            if !is_item_icon_dir(&rel, context) {
                return None;
            }
            let size = raw.and_then(|r| r.size).unwrap_or(0);
            let looks_scalable = rel.split(['/', '\\']).any(|s| s.to_ascii_lowercase().starts_with("scalable"));
            let kind = raw
                .and_then(|r| r.kind)
                .unwrap_or(if looks_scalable || size == 0 { DirKind::Scalable } else { DirKind::Threshold });
            let scale = raw.and_then(|r| r.scale).unwrap_or(1).max(1);
            let threshold = raw.and_then(|r| r.threshold).unwrap_or(2);
            let min_size = raw.and_then(|r| r.min_size).unwrap_or(if kind == DirKind::Scalable { 1 } else { size });
            let max_size = raw.and_then(|r| r.max_size).unwrap_or(if kind == DirKind::Scalable { u32::MAX } else { size });
            Some(ThemeDir { rel, size, scale, min_size, max_size, threshold, kind })
        })
        .collect();
    Some(Theme { inherits, dirs })
}

fn split_names(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

fn theme(pack: &str) -> Option<(PathBuf, Theme)> {
    let cache = THEME_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(pack) {
        return hit.clone();
    }
    let found = pack_root(pack).and_then(|root| parse_index(&root).map(|t| (root, t)));
    cache.lock().unwrap().insert(pack.to_owned(), found.clone());
    found
}

fn dir_rank(d: &ThemeDir, px: u32) -> (u8, u32, u32) {
    let scale_tie = u32::from(d.scale != 1);
    // In Breeze/Papirus/KDE packs, fixed sub-24pt `places` (`16`, `16@2x`, `22`) hold monochrome panel glyphs;
    // when rendering >= 24px, prefer full-color fixed or scalable directories and keep < 24pt only as a last resort.
    if px >= 24 && d.kind != DirKind::Scalable && d.size > 0 && d.size < 24 {
        return (4, d.size.abs_diff(px), scale_tie);
    }
    match d.kind {
        DirKind::Fixed if d.size == px => (0, 0, scale_tie),
        DirKind::Threshold if d.size == px => (0, 0, scale_tie),
        DirKind::Threshold if px >= d.size.saturating_sub(d.threshold) && px <= d.size.saturating_add(d.threshold) => {
            (1, d.size.abs_diff(px), scale_tie)
        }
        DirKind::Scalable if px >= d.min_size && px <= d.max_size => {
            let nominal = if d.size == 0 { px } else { d.size };
            (2, nominal.abs_diff(px), scale_tie)
        }
        DirKind::Fixed | DirKind::Threshold => (3, d.size.abs_diff(px), scale_tie),
        DirKind::Scalable => {
            let dist = if px < d.min_size { d.min_size - px } else { px - d.max_size };
            (3, dist, scale_tie)
        }
    }
}

/// Freedesktop `FindBestIcon`: each candidate name is searched across ranked directories before falling back
/// to the next name, then across inherited themes.
fn find_icon(root: &Path, t: &Theme, names: &[&str], px: u32, visited: &mut Vec<String>) -> Option<PathBuf> {
    let mut dirs: Vec<&ThemeDir> = t.dirs.iter().collect();
    dirs.sort_by_key(|d| dir_rank(d, px));
    for name in names {
        for d in &dirs {
            for ext in ["svg", "png"] {
                let path = root.join(&d.rel).join(format!("{name}.{ext}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    for parent in &t.inherits {
        if visited.iter().any(|v| v.eq_ignore_ascii_case(parent)) {
            continue;
        }
        visited.push(parent.clone());
        if let Some((next_root, next)) = theme(parent) {
            if let Some(path) = find_icon(&next_root, &next, names, px, visited) {
                return Some(path);
            }
        }
    }
    None
}

/// GPUI's image cache stores bytes as BGRA (see `gpui-pre/src/assets.rs` and `platform.rs`).
pub(crate) fn to_bgra(buf: &mut [u8]) {
    for pixel in buf.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

/// A pack is third-party content: refuse artwork large enough to stall a worker or exhaust memory.
const MAX_ICON_BYTES: u64 = 4 * 1024 * 1024;

fn read_asset(path: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > MAX_ICON_BYTES {
        log::warn!("icon pack asset too large: {}", path.display());
        return None;
    }
    std::fs::read(path).ok()
}

/// How a drawing that comes from anywhere is read (`rf_win::look::decode::svg_resolvers`: no local files, one list of fonts).
#[cfg(windows)]
pub(crate) use rf_win::look::decode::svg_resolvers;

#[cfg(not(windows))]
pub(crate) fn svg_resolvers() -> resvg::usvg::Resolvers<'static> {
    use resvg::usvg;
    static FONTS: std::sync::LazyLock<usvg::FontdbResolver> = std::sync::LazyLock::new(usvg::FontdbResolver::system);
    usvg::Resolvers {
        image_href: usvg::ImageHrefResolver { resolve_data: usvg::ImageHrefResolver::default_data_resolver(), resolve_string: Box::new(|_, _, _| None) },
        font: &*FONTS,
    }
}

pub(crate) fn raster_svg_bytes(svg: &[u8], px: u32) -> Option<Arc<RenderImage>> {
    use resvg::{tiny_skia, usvg};
    // A pack is user-installed third-party content: `<image href>` must not open local files.
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &svg_resolvers()).ok()?;
    let px = raster_px(px);
    let scale = px as f32 / tree.size().width().max(tree.size().height()).max(1.);
    let mut pix = tiny_skia::Pixmap::new(px, px)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pix.as_mut());
    // `Pixmap` stores premultiplied RGBA. GPUI expects straight alpha; passing premultiplied bytes darkens the icon edges.
    let mut bytes = pix.take();
    for pixel in bytes.chunks_exact_mut(4) {
        let a = pixel[3] as u16;
        if a == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        } else {
            for c in &mut pixel[..3] {
                *c = ((*c as u16 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let mut buf = image::RgbaImage::from_raw(px, px, bytes)?;
    to_bgra(buf.as_mut());
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn decode(path: &Path, px: u32) -> Option<Arc<RenderImage>> {
    let cache = DECODE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = format!("{}:{px}", path.to_string_lossy());
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let bytes = read_asset(path)?;
    let img = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        raster_svg_bytes(&bytes, px)
    } else {
        decode_apng(&bytes).or_else(|| {
            image::load_from_memory(&bytes).ok().map(|i| {
                let mut buf = i.to_rgba8();
                to_bgra(buf.as_mut());
                Arc::new(RenderImage::new(vec![image::Frame::new(buf)]))
            })
        })
    };
    insert_capped(cache, key, img.clone());
    img
}

/// An animated PNG keeps every frame and its delay, so GPUI's `img` plays it where the element has an id.
/// A pack is third-party content: frames and canvas are capped, since 4 MB of APNG can inflate to far more.
const MAX_APNG_FRAMES: usize = 120;
const MAX_APNG_SIDE: u32 = 512;

fn decode_apng(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    use image::{AnimationDecoder, ImageDecoder};
    let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    if !decoder.is_apng().ok()? || w > MAX_APNG_SIDE || h > MAX_APNG_SIDE {
        return None;
    }
    let mut frames = Vec::new();
    for frame in decoder.apng().ok()?.into_frames().take(MAX_APNG_FRAMES) {
        let frame = frame.ok()?;
        let delay = frame.delay();
        let mut buf = frame.into_buffer();
        to_bgra(buf.as_mut());
        frames.push(image::Frame::from_parts(buf, 0, 0, delay));
    }
    (frames.len() > 1).then(|| Arc::new(RenderImage::new(frames)))
}

/// Freedesktop icon name for a file kind. Extensions with a well-known name win; the category is the fallback.
fn freedesktop_name(cat: Category, ext: &str) -> &'static str {
    match ext {
        "pdf" => "application-pdf",
        "zip" => "application-zip",
        "rar" => "application-x-rar",
        "7z" => "application-x-7z-compressed",
        "tar" => "application-x-tar",
        "gz" | "tgz" => "application-x-compressed-tar",
        "xz" => "application-x-xz-compressed-tar",
        "bz2" => "application-x-bzip-compressed-tar",
        "zst" => "application-zstd",
        "iso" => "application-x-iso",
        "exe" | "msi" | "appx" | "msix" => "application-x-executable",
        "doc" | "docx" | "odt" | "rtf" => "x-office-document",
        "xls" | "xlsx" | "csv" | "ods" => "x-office-spreadsheet",
        "ppt" | "pptx" | "odp" => "x-office-presentation",
        "py" => "text-x-python",
        "rs" => "text-x-rust",
        "js" | "mjs" | "cjs" => "text-x-javascript",
        "html" | "htm" => "text-html",
        "css" => "text-css",
        "xml" => "text-xml",
        "json" => "application-json",
        "sh" | "bash" | "zsh" => "application-x-shellscript",
        "txt" | "md" | "log" | "nfo" => "text-x-generic",
        _ => match cat {
            Category::Folder => "folder",
            Category::Image => "image-x-generic",
            Category::Video => "video-x-generic",
            Category::Audio => "audio-x-generic",
            Category::Archive => "package-x-generic",
            Category::Executable => "application-x-executable",
            _ => "text-x-generic",
        },
    }
}

/// Freedesktop folder icon names, standard `folder` first, then MIME and legacy fallbacks.
pub const FOLDER_NAMES: &[&str] = &["folder", "inode-directory", "directory"];

/// Icon names to try for a file kind. Exposed so the cache can queue one background lookup per entry.
pub fn image_names(cat: Category, ext: &str) -> Vec<&'static str> {
    if cat == Category::Folder && ext.is_empty() {
        FOLDER_NAMES.to_vec()
    } else {
        // Packs differ in the names they ship. Prefer a specific match, then the category's icon.
        match ext {
            "rar" => vec!["application-x-rar", "application-vnd.rar", "package-x-generic"],
            "flac" => vec!["audio-flac", "audio-x-flac", "audio-x-generic"],
            "mp3" => vec!["audio-mpeg", "audio-x-generic"],
            "mp4" => vec!["video-mp4", "video-x-generic"],
            _ => {
                let name = freedesktop_name(cat, ext);
                if cat == Category::Archive && name != "package-x-generic" {
                    vec![name, "package-x-generic"]
                } else {
                    vec![name]
                }
            }
        }
    }
}

/// Keep the resolved path once per pack, icon-name list and size: the file walk is the expensive part.
fn cached_path(key: (String, String, u32), lookup: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    let cache = RESOLVED_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let found = lookup();
    insert_capped(cache, key, found.clone());
    found
}

/// Icons used on the first paint of a folder, Home and the sidebar. Rasterizing them on a worker
/// before the first list render keeps the SVG parse and tiny-skia work off the UI thread.
const PREWARM_NAMES: &[&str] = &[
    "folder", "inode-directory", "directory", "user-desktop", "folder-desktop", "folder-downloads", "folder-download",
    "user-downloads", "folder-documents", "user-documents", "folder-pictures", "folder-picture",
    "user-pictures", "folder-music", "user-music", "folder-video", "folder-videos", "user-videos",
    "user-home", "folder-home", "drive-harddisk", "drive-harddisk-system", "drive-removable-media",
    "drive-harddisk-usb", "drive-optical", "drive-cdrom", "network-server", "network-workgroup",
    "folder-network", "folder-remote", "folder-cloud", "utilities-terminal", "terminal", "user-trash",
    "text-x-generic", "image-x-generic", "video-x-generic", "audio-x-generic", "package-x-generic",
    "application-x-executable", "application-pdf", "application-zip", "application-x-rar",
    "application-x-7z-compressed", "application-x-tar", "application-x-compressed-tar",
    "application-x-xz-compressed-tar", "application-x-bzip-compressed-tar", "application-zstd",
    "application-x-iso", "x-office-document", "x-office-spreadsheet", "x-office-presentation",
    "text-x-python", "text-x-rust", "text-x-javascript", "text-html", "text-css", "text-xml",
    "application-json", "application-x-shellscript",
];

/// Resolve and rasterize the common icons. Called on a background executor; the decode cache is
/// shared with the render path, so a hit there needs no SVG work on the UI thread.
pub fn prewarm(pack: &str) {
    if pack.is_empty() {
        return;
    }
    let dark = crate::settings::effective_dark();
    for name in PREWARM_NAMES {
        for px in [crate::image_cache::ICON_PX, 64] {
            let _ = image_for_names(pack, dark, &[name], px);
        }
    }
}

/// Look up explicit freedesktop icon names, first match wins. Used for locations (drives, WSL,
/// Downloads) where a file kind is too generic. `dark` comes from the asker: read here, on a worker, it could already be the one
/// after a switch, and the picture would be kept as the other appearance's.
pub fn image_for_names(pack: &str, dark: bool, names: &[&str], px: u32) -> Option<Arc<RenderImage>> {
    let pack = effective_pack(pack, dark);
    let key = (pack.clone(), names.join("\0"), px);
    let path = cached_path(key, || {
        let (root, t) = theme(&pack)?;
        let mut visited = vec![pack.clone()];
        find_icon(&root, &t, names, px, &mut visited).or_else(|| {
            // (Papirus-Light and Papirus-Dark hold little more than links into Papirus, and unpacking without administrator rights
            // leaves the links out: the pack they belong to still has the icon)
            let base = base_pack(&pack, &available_packs())?;
            let (root, t) = theme(&base)?;
            find_icon(&root, &t, names, px, &mut vec![pack.clone(), base])
        })
    })?;
    decode(&path, px)
}

fn norm_path_key(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// True when `parent` is a user profile root (`C:\Users\alice`) or a OneDrive root (`H:\OneDrive`,
/// `C:\Users\alice\OneDrive - Org`). Leaf-name fallbacks only apply directly under these roots so
/// ordinary project subfolders (`repo\docs`, `Downloads\Pictures`) stay plain folders.
fn is_special_parent_root(parent: &Path, roots: &[String]) -> bool {
    let key = norm_path_key(parent);
    if roots.iter().any(|r| r == &key) {
        return true;
    }
    // `<drive>:\users\<name>` or `<drive>:\users\<name>\onedrive...`
    let b = key.as_bytes();
    if b.len() > 9 && b[1] == b':' && b[2] == b'\\' {
        if let Some(rest) = key[3..].strip_prefix("users\\") {
            return match rest.split_once('\\') {
                None => !rest.is_empty(),
                Some((user, sub)) => !user.is_empty() && !sub.contains('\\') && sub.starts_with("onedrive"),
            };
        }
    }
    false
}

static KNOWN: OnceLock<(Vec<(String, &'static [&'static str], bool)>, Vec<String>)> = OnceLock::new();

/// Load the known-folder paths once, before any row asks for an icon. Called at startup and when a
/// pack is selected, so the COM lookups never happen on a rendered row's thread.
pub fn prewarm_known_folders() {
    let _ = known_paths();
}

fn known_paths() -> &'static (Vec<(String, &'static [&'static str], bool)>, Vec<String>) {
    KNOWN.get_or_init(|| {
        use rf_win::known::KnownFolder;
        let all = [
            KnownFolder::Desktop,
            KnownFolder::Downloads,
            KnownFolder::Documents,
            KnownFolder::Pictures,
            KnownFolder::Music,
            KnownFolder::Videos,
            KnownFolder::Profile,
        ];
        let known = all
            .iter()
            .filter_map(|k| k.path().map(|p| (norm_path_key(&p), known_folder_names(*k), !matches!(k, KnownFolder::Profile))))
            .collect();
        let mut roots = Vec::new();
        if let Some(p) = KnownFolder::Profile.path() {
            roots.push(norm_path_key(&p));
        }
        for var in ["USERPROFILE", "OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Ok(val) = std::env::var(var) {
                if !val.trim().is_empty() {
                    roots.push(norm_path_key(Path::new(val.trim())));
                }
            }
        }
        (known, roots)
    })
}

/// Theme icon names for Windows' known folders. Exact known-folder paths match first; localized
/// leaf names only match direct children of a profile or OneDrive root, never nested subfolders.
pub fn special_folder_names(path: &Path) -> &'static [&'static str] {
    let (known, roots) = known_paths();
    let full = norm_path_key(path);
    if let Some((_, names, _)) = known.iter().find(|(p, _, _)| full == *p) {
        return names;
    }
    let Some(parent) = path.parent() else { return &[] };
    if !is_special_parent_root(parent, roots) {
        return &[];
    }
    // Direct child of a profile/OneDrive root: compare the leaf with the localized known-folder paths,
    // not with a hard-coded language list.
    let Some(leaf) = path.file_name().map(|n| norm_path_key(Path::new(n))) else { return &[] };
    known
        .iter()
        .find(|(p, _, can_match_leaf)| {
            *can_match_leaf
                && Path::new(p)
                    .file_name()
                    .is_some_and(|n| norm_path_key(Path::new(n)) == leaf)
        })
        .map(|(_, names, _)| *names)
        .unwrap_or(&[])
}

fn known_folder_names(kind: rf_win::known::KnownFolder) -> &'static [&'static str] {
    use rf_win::known::KnownFolder;
    match kind {
        KnownFolder::Desktop => &["user-desktop", "folder-desktop"],
        KnownFolder::Downloads => &["folder-downloads", "folder-download", "user-downloads"],
        KnownFolder::Documents => &["folder-documents", "user-documents"],
        KnownFolder::Pictures => &["folder-pictures", "folder-picture", "user-pictures"],
        KnownFolder::Music => &["folder-music", "user-music"],
        KnownFolder::Videos => &["folder-video", "folder-videos", "user-videos"],
        KnownFolder::Profile => &["user-home", "folder-home"],
    }
}

/// Only the cache's tests need a sync entry point now: every UI surface queues pack work instead.
#[cfg(test)]
pub fn image(theme: IconThemePref, pack: &str, cat: Category, ext: &str, px: u32) -> Option<Arc<RenderImage>> {
    match theme {
        IconThemePref::Windows | IconThemePref::Legacy => None,
        IconThemePref::Freedesktop => {
            let names = image_names(cat, ext);
            image_for_names(pack, crate::settings::effective_dark(), &names, px)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static SEQ: AtomicU32 = AtomicU32::new(0);

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// 4x4, two frames: red for 100 ms, then blue for 250 ms.
    const APNG_HEX: &str = "89504e470d0a1a0a0000000d4948445200000004000000040806000000a9f19e7e000000086163544c0000000200000000f38d93700000001a6663544c0000000000000004000000040000000000000000006403e80000be7350fc0000001249444154789c63f8cfc0f01f1933902e00003c401fe1e08177b40000001a6663544c000000010000000400000004000000000000000000fa03e800004b362359000000156664415400000002789c636060f8ff1f15932c00001c601fe15b4a7d490000000049454e44ae426082";

    #[test]
    fn a_full_icon_cache_starts_over_instead_of_growing() {
        let cache = Mutex::new(HashMap::new());
        for i in 0..CACHE_LIMIT {
            insert_capped(&cache, i, i);
        }
        assert_eq!(cache.lock().unwrap().len(), CACHE_LIMIT);
        insert_capped(&cache, 0, 99);
        assert_eq!(cache.lock().unwrap().len(), CACHE_LIMIT);
        insert_capped(&cache, CACHE_LIMIT, CACHE_LIMIT);
        let cache = cache.lock().unwrap();
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(&CACHE_LIMIT), Some(&CACHE_LIMIT));
    }

    #[test]
    fn an_animated_png_keeps_its_frames_and_delays() {
        let im = decode_apng(&unhex(APNG_HEX)).expect("an APNG decodes to frames");
        assert_eq!(im.frame_count(), 2);
        assert_eq!(im.frame_duration(0), std::time::Duration::from_millis(100));
        assert_eq!(im.frame_duration(1), std::time::Duration::from_millis(250));
        // BGRA: red is [0, 0, 255, 255], blue is [255, 0, 0, 255]
        assert_eq!(&im.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        assert_eq!(&im.as_bytes(1).unwrap()[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn a_still_png_is_left_to_the_plain_decoder() {
        // the APNG's IHDR and its first IDAT alone make an ordinary one-frame PNG
        let bytes = unhex(APNG_HEX);
        let mut still = bytes[..33].to_vec();
        let idat = bytes.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
        let len = u32::from_be_bytes(bytes[idat..idat + 4].try_into().unwrap()) as usize;
        still.extend_from_slice(&bytes[idat..idat + 12 + len]);
        still.extend_from_slice(&bytes[bytes.len() - 12..]);
        assert!(decode_apng(&still).is_none());
        assert!(image::load_from_memory(&still).is_ok());
    }

    #[test]
    fn a_prewarmed_picture_can_cross_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Arc<gpui::RenderImage>>();
        assert_send_sync::<Mutex<HashMap<(String, String, u32), Option<PathBuf>>>>();
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rustyfiles-icon-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn default_keeps_shell_icons() {
        assert!(image(IconThemePref::Windows, "", Category::Folder, "", 16).is_none());
    }

    #[test]
    fn a_file_uses_its_specific_icon_before_the_pack_default() {
        assert_eq!(image_names(Category::Archive, "rar"), ["application-x-rar", "application-vnd.rar", "package-x-generic"]);
        assert_eq!(image_names(Category::Archive, "zip"), ["application-zip", "package-x-generic"]);
        assert_eq!(image_names(Category::Audio, "flac"), ["audio-flac", "audio-x-flac", "audio-x-generic"]);
        assert_eq!(image_names(Category::Audio, "mp3"), ["audio-mpeg", "audio-x-generic"]);
        assert_eq!(image_names(Category::Video, "mp4"), ["video-mp4", "video-x-generic"]);
        assert_eq!(image_names(Category::Audio, "wav"), ["audio-x-generic"]);
        assert_eq!(image_names(Category::Folder, ""), FOLDER_NAMES);
    }

    #[test]
    fn freedesktop_names_cover_plain_kinds() {
        assert_eq!(freedesktop_name(Category::Folder, ""), "folder");
        assert_eq!(freedesktop_name(Category::Image, "jpg"), "image-x-generic");
        assert_eq!(freedesktop_name(Category::Other, "pdf"), "application-pdf");
        assert_eq!(freedesktop_name(Category::Code, "py"), "text-x-python");
    }

    #[test]
    fn index_theme_reads_directories_and_inheritance() {
        let root = temp_root("index");
        std::fs::write(root.join("index.theme"), "[Icon Theme]\nName=Test\nInherits=hicolor\nDirectories=16x16/mimetypes,scalable/mimetypes\n\n[16x16/mimetypes]\nSize=16\nContext=mimetypes\n\n[scalable/mimetypes]\nContext=mimetypes\n").unwrap();
        let t = parse_index(&root).unwrap();
        assert_eq!(t.inherits, ["hicolor"]);
        assert_eq!(t.dirs.len(), 2);
        assert_eq!(t.dirs[0].size, 16);
        assert_eq!(t.dirs[1].size, 0);
        assert_eq!(t.dirs[1].rel, "scalable/mimetypes");
        std::fs::remove_dir_all(root).ok();
    }

    fn fixed_dir(rel: &str, size: u32) -> ThemeDir {
        ThemeDir { rel: rel.into(), size, scale: 1, min_size: size, max_size: size, threshold: 2, kind: DirKind::Fixed }
    }

    fn scalable_dir(rel: &str, size: u32) -> ThemeDir {
        ThemeDir { rel: rel.into(), size, scale: 1, min_size: 1, max_size: u32::MAX, threshold: 2, kind: DirKind::Scalable }
    }

    #[test]
    fn exact_size_wins_at_its_size_and_scalable_wins_at_large_sizes() {
        let root = temp_root("lookup");
        let small = root.join("16x16/mimetypes");
        let big = root.join("scalable/mimetypes");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::create_dir_all(&big).unwrap();
        std::fs::write(small.join("text-x-generic.png"), b"png").unwrap();
        std::fs::write(big.join("text-x-generic.svg"), b"<svg/>").unwrap();
        let t = Theme { inherits: Vec::new(), dirs: vec![fixed_dir("16x16/mimetypes", 16), scalable_dir("scalable/mimetypes", 0)] };
        let names = vec!["text-x-generic"];
        let found = find_icon(&root, &t, &names, 16, &mut Vec::new()).unwrap();
        assert_eq!(found, small.join("text-x-generic.png"));
        let found = find_icon(&root, &t, &names, 64, &mut Vec::new()).unwrap();
        assert_eq!(found, big.join("text-x-generic.svg"), "scalable artwork beats a 16px panel icon at 64px");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn scalable_used_when_no_fixed_size_has_the_icon() {
        let root = temp_root("lookup-scalable");
        let small = root.join("16x16/mimetypes");
        let big = root.join("scalable/mimetypes");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::create_dir_all(&big).unwrap();
        std::fs::write(big.join("text-x-generic.svg"), b"<svg/>").unwrap();
        let t = Theme { inherits: Vec::new(), dirs: vec![fixed_dir("16x16/mimetypes", 16), scalable_dir("scalable/mimetypes", 0)] };
        let names = vec!["text-x-generic"];
        let found = find_icon(&root, &t, &names, 16, &mut Vec::new()).unwrap();
        assert_eq!(found, big.join("text-x-generic.svg"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn svg_packs_rasterize_to_a_square_picture() {
        let root = temp_root("svg");
        let path = root.join("folder.svg");
        std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg' width='24' height='24'><rect width='24' height='24' fill='red'/></svg>").unwrap();
        let img = decode(&path, 16).unwrap();
        assert_eq!(img.as_bytes(0).unwrap().len(), (raster_px(16) * raster_px(16) * 4) as usize);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn svg_raster_keeps_straight_alpha() {
        let root = temp_root("svg-alpha");
        let path = root.join("half.svg");
        std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg' width='24' height='24'><rect width='24' height='24' fill='#ffffff' fill-opacity='0.5'/></svg>").unwrap();
        let img = decode(&path, 16).unwrap();
        let bytes = img.as_bytes(0).unwrap();
        let px = ((8 * raster_px(16) + 8) * 4) as usize;
        assert!(bytes[px] > 200, "white at 50% must stay white, got {}", bytes[px]);
        assert!((bytes[px + 3] as i32 - 128).abs() < 16, "alpha should stay ~128, got {}", bytes[px + 3]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn svg_raster_is_bgra_for_gpui() {
        let root = temp_root("svg-bgra");
        let path = root.join("blue.svg");
        std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16' fill='#3366cc'/></svg>").unwrap();
        let img = decode(&path, 16).unwrap();
        let bytes = img.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[0xcc, 0x66, 0x33, 0xff]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn old_xp_setting_keeps_shell_icons() {
        assert!(image(IconThemePref::Legacy, "", Category::Folder, "", 16).is_none());
    }

    #[test]
    fn a_resolved_icon_path_is_only_looked_up_once() {
        let key = (format!("lookup-cache-{}", SEQ.fetch_add(1, Ordering::Relaxed)), "folder\0directory".into(), 16);
        let path = PathBuf::from(r"C:\theme\folder.svg");
        let calls = Cell::new(0);
        let first = cached_path(key.clone(), || {
            calls.set(calls.get() + 1);
            Some(path.clone())
        });
        let second = cached_path(key, || {
            calls.set(calls.get() + 1);
            None
        });
        assert_eq!(first.as_deref(), Some(path.as_path()));
        assert_eq!(second, first);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn base_variant_follows_the_app_but_explicit_choices_stay() {
        let packs: Vec<String> = ["Papirus", "Papirus-Dark", "Papirus-Light", "Papirus-Blue", "KDE-Modern-Classic"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(appearance_pack("Papirus", true, &packs), "Papirus-Dark");
        assert_eq!(appearance_pack("Papirus", false, &packs), "Papirus-Light");
        assert_eq!(appearance_pack("Papirus-Dark", false, &packs), "Papirus-Dark");
        assert_eq!(appearance_pack("Papirus-Light", true, &packs), "Papirus-Light");
        assert_eq!(appearance_pack("Papirus-Blue", true, &packs), "Papirus-Blue");
        assert_eq!(appearance_pack("KDE-Modern-Classic", true, &packs), "KDE-Modern-Classic");
    }

    #[test]
    fn variants_group_sibling_packs() {
        let packs: Vec<String> = ["Papirus", "Papirus-Dark", "Papirus-Light", "KDE-Modern-Classic"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let variants = variants_from("Papirus-Dark", &packs);
        let names: Vec<&str> = variants.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(names, ["Papirus", "Papirus-Dark", "Papirus-Light"]);
        // without the base pack a suffix is just part of the name, not a variant
        let single = variants_from("KDE-Modern-Classic", &packs);
        assert_eq!(single.len(), 1);
    }

    #[test]
    fn special_folders_get_their_own_icon_names_without_leaking_to_subfolders() {
        use rf_win::known::KnownFolder;
        for (kind, parent, expected) in [
            (KnownFolder::Downloads, r"C:\Users\x", "folder-downloads"),
            (KnownFolder::Documents, r"C:\Users\x", "folder-documents"),
            (KnownFolder::Pictures, r"C:\Users\x\OneDrive", "folder-pictures"),
        ] {
            // The name the folder has on this PC, which need not be the English one (issue 5506): OneDrive can name it in another
            // language ("Documentos"), and a moved folder has any name, or none when it is a whole drive.
            let path = kind.path();
            let Some(name) = path.as_deref().and_then(Path::file_name) else { continue };
            assert_eq!(special_folder_names(&Path::new(parent).join(name)).first(), Some(&expected), "{kind:?} is {name:?} here");
            assert!(special_folder_names(&Path::new(r"C:\Users\x\Downloads").join(name)).is_empty(), "a nested {name:?} inside Downloads stays a plain folder");
            assert!(special_folder_names(&Path::new(r"H:\Workspace\repo").join(name)).is_empty(), "project folders named {name:?} stay plain folders");
        }
        assert!(special_folder_names(Path::new(r"C:\Users\x\Downloads\Subfolder")).is_empty(), "subfolders inside Downloads stay plain folders");
        assert!(special_folder_names(Path::new(r"C:\Users\x\Random")).is_empty());
    }

    #[test]
    fn localized_known_folders_get_their_own_icon_names_without_leaking_to_subfolders() {
        use rf_win::known::KnownFolder;
        for (kind, expected) in [
            (KnownFolder::Pictures, "folder-pictures"),
            (KnownFolder::Music, "folder-music"),
            (KnownFolder::Videos, "folder-video"),
        ] {
            let Some(path) = kind.path() else { continue };
            assert_eq!(special_folder_names(&path)[0], expected, "{kind:?}");
            let nested = path.join("Subfolder");
            assert!(special_folder_names(&nested).is_empty(), "a folder inside {kind:?} stays plain");
        }
    }

    #[test]
    fn oversized_pack_artwork_is_refused() {
        let root = temp_root("oversized-icon");
        let path = root.join("huge.svg");
        std::fs::write(&path, vec![b'x'; (MAX_ICON_BYTES + 1) as usize]).unwrap();
        assert!(read_asset(&path).is_none());
        assert!(decode(&path, 32).is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn pack_names_are_single_folder_names() {
        let root = temp_root("pack-name");
        std::fs::create_dir_all(root.join("Valid")).unwrap();
        std::fs::write(root.join("Valid/index.theme"), "[Icon Theme]\nName=Valid\n").unwrap();
        assert_eq!(pack_root_in(Some(root.clone()), "Valid"), Some(root.join("Valid")));
        for bad in ["", ".", "..", "Valid/Sub", r"Valid\Sub", "/abs", r"C:\abs", "Missing"] {
            assert_eq!(pack_root_in(Some(root.clone()), bad), None, "{bad} must not be a pack");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn only_folders_with_an_index_theme_are_packs() {
        let root = temp_root("packs");
        for name in ["A", "B", "C"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        std::fs::write(root.join("A/index.theme"), "[Icon Theme]\nName=A\n").unwrap();
        std::fs::write(root.join("C/index.theme"), "[Icon Theme]\nName=C\n").unwrap();
        std::fs::write(root.join("loose.txt"), b"x").unwrap();
        assert_eq!(available_packs_in(Some(root.clone())), ["A", "C"]);
        assert!(available_packs_in(None).is_empty());
        assert!(available_packs_in(Some(root.join("Missing"))).is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn index_theme_ignores_comments_and_case_but_skips_escaping_directories() {
        let root = temp_root("index-guard");
        std::fs::write(root.join("index.theme"), "; comment\n[ICON THEME]\n# another\nNAME=Bad\nINHERITS=hicolor\nDIRECTORIES=good,../escape,/abs,C:\\outside\n\n[GOOD]\nSIZE=24\n").unwrap();
        let t = parse_index(&root).unwrap();
        assert_eq!(t.inherits, ["hicolor"]);
        assert_eq!(t.dirs.len(), 1, "only the in-pack directory survives");
        assert_eq!(t.dirs[0].rel, "good");
        assert_eq!(t.dirs[0].size, 24);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn missing_index_theme_is_not_a_pack() {
        let root = temp_root("index-missing");
        assert!(parse_index(&root).is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn icon_names_are_tried_in_order_and_svg_beats_png() {
        let root = temp_root("name-order");
        let dir = root.join("32x32/places");
        let fallback_dir = root.join("32x32/mimetypes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&fallback_dir).unwrap();
        std::fs::write(dir.join("folder.svg"), b"<svg/>").unwrap();
        std::fs::write(dir.join("folder.png"), b"png").unwrap();
        std::fs::write(fallback_dir.join("inode-directory.svg"), b"<svg/>").unwrap();
        let t = Theme { inherits: Vec::new(), dirs: vec![fixed_dir("32x32/mimetypes", 32), fixed_dir("32x32/places", 32)] };
        let found = find_icon(&root, &t, FOLDER_NAMES, 32, &mut Vec::new()).unwrap();
        assert_eq!(found, dir.join("folder.svg"), "`folder` in places beats `inode-directory` in an earlier mimetypes dir, and svg beats png");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn actions_symbolic_and_panel_dirs_never_hijack_folder_icons() {
        let root = temp_root("kora-papirus");
        for rel in ["16x16/actions", "16x16/places", "places/symbolic", "places/scalable"] {
            std::fs::create_dir_all(root.join(rel)).unwrap();
        }
        std::fs::write(root.join("16x16/actions/directory.svg"), b"<svg/>").unwrap();
        std::fs::write(root.join("16x16/places/folder.svg"), b"<svg/>").unwrap();
        std::fs::write(root.join("places/symbolic/folder.svg"), b"<svg/>").unwrap();
        std::fs::write(root.join("places/scalable/folder.svg"), b"<svg/>").unwrap();
        std::fs::write(
            root.join("index.theme"),
            "[Icon Theme]\nName=Test\nDirectories=16x16/actions,16x16/places,places/symbolic,places/scalable\n\n\
             [16x16/actions]\nSize=16\nContext=Actions\nType=Fixed\n\n\
             [16x16/places]\nSize=16\nContext=Places\nType=Fixed\n\n\
             [places/symbolic]\nSize=16\nContext=Places\nType=Scalable\nMinSize=8\nMaxSize=512\n\n\
             [places/scalable]\nSize=64\nContext=Places\nType=Scalable\nMinSize=8\nMaxSize=512\n",
        )
        .unwrap();
        let t = parse_index(&root).unwrap();
        let found = find_icon(&root, &t, FOLDER_NAMES, 32, &mut Vec::new()).unwrap();
        assert_eq!(found, root.join("places/scalable/folder.svg"), "32px folder lookup skips actions, symbolic and 16pt panel glyphs");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_variant_falls_back_to_the_pack_it_belongs_to() {
        let packs = ["Papirus", "Papirus-Dark", "Tela-circle"].map(String::from);
        assert_eq!(base_pack("Papirus-Dark", &packs).as_deref(), Some("Papirus"));
        for alone in ["Papirus", "Tela-circle", "Papirus-", "-Dark", ""] {
            assert_eq!(base_pack(alone, &packs), None, "{alone}");
        }
    }

    #[test]
    fn inheritance_cycles_do_not_hang_the_lookup() {
        let root = temp_root("cycle");
        let t = Theme { inherits: vec!["self".into()], dirs: Vec::new() };
        let found = find_icon(&root, &t, &["folder"], 16, &mut vec!["self".into()]);
        assert_eq!(found, None, "the visited pack is not opened again");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn svg_external_images_are_not_loaded() {
        let root = temp_root("svg-href");
        let mut red = image::RgbaImage::new(4, 4);
        for p in red.pixels_mut() {
            *p = image::Rgba([255, 0, 0, 255]);
        }
        let png = root.join("red.png");
        red.save(&png).unwrap();
        let href = format!("file:///{}", png.to_string_lossy().replace('\\', "/"));
        let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' width='16' height='16'><image xlink:href='{href}' width='16' height='16'/></svg>");
        let path = root.join("external.svg");
        std::fs::write(&path, svg).unwrap();
        let bytes = decode(&path, 16).unwrap().as_bytes(0).unwrap().to_vec();
        // decode swaps to BGRA, so a loaded red pixel would be [0, 0, 255, 255].
        assert_ne!(&bytes[..4], &[0, 0, 255, 255], "SVG must not read files from the pack's host");
        assert_eq!(bytes[3], 0, "the unresolved image draws nothing");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn decode_caches_missing_files() {
        let key = (format!("decode-miss-{}", SEQ.fetch_add(1, Ordering::Relaxed)), "missing".into(), 16);
        let path = PathBuf::from(format!(r"C:\rustyfiles-no-such-icon-{}.png", key.0));
        let calls = Cell::new(0);
        let lookup = || {
            calls.set(calls.get() + 1);
            path.exists().then_some(path.clone())
        };
        let first = cached_path(key.clone(), lookup);
        let second = cached_path(key, lookup);
        assert_eq!(first, None);
        assert_eq!(second, first);
        assert_eq!(calls.get(), 1, "a miss must be cached too");
    }

    #[test]
    fn raster_size_is_clamped() {
        assert_eq!(raster_px(8), 16);
        assert_eq!(raster_px(24), 24);
        assert_eq!(raster_px(512), 512, "large requests keep their size");
    }

    #[test]
    fn extension_aliases_share_their_icon_names() {
        for ext in ["tgz", "gz"] {
            assert_eq!(freedesktop_name(Category::Archive, ext), "application-x-compressed-tar");
        }
        for ext in ["doc", "docx", "odt", "rtf"] {
            assert_eq!(freedesktop_name(Category::Other, ext), "x-office-document");
        }
        assert_eq!(freedesktop_name(Category::Other, "zst"), "application-zstd");
        assert_eq!(freedesktop_name(Category::Executable, "msix"), "application-x-executable");
        assert_eq!(freedesktop_name(Category::Video, "mkv"), "video-x-generic");
    }
}
