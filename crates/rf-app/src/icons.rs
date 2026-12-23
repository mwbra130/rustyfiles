//! File categorization → symbol icon (Lucide) + type label.
//! Native shell icons/thumbnails come later via rf-win; this is the instant, zero-I/O fallback.

use crate::t;
use crate::image_cache::ImageCache;
use crate::settings::{PlaceholderIconsPref, Settings};
use gpui::{AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, Pixels, Styled, div, img};
use rf_core::Entry;
use rf_ui::{Icon, IconName as L, LoadingIcon, tokens::icon};
use std::path::Path;

pub fn loading_icon(side: Pixels, dark: bool, fallback: Option<Category>) -> AnyElement {
    LoadingIcon::new(side, fallback.map(|cat| (icon_for(cat), crate::theme::kind_color(cat, dark)))).into_any_element()
}

/// Read the choices once for the visible rows of a list or column.
pub struct RowIcons {
    previews: bool,
    windows: PlaceholderIconsPref,
    dark: bool,
}

impl RowIcons {
    pub fn new(settings: &Settings, dark: bool) -> Self {
        Self { previews: settings.show_thumbnails, windows: settings.windows_placeholder_icons, dark }
    }

    fn fallback(&self, is_dir: bool, classify: impl FnOnce() -> Category) -> Option<Category> {
        (!self.windows.applies(is_dir)).then(classify)
    }

    pub fn render(&self, images: &Entity<ImageCache>, dir: Option<&Path>, e: &Entry, animated_row: Option<usize>, cx: &mut App) -> AnyElement {
        let Some(dir) = dir else {
            return loading_icon(icon::MD, self.dark, self.fallback(e.is_dir(), || category(e)));
        };
        images.update(cx, |cache, cx| {
            // Classifying a .ts file can start a video probe. Only a visible fallback needs it.
            let Some(im) = cache.row_picture(dir, e, self.previews, cx) else {
                let fallback = self.fallback(e.is_dir(), || cache.entry_category(dir, e, cx));
                return loading_icon(icon::MD, self.dark, fallback);
            };
            // An animated pack icon keeps its frame under the Details row's id.
            let id = animated_row.filter(|_| im.frame_count() > 1);
            let picture = img(im).size(icon::MD).flex_shrink_0();
            match id {
                Some(row) => picture.id(("anim-row-icon", row)).into_any_element(),
                None => picture.into_any_element(),
            }
        })
    }
}

pub fn windows_home_icon(size: Pixels) -> AnyElement {
    #[cfg(target_os = "windows")]
    {
        windows_theme_glyph("\u{E80F}", size)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Icon::new(L::House).size(size).into_any_element()
    }
}

fn windows_theme_font_for_build(build: u32) -> &'static str {
    if build >= 22000 {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    }
}

#[cfg(target_os = "windows")]
pub fn windows_theme_font_family() -> &'static str {
    windows_theme_font_for_build(rf_win::osver::build())
}

#[cfg(target_os = "windows")]
pub fn windows_theme_glyph(glyph: &'static str, size: Pixels) -> AnyElement {
    div()
        .size(size)
        .flex()
        .items_center()
        .justify_center()
        .font_family(windows_theme_font_family())
        .text_size(size)
        .child(glyph)
        .into_any_element()
}

// Pass the static UTF-8 directly to GPUI. No string allocation for each toolbar button.
pub fn windows_theme_icon_glyph(icon: L) -> Option<&'static str> {
    Some(match icon {
        L::ArrowLeft => "\u{E72B}",
        L::ArrowRight => "\u{E72A}",
        L::ArrowDownUp | L::ArrowUpDown => "\u{E8CB}",
        L::ChevronDown => "\u{E70D}",
        L::CirclePlus | L::Plus => "\u{E710}",
        L::ClipboardCopy | L::Copy => "\u{E8C8}",
        L::ClipboardPaste => "\u{E77F}",
        L::Ellipsis => "\u{E712}",
        L::Eye => "\u{E890}",
        // (Hide: the struck-out eye in the same set as the open one, issue 443)
        L::EyeOff => "\u{ED1A}",
        L::FolderInput | L::FolderPlus => "\u{E8F4}",
        L::House => "\u{E80F}",
        L::LayoutGrid => "\u{ECA5}",
        L::ListFilter => "\u{E71C}",
        // (the preview pane: a box with a pane on its right, not the eye of "View", issue 400)
        L::PanelRight => "\u{EA4C}",
        L::Scissors => "\u{E8C6}",
        L::Share2 => "\u{E72D}",
        L::TextCursorInput => "\u{E8AC}",
        L::Trash => "\u{E74D}",
        L::Wrench => "\u{E946}",
        L::RotateCw => "\u{E72C}",
        L::RotateCcw => "\u{E80D}",
        L::Undo2 => "\u{E7A7}",
        L::Redo2 => "\u{E7A6}",
        _ => return None,
    })
}

#[cfg(test)]
mod windows_theme_tests {
    use super::windows_theme_icon_glyph;

    #[test]
    fn standard_actions_use_windows_glyphs_when_available() {
        use rf_ui::IconName as L;

        for (icon, glyph) in [
            (L::ArrowLeft, "\u{E72B}"),
            (L::ArrowRight, "\u{E72A}"),
            (L::ArrowDownUp, "\u{E8CB}"),
            (L::ArrowUpDown, "\u{E8CB}"),
            (L::ChevronDown, "\u{E70D}"),
            (L::CirclePlus, "\u{E710}"),
            (L::Plus, "\u{E710}"),
            (L::ClipboardCopy, "\u{E8C8}"),
            (L::ClipboardPaste, "\u{E77F}"),
            (L::Copy, "\u{E8C8}"),
            (L::Ellipsis, "\u{E712}"),
            (L::Eye, "\u{E890}"),
            (L::EyeOff, "\u{ED1A}"),
            (L::FolderInput, "\u{E8F4}"),
            (L::FolderPlus, "\u{E8F4}"),
            (L::LayoutGrid, "\u{ECA5}"),
            (L::ListFilter, "\u{E71C}"),
            (L::PanelRight, "\u{EA4C}"),
            (L::House, "\u{E80F}"),
            (L::Scissors, "\u{E8C6}"),
            (L::Share2, "\u{E72D}"),
            (L::TextCursorInput, "\u{E8AC}"),
            (L::Trash, "\u{E74D}"),
            (L::Wrench, "\u{E946}"),
            (L::RotateCw, "\u{E72C}"),
            (L::RotateCcw, "\u{E80D}"),
            (L::Undo2, "\u{E7A7}"),
            (L::Redo2, "\u{E7A6}"),
        ] {
            assert_eq!(windows_theme_icon_glyph(icon), Some(glyph), "{}", icon.path());
        }
    }

    #[test]
    fn other_icons_keep_the_program_default() {
        use rf_ui::IconName as L;

        for icon in [
            L::Archive,
            L::ChartPie,
            L::Link,
            L::Search,
            L::Settings,
            L::SquareTerminal,
            L::Star,
        ] {
            assert_eq!(windows_theme_icon_glyph(icon), None, "{}", icon.path());
        }
    }

    #[test]
    fn windows_10_uses_mdl2_and_windows_11_uses_fluent_icons() {
        assert_eq!(super::windows_theme_font_for_build(19045), "Segoe MDL2 Assets");
        assert_eq!(super::windows_theme_font_for_build(22000), "Segoe Fluent Icons");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Folder,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Document,
    Spreadsheet,
    Pdf,
    Executable,
    Text,
    Other,
}

pub fn category(e: &Entry) -> Category {
    if e.is_dir() {
        return Category::Folder;
    }
    if part_of_archive(e).is_some() {
        return Category::Archive;
    }
    category_for_ext(&e.ext)
}

/// The extension of the split archive `e` is a part of (`x.zip.004`: "zip").
pub fn part_of_archive(e: &Entry) -> Option<&'static str> {
    if e.is_dir() || e.ext.len() < 3 || !e.ext.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    crate::archive_view::split_part(&e.name).map(|(ext, _)| ext)
}

/// The extension whose icon `e` shows: a split archive's part shows the archive's.
pub fn icon_ext(e: &Entry) -> &str {
    match part_of_archive(e) {
        Some(ext) => ext.rsplit('.').next().unwrap_or(ext),
        None => &e.ext,
    }
}

/// Every extension [`category_for_ext`] gives a kind (the same words, in the same order): what a search by kind asks for
/// (`search_kinds`). An extension added to the match below belongs here too; a test holds the two together one way.
pub const KNOWN_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "svg", "psd", "psb", "pdd", "raw", "cr2", "cr3",
    "nef", "arw", "dng", "jfif", "exr", "jxl", "jxr", "wdp", "mp4", "mov", "mkv", "avi", "wmv", "webm", "m4v", "mpg", "mpeg",
    "flv", "mxf", "braw", "r3d", "m2ts", "mts", "3gp", "prproj", "aep", "drp", "mp3", "wav", "flac", "aac", "ogg", "m4a", "wma",
    "opus", "aiff", "aif", "mid", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "img", "vhd",
    "vhdx", "rs", "c", "h", "cpp", "hpp", "cs", "js", "jsx", "ts", "tsx", "py", "go", "java", "kt", "swift", "rb", "php", "html",
    "htm", "css", "scss", "json", "toml", "yaml", "yml", "xml", "sh", "ps1", "bat", "cmd", "lua", "sql", "vue", "svelte",
    "dart", "zig", "mjs", "cjs", "ini", "cfg", "lock", "doc", "docx", "odt", "rtf", "udf", "pages", "ppt", "pptx", "key", "odp", "xls",
    "xlsx", "csv", "ods", "numbers", "pdf", "exe", "msi", "appx", "msix", "dll", "sys", "lnk", "url", "com", "scr", "txt", "md",
    "log", "nfo", "srt", "vtt",
];

pub fn category_for_ext(ext: &str) -> Category {
    use Category::*;
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "heif" | "avif"
        | "svg" | "psd" | "psb" | "pdd" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "jfif" | "exr"
        // (JPEG XL, JPEG XR: pictured by the shell when a codec for them is installed, as jxl-winthumb is: issue 179)
        | "jxl" | "jxr" | "wdp" => Image,
        // .ts is TypeScript far more often than an MPEG transport stream (issue 2237); Quick Look still probes the header for 0x47 sync bytes.
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "mxf" | "braw"
        | "r3d" | "m2ts" | "mts" | "3gp" | "prproj" | "aep" | "drp" => Video,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "aif" | "mid" => Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso" | "img" | "vhd"
        | "vhdx" => Archive,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "js" | "jsx" | "ts" | "tsx" | "py" | "go" | "java" | "kt"
        | "swift" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml"
        | "xml" | "sh" | "ps1" | "bat" | "cmd" | "lua" | "sql" | "vue" | "svelte" | "dart" | "zig" | "jsx_"
        | "mjs" | "cjs" | "ini" | "cfg" | "lock" => Code,
        // (udf: a UYAP document, the Turkish courts' own format)
        "doc" | "docx" | "odt" | "rtf" | "udf" | "pages" | "ppt" | "pptx" | "key" | "odp" => Document,
        "xls" | "xlsx" | "csv" | "ods" | "numbers" => Spreadsheet,
        "pdf" => Pdf,
        "exe" | "msi" | "appx" | "msix" | "dll" | "sys" | "lnk" | "url" | "com" | "scr" => Executable,
        "txt" | "md" | "log" | "nfo" | "srt" | "vtt" => Text,
        _ => Other,
    }
}

/// Files the shell can render a content thumbnail for: the types of our own list, and those of `may_have_thumbnail`.
pub fn has_thumbnail(e: &Entry) -> bool {
    has_sure_thumbnail(e) || may_have_thumbnail(e)
}

/// Files whose icon is their own picture: a program's logo, a shortcut's target icon, a `.url`'s site icon (`has_unique_icon`). Windows
/// draws it from the file itself, so there is no content thumbnail to ask for; its icon is what the list shows in its row, and the
/// preview pane shows that same picture instead of the type's glyph (issue 3290).
pub fn has_own_icon(e: &Entry) -> bool {
    !e.is_dir() && !e.is_cloud_placeholder() && rf_win::thumbs::has_unique_icon(&e.ext)
}

/// The types that are pictured as a matter of course: pictures, videos, PDFs and a few more.
pub fn has_sure_thumbnail(e: &Entry) -> bool {
    if e.is_dir() || e.is_cloud_placeholder() {
        return false;
    }
    matches!(category(e), Category::Image | Category::Video | Category::Pdf)
        || matches!(&*e.ext, "docx" | "pptx" | "xlsx" | "psd" | "psb" | "pdd" | "blend" | "3mf" | "stl" | "glb")
        || rf_win::design::is_design_ext(&e.ext)
}

/// Any other type a thumbnail provider is registered for with Windows: a sound file's cover, a font's sample, and whatever an
/// installed thumbnail extension draws (issue 307: SageThumbs 2K's types stayed icons). Such a file may or may not have a picture:
/// one that has none looks as it did before. Not programs and shortcuts: those keep their own icons (a shortcut's "thumbnail"
/// would be its target's).
pub fn may_have_thumbnail(e: &Entry) -> bool {
    !e.is_dir()
        && !e.is_cloud_placeholder()
        && !has_sure_thumbnail(e)
        && category(e) != Category::Executable
        && (rf_win::thumbs::has_provider(&e.ext) || PACKAGED_PROVIDERS.contains(&&*e.ext))
}

/// Types whose thumbnail provider comes inside a packaged (MSIX) app: the registry the provider check reads does not name it, but
/// the shell finds and uses it (discussion 731: Affinity's files were pictured in File Explorer and stayed icons here). A file of
/// such a type without the app installed only costs one question to the shell.
const PACKAGED_PROVIDERS: &[&str] = &["af", "afdesign", "afphoto", "afpub", "aftemplate"];

pub fn icon_for(cat: Category) -> L {
    use Category::*;
    match cat {
        Folder => L::Folder,
        Image => L::FileImage,
        Video => L::FileVideoCamera,
        Audio => L::FileMusic,
        Archive => L::FileArchive,
        Code => L::FileCode,
        Document => L::FileText,
        Spreadsheet => L::FileSpreadsheet,
        Pdf => L::FileText,
        Executable => L::AppWindow,
        Text => L::FileText,
        Other => L::File,
    }
}

pub fn type_label(e: &Entry) -> String {
    match part_of_archive(e) {
        Some(ext) => part_label(ext),
        None => type_label_of(e.is_dir(), &e.ext),
    }
}

/// The type of a part of a split archive with the extension `ext` ("ZIP archive part").
pub fn part_label(ext: &str) -> String {
    format!("{} {}", ext.to_uppercase(), t!("arşiv parçası"))
}

/// [`type_label`] for a folder or for a file's extension (lower case, no dot).
pub fn type_label_of(dir: bool, ext: &str) -> String {
    if dir {
        return t!("Dosya klasörü").into();
    }
    match ext {
        "" => t!("Dosya").into(),
        "exe" => t!("Uygulama").into(),
        "lnk" => t!("Kısayol").into(),
        "txt" => t!("Metin Belgesi").into(),
        "pdf" => t!("PDF Belgesi").into(),
        "zip" => t!("Sıkıştırılmış (zip) klasör").into(),
        ext => format!("{} {}", ext.to_uppercase(), t!("Dosyası")),
    }
}

#[cfg(test)]
mod category_tests {
    use super::{Category, category_for_ext};

    #[test]
    fn only_rows_showing_a_symbol_need_a_category() {
        use super::{PlaceholderIconsPref as P, RowIcons};

        for (windows, folder, file) in [
            (P::Off, Some(Category::Folder), Some(Category::Video)),
            (P::Folders, None, Some(Category::Video)),
            (P::Files, Some(Category::Folder), None),
            (P::All, None, None),
        ] {
            let rows = RowIcons { previews: true, windows, dark: false };
            assert_eq!(rows.fallback(true, || folder.expect("unexpected folder lookup")), folder);
            assert_eq!(rows.fallback(false, || file.expect("unexpected file probe")), file);
        }
    }

    #[test]
    fn ts_is_code_by_extension() {
        assert_eq!(category_for_ext("ts"), Category::Code);
        assert_eq!(category_for_ext("m2ts"), Category::Video);
    }
}
