//! Görüntüleyici sözleşmesi: dosyaya bakış (`Probe`), öncelik sırasıyla seçim (`pick`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AnyElement, App, Modifiers, Pixels, SharedString, Window};

/// Dosyanın başından okunan bayt sayısı (tür tanıma için).
pub const HEAD_LEN: usize = 16 * 1024;

/// Görüntüleyicilerin karar verdiği bilgi: ad, uzantı, ilk baytlar.
#[derive(Clone, Debug)]
pub struct Probe {
    pub path: PathBuf,
    /// Küçük harf, noktasız.
    pub ext: String,
    /// İlk 16 KB (klasörde, yoksa ya da okunamazsa boş).
    pub head: Vec<u8>,
    pub is_dir: bool,
    pub exists: bool,
}

impl Probe {
    pub fn ext_of(p: &Path) -> String {
        p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
    }

    pub fn read(path: &Path) -> Probe {
        // a file being downloaded, played from HyperDownload's local stream (`crate::look::stream`)
        if let Some((url, name)) = crate::look::stream::parse(path) {
            return Probe { path: path.to_path_buf(), ext: Probe::ext_of(Path::new(&name)), head: rf_player::stream_head(&url, HEAD_LEN), is_dir: false, exists: true };
        }
        let virtual_item = path.to_string_lossy().starts_with("::");
        let meta = if virtual_item { None } else { std::fs::metadata(path).ok() };
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let mut head = Vec::new();
        if meta.as_ref().is_some_and(|m| m.is_file()) {
            if let Ok(f) = std::fs::File::open(path) {
                // (whether an Illustrator file has its artwork in it is told by its page, which comes after a long header)
                let most = if Probe::ext_of(path) == "ai" { rf_win::design::XMP_SCAN } else { HEAD_LEN };
                let _ = f.take(most as u64).read_to_end(&mut head);
            }
        }
        Probe { path: path.to_path_buf(), ext: Probe::ext_of(path), head, is_dir, exists: meta.is_some() }
    }

    /// What the preview of `path` shows: the file itself, or for a shortcut to a document the document (issue 8864: a shortcut to a text
    /// file had no preview).
    pub fn shown(path: &Path) -> Probe {
        if let Some(target) = shortcut_target(path) {
            let probe = Probe::read(&target);
            if probe.is_file() {
                return probe;
            }
        }
        Probe::read(path)
    }

    /// Normal, var olan bir dosya (klasör ya da sanal öğe değil).
    pub fn is_file(&self) -> bool {
        self.exists && !self.is_dir
    }
}

/// The document a shortcut points at, as the shortcut says it: the target itself is not touched (it may be on a drive that sleeps).
/// None for everything else, a shortcut to a program included, which shows itself.
pub fn shortcut_target(path: &Path) -> Option<PathBuf> {
    const PROGRAMS: [&str; 7] = ["exe", "com", "bat", "cmd", "msi", "ps1", "lnk"];
    if Probe::ext_of(path) != "lnk" {
        return None;
    }
    let target = rf_win::shortcut::resolve(path).ok()?.target;
    let ext = Probe::ext_of(&target);
    (!ext.is_empty() && !PROGRAMS.contains(&ext.as_str())).then_some(target)
}

/// Whether the preview of `path` has to be opened off the UI thread: it, or the document it is a shortcut to, is in a slow place.
pub fn opens_slowly(path: &Path) -> bool {
    rf_win::drives::slow_to_read(path) || shortcut_target(path).is_some_and(|t| rf_win::drives::slow_to_read(&t))
}

/// Whether the first bytes look like text. With a UTF-16 BOM, two zero bytes count as a NUL
/// only in the same code unit. In "A一" in UTF-16 LE they belong to different letters.
/// Otherwise, reject consecutive zeros and allow at most 5 % control bytes (tab, line breaks,
/// form feed and escape don't count), except for UTF-16 with every other byte zero.
pub fn looks_like_text(head: &[u8]) -> bool {
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return !head.chunks_exact(2).any(|unit| unit == [0, 0]);
    }
    if head.windows(2).any(|w| w == [0, 0]) {
        return false;
    }
    let n = head.len();
    if n >= 8 {
        let zeros_at = |start: usize| head.iter().skip(start).step_by(2).filter(|&&b| b == 0).count();
        let half = n / 2;
        if zeros_at(1) * 10 >= half * 7 || zeros_at(0) * 10 >= half * 7 {
            return true; // UTF-16 without a BOM
        }
    }
    let control = head.iter().filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b)).count();
    control * 20 <= n
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    Dark,
    Light,
}

/// What a viewer's [`Viewer::loader`] opened off the UI thread, handed back through
/// [`Viewer::take_loaded`].
pub type Loaded = Box<dyn std::any::Any + Send>;

/// Görüntüleyicinin pencereye bildirdikleri.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// İçeriğin istediği boyut (mantıksal piksel).
    pub preferred: (f32, f32),
    /// Çalışma alanının en çok bu oranı kadar büyür.
    pub fit_ratio: f32,
    /// Başlık çubuğundaki metin (ör. "1920×1080: manzara.jpg").
    pub title: String,
    pub theme: Option<ThemeChoice>,
    /// Başlık çubuğu içeriğin üstünde durur ve kendiliğinden gizlenir (resim, video).
    pub overlay_titlebar: bool,
    pub resizable: bool,
    /// Gövdeden sürükleme dosyayı pencereden dışarı sürükler.
    pub drag_by_body: bool,
}

impl Prepared {
    pub fn new(preferred: (f32, f32), title: impl Into<String>) -> Prepared {
        Prepared { preferred, fit_ratio: 0.8, title: title.into(), theme: None, overlay_titlebar: false, resizable: true, drag_by_body: true }
    }
}

/// "Diğer" menüsüne görüntüleyicinin eklediği öğe.
#[derive(Clone)]
pub struct MoreItem {
    pub label: SharedString,
    pub enabled: bool,
    pub action: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl MoreItem {
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

pub trait Viewer: 'static {
    fn name(&self) -> &'static str;
    fn priority(&self) -> i32;
    fn can_handle(&self, f: &Probe) -> bool;
    /// The slow part of opening a file (a container's index, a PDF's pages). For a file on a
    /// network drive or another slow place it runs off the UI thread and its result reaches
    /// [`Viewer::take_loaded`] before [`Viewer::prepare`]; elsewhere `prepare` does the work
    /// itself. Viewers that only start background work in `prepare` need none.
    fn loader(&self) -> Option<fn(&Probe) -> Loaded> {
        None
    }
    fn take_loaded(&mut self, _loaded: Loaded) {}
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared;
    fn render(&mut self, window: &mut Window, cx: &mut App) -> AnyElement;
    fn more_menu(&self, _cx: &App) -> Vec<MoreItem> {
        vec![]
    }
    /// How far down the window its open "More" menu reaches (0 when closed), told before each `render`. For a viewer that shows its
    /// content in a window of its own, which would cover the menu.
    fn menu_reaches(&mut self, _bottom: Pixels, _cx: &mut App) {}
    /// The plain keys (no Ctrl, Alt, Shift) this viewer does something with now, by GPUI's names: [`Viewer::on_key`] gets them, also from
    /// the list the preview was opened from when that is switched on (`look_keys_from_list`). Asked at every draw: keep it cheap.
    fn keys(&self, _cx: &App) -> Vec<&'static str> {
        Vec::new()
    }
    /// Pencerenin işlemediği (değiştiricili) tuşlar; işlendiyse true.
    fn on_key(&mut self, _key: &str, _mods: &Modifiers, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }
    fn cleanup(&mut self) {}
}

/// Öncelik sırasıyla ilk işleyebilen görüntüleyici (eşit öncelikte kayıt sırası); hiçbiri yoksa Bilgi kartı.
pub fn pick(probe: &Probe) -> Box<dyn Viewer> {
    pick_from(super::viewers::all(), probe)
}

/// [`pick`] with the viewers that the user turned on in Settings.
pub fn pick_for(probe: &Probe, cx: &mut App) -> Box<dyn Viewer> {
    let html_page = cx.global::<crate::settings::Settings>().preview_html_page;
    pick_from(viewers_for(super::config::get(cx), html_page), probe)
}

#[cfg_attr(not(windows), allow(unused_variables, unused_mut))]
fn viewers_for(settings: &super::config::LookSettings, html_page: bool) -> Vec<Box<dyn Viewer>> {
    let mut all = super::viewers::all();
    #[cfg(windows)]
    if settings.look_f3d {
        all.push(Box::new(super::viewers::f3d::F3dViewer::default()));
    }
    // (one switch with the preview pane, in rustyfiles' own settings: issue 6544)
    #[cfg(windows)]
    if html_page {
        all.push(Box::new(super::viewers::html::HtmlViewer::default()));
    }
    all
}

fn pick_from(mut all: Vec<Box<dyn Viewer>>, probe: &Probe) -> Box<dyn Viewer> {
    all.sort_by_key(|v| std::cmp::Reverse(v.priority()));
    all.into_iter().find(|v| v.can_handle(probe)).unwrap_or_else(|| Box::new(super::viewers::info::InfoCard::default()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn probe(name: &str, head: &[u8]) -> Probe {
        Probe { path: PathBuf::from(name), ext: Probe::ext_of(Path::new(name)), head: head.to_vec(), is_dir: false, exists: true }
    }

    #[test]
    fn text_heuristic() {
        assert!(looks_like_text(b"merhaba\ndunya"));
        assert!(!looks_like_text(b"ab\0\0cd"));
        // binary with single NULs and control bytes; UTF-16 with and without a BOM; tabs and ANSI
        let bin: Vec<u8> = (0u8..=255).collect();
        assert!(!looks_like_text(&bin));
        assert!(looks_like_text(&[0xFF, 0xFE, b'a', 0, b'b', 0]));
        assert!(looks_like_text(&[b'm', 0, b'e', 0, b'r', 0, b'h', 0, b'a', 0, b'b', 0]));
        assert!(looks_like_text(b"col1\tcol2\r\nx\ty\r\n\x1b[31mred\x1b[0m"));
    }

    #[test]
    fn utf16_le_is_text_when_two_zero_bytes_meet_between_letters() {
        let head: Vec<_> = "\u{feff}A一".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(looks_like_text(&head));
    }

    #[test]
    fn utf16_be_is_text_when_two_zero_bytes_meet_between_letters() {
        let head: Vec<_> = "\u{feff}一A".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert!(looks_like_text(&head));
    }

    #[test]
    fn a_utf16_bom_does_not_hide_a_null_character() {
        assert!(!looks_like_text(&[0xFF, 0xFE, b'A', 0, 0, 0]));
        assert!(!looks_like_text(&[0xFE, 0xFF, 0, b'A', 0, 0]));
    }

    #[cfg(windows)]
    #[test]
    fn f3d_is_asked_only_when_it_is_turned_on() {
        use crate::look::config::LookSettings;
        let has_f3d = |s: &LookSettings| viewers_for(s, false).iter().any(|v| v.name() == "f3d");
        assert!(!has_f3d(&LookSettings::default()), "off by default");
        assert!(has_f3d(&LookSettings { look_f3d: true, ..Default::default() }));
    }

    #[cfg(windows)]
    #[test]
    fn html_is_drawn_as_a_page_only_when_it_is_turned_on() {
        let page = probe("sayfa.html", b"<!doctype html>");
        let picked = |on| pick_from(viewers_for(&Default::default(), on), &page).name();
        assert_eq!(picked(false), "document");
        // (every Windows has a handler for HTML; where it was taken away the text is still shown)
        let handler = rf_win::preview_host::handler_for(&page.path).is_some();
        assert_eq!(picked(true), if handler { "html" } else { "document" });
    }

    #[test]
    fn picks_by_priority() {
        assert_eq!(pick(&probe("a.svg", b"<svg")).name(), "image");
        assert_eq!(pick(&probe("a.zip", b"PK\x03\x04")).name(), "archive");
        // office files are zips, a database is known by its first bytes; HTML is drawn, not listed
        assert_eq!(pick(&probe("book.EPUB", b"PK\x03\x04\x14\0\0\0")).name(), "document");
        let mut mobi_header = [0; 78];
        mobi_header[60..68].copy_from_slice(b"BOOKMOBI");
        for name in ["book.MOBI", "book.azw", "book.azw3", "book.prc"] {
            assert_eq!(pick(&probe(name, &mobi_header)).name(), "document");
        }
        assert_eq!(pick(&probe("other.azw3", &[0; 78])).name(), "hex");
        assert_eq!(pick(&probe("rapor.docx", b"PK\x03\x04")).name(), "document");
        // (a UYAP document is a zip too: it is read as a document, not listed as an archive)
        assert_eq!(pick(&probe("dilekce.udf", b"PK\x03\x04")).name(), "document");
        assert_eq!(pick(&probe("tablo.xlsx", b"PK\x03\x04")).name(), "document");
        assert_eq!(pick(&probe("veri.db", b"SQLite format 3\0")).name(), "document");
        assert_eq!(pick(&probe("sayfa.html", b"<!doctype html>")).name(), "document");
        assert_eq!(pick(&probe("cokme.dmp", b"MDMP\x93\xa7")).name(), "document");
        assert_eq!(pick(&probe("a.unknownext", b"\0\0\x01")).name(), "hex");
        assert_eq!(pick(&probe("setup.exe", b"MZ\x90\0\x03\0\0\0")).name(), "info");
        assert_eq!(pick(&probe("notlar.unknownext", b"metin")).name(), "text");
        assert_eq!(pick(&probe("klip.mp4", b"\0\0\0\x18ftypmp42")).name(), "video");
        // a `.mod` is a camcorder's video only by its content: Go's is text (#8351)
        assert_eq!(pick(&probe("go.mod", b"module example.com/a\n\ngo 1.24\n")).name(), "text");
        // more table and Markdown extensions, notebooks, font collections
        assert_eq!(pick(&probe("veri.psv", b"a|b\n1|2\n")).name(), "csv");
        assert_eq!(pick(&probe("analiz.qmd", b"# Title\n")).name(), "markdown");
        assert_eq!(pick(&probe("defter.ipynb", b"{\"cells\": []}")).name(), "markdown");
        assert_eq!(pick(&probe("yazi.otc", b"ttcf\0\x02\0\0")).name(), "font");
        assert_eq!(pick(&probe("rapor.pdf", b"%PDF-1.7\n")).name(), "pdf");
        // a PDF with the wrong extension is still a PDF
        assert_eq!(pick(&probe("rapor.dat", b"%PDF-1.4\n")).name(), "pdf");
        // design files: the picture saved inside them; an Illustrator file that is a PDF is a PDF
        assert_eq!(pick(&probe("afis.cdr", b"PK\x03\x04\x14\0\0\x08")).name(), "image");
        assert_eq!(pick(&probe("logo.ai", b"%PDF-1.6\n%")).name(), "pdf");
        assert_eq!(pick(&probe("logo.eps", b"\xC5\xD0\xD3\xC6\x20\0\0\0")).name(), "image");
        // a macOS "._" sidecar named like a design is not one
        assert_eq!(pick(&probe("._afis.cdr", b"\0\x05\x16\x07\0\x02\0\0")).name(), "hex");
    }

    /// `.ts` hem TypeScript hem MPEG-TS: içerik karar verir (188 baytlık paketlerde 0x47 eşitleme baytı).
    #[test]
    fn ts_is_typescript_unless_transport_stream() {
        assert_eq!(pick(&probe("app.ts", b"export const x: number = 1;\n")).name(), "text");
        let mut ts = vec![0u8; 400];
        ts[0] = 0x47;
        ts[188] = 0x47;
        ts[376] = 0x47;
        assert_eq!(pick(&probe("kayit.ts", &ts)).name(), "video");
    }

    #[test]
    fn missing_file_goes_to_info() {
        assert_eq!(pick(&Probe::read(Path::new(r"C:\yok\x.mp4"))).name(), "info");
    }

    #[test]
    fn virtual_item_goes_to_info() {
        assert_eq!(pick(&Probe::read(Path::new("::{645FF040-5081-101B-9F08-00AA002F954E}"))).name(), "info");
    }

    #[test]
    fn folder_goes_to_info() {
        assert_eq!(pick(&Probe::read(&std::env::temp_dir())).name(), "info");
    }

    /// Issue 8864: the shortcut of a text file shows the text, the one of a program or of a folder shows itself.
    #[cfg(windows)]
    #[test]
    fn a_shortcut_to_a_document_shows_the_document() {
        let dir = std::env::temp_dir().join(format!("rf-look-lnk-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        for name in ["note.txt", "tool.exe", "gone.txt"] {
            std::fs::write(dir.join(name), "hello").unwrap();
        }
        let link = |to: &str| {
            let l = dir.join(format!("{to} link.lnk"));
            rf_win::shortcut::create(&l, &dir.join(to)).unwrap();
            l
        };
        let (note, tool, folder, gone) = (link("note.txt"), link("tool.exe"), link("folder"), link("gone.txt"));
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        let shown = Probe::shown(&note);
        assert_eq!((shown.ext.as_str(), shown.head.as_slice()), ("txt", b"hello".as_slice()));
        assert_eq!(pick(&shown).name(), pick(&Probe::read(&dir.join("note.txt"))).name());
        for other in [&tool, &folder, &gone] {
            assert_eq!(Probe::shown(other).path, *other);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
