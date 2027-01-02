//! Metin ve kod görüntüleyici. Dosya parça parça okunur: satır başları arka planda dizinlenir,
//! yalnız ekrandaki satırlar çözülür ve çizilir (çok büyük günlük dosyaları da anında açılır).
//! 2 MB'a kadar bilinen kod dosyaları syntect ile arka planda renklendirilir.
//! Alt+L satır numaraları, Alt+Z sözcük kaydırma (ayar olarak saklanır).

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex};
use parking_lot::RwLock;
use rf_core::textload::TextFile;

use crate::look::viewer::{Prepared, Probe, Viewer, looks_like_text};
use crate::look::config::LookSettings;
use super::text_select::{self, Pos, Selection};

/// Bilinen metin uzantıları; bunların dışında içerik metne benziyorsa da açılır.
pub const EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "log", "ini", "cfg", "conf", "toml", "yaml", "yml", "json", "jsonc", "json5", "xml", "csv", "tsv", "rs", "c",
    "h", "cpp", "hpp", "cc", "cs", "java", "kt", "go", "py", "rb", "php", "js", "mjs", "cjs", "ts", "tsx", "jsx", "css", "scss", "less",
    "html", "htm", "vue", "svelte", "sh", "bash", "zsh", "ps1", "psm1", "bat", "cmd", "sql", "lua", "pl", "r", "swift", "dart", "gradle",
    "cmake", "make", "mk", "dockerfile", "gitignore", "gitattributes", "editorconfig", "env", "srt", "vtt", "ass", "nfo", "reg", "inf",
    "properties", "lock", "diff", "patch", "tex", "rst", "adoc", "asm", "s", "hlsl", "glsl", "wgsl", "zig", "nim", "ex", "exs", "erl",
    "hs", "ml", "fs", "clj", "scala", "groovy", "vb", "vbs", "tcl", "awk", "sed", "csproj", "sln", "props", "targets", "xaml", "plist",
];

/// Metin sezgisi yalnız bu boyuta kadar denenir (büyük ikili dosyalar metin sanılmasın).
const SNIFF_MAX: u64 = 64 << 20;
/// Renklendirme bu boyuta kadar (tüm dosya arka planda işlenir).
const HIGHLIGHT_MAX: u64 = 2 << 20;
/// Bir satırdan en çok bu kadar karakter çizilir.
const LINE_MAX_CHARS: usize = 20_000;
/// The most Ctrl+C puts on the clipboard (bytes): Windows keeps it there twice as long again, in UTF-16.
const COPY_MAX: usize = 128 << 20;

#[derive(Default)]
pub struct TextViewer {
    view: Option<Entity<TextView>>,
}

impl Viewer for TextViewer {
    fn name(&self) -> &'static str {
        "text"
    }
    fn priority(&self) -> i32 {
        -5
    }
    fn can_handle(&self, f: &Probe) -> bool {
        if !f.is_file() {
            return false;
        }
        if EXTENSIONS.contains(&f.ext.as_str()) {
            return true;
        }
        // certificates get the info card (subject, issuer, validity), even as PEM text
        if ["cer", "crt", "der", "pem"].contains(&f.ext.as_str()) {
            return false;
        }
        let small = std::fs::metadata(&f.path).map_or(true, |m| m.len() <= SNIFF_MAX);
        small && !f.head.is_empty() && looks_like_text(&f.head)
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let name = super::file_name(&f.path);
        let path = f.path.clone();
        self.view = Some(cx.new(|cx| TextView::new(&path, cx)));
        Prepared::new((900.0, 700.0), name)
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn on_key(&mut self, key: &str, mods: &Modifiers, _window: &mut Window, cx: &mut App) -> bool {
        // Ctrl+A selects the whole file, Ctrl+C copies what is selected
        if mods.control && !mods.alt && !mods.shift && !mods.platform {
            let Some(v) = &self.view else { return false };
            return match key {
                "a" => {
                    v.update(cx, |v, cx| v.select_all(cx));
                    true
                }
                "c" => v.update(cx, |v, cx| v.copy(cx)),
                _ => false,
            };
        }
        if !mods.alt || mods.control || mods.shift {
            return false;
        }
        let toggle: fn(&mut LookSettings) = match key {
            "l" => |s| s.look_text_line_numbers = !s.look_text_line_numbers,
            "z" => |s| s.look_text_wrap = !s.look_text_wrap,
            _ => return false,
        };
        crate::look::config::update(cx, |s| toggle(s));
        if let Some(v) = &self.view {
            v.update(cx, |v, cx| v.relayout(cx));
        }
        true
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

/// Satır başına renk aralıkları (bayt aralığı, renk 0xRRGGBB).
pub(crate) type Spans = Vec<Vec<(Range<usize>, u32)>>;

pub struct TextView {
    file: Option<Arc<TextFile>>,
    error: Option<String>,
    list: ListState,
    spans: Arc<RwLock<Option<Spans>>>,
    _tasks: Vec<Task<()>>,
    /// Horizontal scroll (px) when lines don't wrap.
    hoff: f32,
    /// Longest line drawn so far (characters) and the view's width: the horizontal range.
    cols: std::rc::Rc<std::cell::Cell<usize>>,
    view_w: std::rc::Rc<std::cell::Cell<f32>>,
    /// The selected text, and whether the left button is still held after the press that started it.
    sel: Option<Selection>,
    dragging: bool,
    /// The copy being read from the file.
    copying: Option<Task<()>>,
}

pub(crate) fn syntax_highlight(path: &Path, text: &str, dark: bool) -> Option<Spans> {
    use syntect::easy::HighlightLines;
    use syntect::highlighting::ThemeSet;
    use std::sync::OnceLock;
    static TS: OnceLock<ThemeSet> = OnceLock::new();
    let ts = TS.get_or_init(ThemeSet::load_defaults);
    let (ss, syntax) = super::code_syntax::find(path, text.lines().next().unwrap_or(""))?;
    let theme = &ts.themes[if dark { "base16-ocean.dark" } else { "InspiredGitHub" }];
    let mut h = HighlightLines::new(syntax, theme);
    let mut out = Vec::new();
    for line in syntect::util::LinesWithEndings::from(text) {
        let regions = h.highlight_line(line, ss).ok()?;
        let mut pos = 0;
        let mut spans = Vec::new();
        for (style, piece) in regions {
            let c = style.foreground;
            let end = pos + piece.trim_end_matches(['\n', '\r']).len();
            if end > pos {
                spans.push((pos..end, (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32));
            }
            pos += piece.len();
        }
        out.push(spans);
    }
    Some(out)
}

impl TextView {
    fn new(path: &Path, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        let mut v = Self { file: None, error: None, list, spans: Default::default(), _tasks: Vec::new(), hoff: 0., cols: Default::default(), view_w: Default::default(), sel: None, dragging: false, copying: None };
        match TextFile::open(path) {
            Ok(f) => {
                let f = Arc::new(f);
                v.file = Some(f.clone());
                v.index(f.clone(), cx);
                if f.len() <= HIGHLIGHT_MAX {
                    v.highlight(path, cx);
                }
            }
            Err(e) => v.error = Some(e.to_string()),
        }
        v
    }

    /// Satır başlarını arka planda dizinler; liste büyüdükçe güncellenir.
    fn index(&mut self, f: Arc<TextFile>, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let worker = f.clone();
        std::thread::Builder::new()
            .name("look-textindex".into())
            .spawn(move || {
                let mut last = std::time::Instant::now();
                let mut first = true;
                while worker.index_chunk() {
                    if first || last.elapsed() > Duration::from_millis(120) {
                        first = false;
                        last = std::time::Instant::now();
                        if tx.unbounded_send(()).is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.unbounded_send(());
            })
            .ok();
        self.sync_count();
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while rx.next().await.is_some() {
                if this
                    .update(cx, |v, cx| {
                        v.sync_count();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn sync_count(&mut self) {
        let Some(f) = &self.file else { return };
        let n = f.line_count();
        let old = self.list.item_count();
        if n > old {
            self.list.splice(old..old, n - old);
        }
    }

    fn highlight(&mut self, path: &Path, cx: &mut Context<Self>) {
        let path = path.to_path_buf();
        let spans = self.spans.clone();
        let dark = cx.window_appearance_dark();
        let task = cx.background_spawn(async move {
            let bytes = std::fs::read(&path).ok()?;
            let (text, _) = rf_core::textload::detect_and_decode(&bytes);
            syntax_highlight(&path, &text, dark)
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            if let Some(s) = task.await {
                *spans.write() = Some(s);
                let _ = this.update(cx, |v, cx| {
                    v.list.remeasure();
                    cx.notify();
                });
            }
        }));
    }

    /// Satır numarası ya da kaydırma değişti: satırlar yeniden ölçülür.
    fn relayout(&mut self, cx: &mut Context<Self>) {
        self.list.remeasure();
        cx.notify();
    }

    /// A left press at `pos` of a line drawn as `drawn`: one click starts a selection (Shift extends the one there is), two take
    /// the word, three the line.
    fn press(&mut self, pos: Pos, drawn: &str, clicks: usize, shift: bool, cx: &mut Context<Self>) {
        let line = |a: usize, b: usize| Selection { anchor: Pos { line: pos.line, off: a }, cursor: Pos { line: pos.line, off: b } };
        self.sel = Some(match (clicks, self.sel) {
            (1, Some(s)) if shift => Selection { anchor: s.anchor, cursor: pos },
            (2, _) => {
                let w = text_select::word_at(drawn, pos.off);
                line(w.start, w.end)
            }
            (n, _) if n >= 3 => line(0, text_select::END),
            _ => Selection::at(pos),
        });
        self.dragging = clicks == 1;
        cx.notify();
    }

    /// The pointer is over `pos` of a line: a drag moves the selection's end there.
    fn drag_to(&mut self, pos: Pos, held: bool, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        // (the button was let go outside the window)
        if !held {
            self.dragging = false;
            return;
        }
        if let Some(s) = &mut self.sel
            && s.cursor != pos
        {
            s.cursor = pos;
            cx.notify();
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.sel = Some(Selection::all());
        cx.notify();
    }

    /// Puts the selected text on the clipboard; false when nothing is selected. The text is read from the file on a background
    /// thread: a selection can be the whole of a large log.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(file), Some(sel)) = (self.file.clone(), self.sel) else { return false };
        if sel.is_empty() {
            return false;
        }
        let ex = cx.background_executor().clone();
        let task = cx.background_spawn(async move {
            // the lines of a file still being indexed are not known yet, and Ctrl+A takes them too
            while sel.ordered().1.line == text_select::END && !file.is_indexed() {
                ex.timer(Duration::from_millis(20)).await;
            }
            text_select::copy_file(&file, &sel, COPY_MAX)
        });
        self.copying = Some(cx.spawn(async move |_, cx| match task.await {
            Some(text) => {
                let _ = cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
            None => log::warn!("look: the selection could not be read or exceeded {} MB", COPY_MAX >> 20),
        }));
        true
    }
}

/// The byte length can rule out a longer line cheaply, but a shorter line with multibyte letters can have more bytes.
fn remember_width(cols: &std::cell::Cell<usize>, line: &str) {
    if line.len() > cols.get() {
        cols.set(cols.get().max(line.chars().count()));
    }
}

/// The drawn offset under `at` in a line's text: past its end is [`text_select::END`].
fn offset_at(layout: &TextLayout, at: Point<Pixels>, len: usize) -> usize {
    let i = layout.index_for_position(at).unwrap_or_else(|i| i);
    if i >= len { text_select::END } else { i }
}

/// The next link prefix at or after `at`, found by its anchor (`://` or the dot of `www.`) instead of
/// lowercasing the whole line: a visible line with no link allocates nothing.
fn next_link(line: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut best: Option<(usize, usize)> = None;
    let mut from = at;
    while let Some(i) = line[from..].find("://") {
        let p = from + i;
        if p >= 5 && bytes[p - 5..p].eq_ignore_ascii_case(b"https") {
            best = Some((p - 5, 8));
            break;
        }
        if p >= 4 && bytes[p - 4..p].eq_ignore_ascii_case(b"http") {
            best = Some((p - 4, 7));
            break;
        }
        from = p + 3;
    }
    let mut from = at;
    while let Some(i) = line[from..].find('.') {
        let p = from + i;
        if p >= 3 && bytes[p - 3..=p].eq_ignore_ascii_case(b"www.") {
            if best.is_none_or(|(x, _)| p - 3 < x) {
                best = Some((p - 3, 4));
            }
            break;
        }
        from = p + 1;
    }
    best
}

/// The web links of a line, as byte ranges (discussion 1195: links in a text file can be clicked). Only `http://`, `https://` and
/// `www.` are taken, so a text file cannot make a click start a program or open a local path. A link ends at white space, a quote
/// or an angle bracket; full stops, commas and the like at its end are left out, and so is a closing bracket it did not open (a
/// link written in brackets, as in "(see https://x.y/z)").
fn links(line: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < line.len() {
        let Some((start, prefix)) = next_link(line, at) else { break };
        // "www." inside a word ("awww.") is not a link
        if prefix == 4 && line[..start].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '/' || c == '.') {
            at = start + prefix;
            continue;
        }
        let mut end = line[start..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`')).map_or(line.len(), |i| start + i);
        loop {
            let url = &line[start..end];
            match url.chars().next_back() {
                Some('.' | ',' | ';' | ':' | '!' | '?') => end -= 1,
                Some(')') if url.matches(')').count() > url.matches('(').count() => end -= 1,
                // The closing bracket of an IPv6 address belongs to the link, even at the end of a sentence.
                Some(']') if url.matches(']').count() > url.matches('[').count() => end -= 1,
                Some('}') => end -= 1,
                _ => break,
            }
        }
        if end > start + prefix {
            out.push(start..end);
        }
        at = end.max(start + prefix);
    }
    out
}

/// Takes out a link that runs into the "…" of a shortened line: the rest of its address is not there, and a click would open
/// another page (issue 9438).
fn whole_links(line: &str, found: &mut Vec<Range<usize>>) {
    found.retain(|r| r.end < line.len());
}

/// What a click on a link opens: `www.` gets its https.
fn link_target(text: &str) -> String {
    if text.len() >= 4 && text[..4].eq_ignore_ascii_case("www.") { format!("https://{text}") } else { text.to_string() }
}

/// A line of text as an element: its highlights, and its links as places to click.
fn line_text(id: ElementId, styled: StyledText, found: Vec<Range<usize>>, targets: Vec<String>) -> AnyElement {
    if targets.is_empty() {
        return styled.into_any_element();
    }
    InteractiveText::new(id, styled)
        .on_click(found, move |k, _, _| {
            let Some(url) = targets.get(k).cloned() else { return };
            // (the shell may take a moment to start the browser: not on the interface thread)
            std::thread::spawn(move || {
                if let Err(e) = rf_win::shell::open(Path::new(&url)) {
                    log::warn!("look: open link: {e:#}");
                }
            });
        })
        .into_any_element()
}

/// Right-to-left embedding (RLE) and its end (PDF): text between them is laid out right to left, so the full stop, brackets and
/// numbers of a Hebrew, Arabic or Persian line stand where its reader expects them. Not the isolate pair (RLI, PDI) that
/// `rtl::display_text` uses for names: the text layout here leaves a line's base direction left to right with those, and a
/// Hebrew sentence still ended with its full stop on the right.
const RLE: &str = "\u{202B}";
const PDF: &str = "\u{202C}";

/// What to add to a place the text layout gives for a right-to-left row to get where it is on screen. The layout counts from
/// the left of its box as if the row were not aligned, and from where its first letter (drawn at the right) starts, so its
/// places run below that; the leftmost of them is where the drawn row begins.
fn row_offset(layout: &TextLayout) -> Pixels {
    let width = layout.line_layouts().first().map(|l| l.width()).unwrap_or_default();
    let bounds = layout.bounds();
    let left = (0..=layout.len()).filter_map(|k| layout.position_for_index(k).map(|p| p.x)).min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(bounds.origin.x);
    bounds.origin.x + (bounds.size.width - width).max(px(0.)) - left
}

/// The place in a right-to-left row under `x` (in the layout's own count, see [`row_offset`]). The toolkit's own lookup
/// walks the letters left to right and stops at the first, so the nearest letter is found here, and the side of it that was
/// pressed says whether the place is before or after it (in a right-to-left run, its right side is before it).
fn rtl_index_at(layout: &TextLayout, x: Pixels, is_place: impl Fn(usize) -> bool) -> usize {
    let len = layout.len();
    // (only the places between letters: a Hebrew letter is two bytes, and a place inside it is no place)
    let places: Vec<(usize, Pixels)> = (0..=len).filter(|&k| is_place(k)).filter_map(|k| layout.position_for_index(k).map(|p| (k, p.x))).collect();
    let Some(&(k, kx)) = places.iter().min_by(|a, b| (a.1 - x).abs().partial_cmp(&(b.1 - x).abs()).unwrap_or(std::cmp::Ordering::Equal)) else { return 0 };
    // the next letter's place: to the left of this one in a right-to-left run
    let next = places.iter().find(|(j, _)| *j > k);
    match next {
        Some(&(j, jx)) if jx < kx => if x >= kx { k } else { j },
        Some(&(j, _)) => if x < kx { k } else { j },
        None => k,
    }
}

/// The rows of a wrapped line, from where the wrapper starts each next row; the spaces a row ends with are left out (they would
/// stand at its left edge).
fn rows_between(line: &str, starts: &[usize]) -> Vec<Range<usize>> {
    let mut rows = Vec::with_capacity(starts.len() + 1);
    let mut from = 0;
    for &next in starts.iter().chain(std::iter::once(&line.len())) {
        if next <= from || next > line.len() || !line.is_char_boundary(next) {
            continue;
        }
        rows.push(from..from + line[from..next].trim_end().len());
        from = next;
    }
    if rows.is_empty() {
        rows.push(0..line.len());
    }
    rows
}

/// One row of a right-to-left line: its text between RLE and PDF, the highlights moved to match, and the links on it with
/// the number of the link each piece belongs to (a link cut by the wrap can be clicked on both rows).
fn rtl_row(
    line: &str,
    row: Range<usize>,
    highlights: &[(Range<usize>, HighlightStyle)],
    links: &[Range<usize>],
) -> (String, Vec<(Range<usize>, HighlightStyle)>, Vec<(usize, Range<usize>)>) {
    let inside = |r: &Range<usize>| {
        let (start, end) = (r.start.max(row.start), r.end.min(row.end));
        (start < end).then(|| start - row.start + RLE.len()..end - row.start + RLE.len())
    };
    let text = format!("{RLE}{}{PDF}", &line[row.clone()]);
    let highlights = highlights.iter().filter_map(|(r, h)| inside(r).map(|r| (r, *h))).collect();
    let links = links.iter().enumerate().filter_map(|(k, r)| inside(r).map(|r| (k, r))).collect();
    (text, highlights, links)
}

/// Sekmeleri dört boşluğa açar; renk aralıklarını (özgün satırdaki bayt konumları) buna göre kaydırır.
pub(crate) fn expand_tabs(line: &str, spans: &[(Range<usize>, u32)]) -> (String, Vec<(Range<usize>, u32)>) {
    if !line.contains('\t') {
        return (line.to_string(), spans.to_vec());
    }
    let shift = |pos: usize| pos + 3 * line.as_bytes()[..pos.min(line.len())].iter().filter(|b| **b == b'\t').count();
    let spans = spans.iter().map(|(r, c)| (shift(r.start)..shift(r.end), *c)).collect();
    (line.replace('\t', "    "), spans)
}

trait DarkAppearance {
    fn window_appearance_dark(&self) -> bool;
}

impl DarkAppearance for App {
    fn window_appearance_dark(&self) -> bool {
        matches!(self.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark)
    }
}

impl Render for TextView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        let s = cx.global::<LookSettings>();
        let (numbers, wrap) = (s.look_text_line_numbers, s.look_text_wrap);
        let font_size = s.look_text_font_size.clamp(6.0, 72.0);
        let font: SharedString = if s.look_text_font.trim().is_empty() { "Cascadia Mono".into() } else { s.look_text_font.clone().into() };
        // (the built-in Inal Sans is in the font list of Settings: it is loaded where it is asked for)
        crate::ui_font::prepare(&font, cx);
        let Some(file) = self.file.clone() else {
            return div().size_full().p_4().text_color(p.danger).child(self.error.clone().unwrap_or_default()).into_any_element();
        };
        let digits = (file.line_count().max(1) as f64).log10().floor() as usize + 1;
        let gutter = px(font_size * 0.62 * digits.max(3) as f32 + 16.0);
        let spans = self.spans.clone();
        let (text_c, num_c, link_c) = (p.text, p.text_tertiary, p.accent);
        // horizontal range without wrapping: the longest line seen × a monospace advance
        let char_w = font_size * 0.6;
        let total_w = self.cols.get() as f32 * char_w + f32::from(gutter) + 32.0;
        let view_w = self.view_w.get();
        let max_off = if wrap { 0.0 } else { (total_w - view_w).max(0.0) };
        self.hoff = self.hoff.clamp(0.0, max_off);
        let hoff = self.hoff;
        let cols = self.cols.clone();
        let vw = self.view_w.clone();
        let family = font.clone();
        let (this, sel, sel_bg) = (cx.entity().downgrade(), self.sel, p.selection);
        div()
            .size_full()
            .relative()
            .bg(p.content_bg)
            // Shift+wheel or a sideways swipe scrolls long lines (vertical scrolling is the list's)
            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                if wrap {
                    return;
                }
                let d = ev.delta.pixel_delta(px(font_size * 1.45));
                let sideways = if ev.modifiers.shift { f32::from(d.y) } else { f32::from(d.x) };
                // (the wheel held and moved down says a trace of sideways, see `rf_ui::wheel_pan`)
                if sideways.abs() > 0.01 {
                    this.hoff = (this.hoff - sideways).clamp(0.0, max_off);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .child(canvas(move |b, _, _| vw.set(f32::from(b.size.width)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .font_family(font)
            .text_size(px(font_size))
            .line_height(px(font_size * 1.45))
            .child(
                list(self.list.clone(), move |i, window, _cx| {
                    let mut line = file.line(i).unwrap_or_default();
                    let shortened = line.len() > LINE_MAX_CHARS;
                    if shortened {
                        let mut cut = LINE_MAX_CHARS;
                        while !line.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        line.truncate(cut);
                        line.push('…');
                    }
                    let raw: Vec<(Range<usize>, u32)> = spans.read().as_ref().and_then(|s| s.get(i)).cloned().unwrap_or_default();
                    let (line, raw) = expand_tabs(&line, &raw);
                    let mut found = links(&line);
                    if shortened {
                        whole_links(&line, &mut found);
                    }
                    // (a colour of the highlighter under a link gives way to the link's: the highlights must not overlap)
                    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = raw
                        .into_iter()
                        .filter(|(r, _)| r.end <= line.len() && line.is_char_boundary(r.start) && line.is_char_boundary(r.end))
                        .filter(|(r, _)| !found.iter().any(|l| r.start < l.end && l.start < r.end))
                        .map(|(r, c)| (r, HighlightStyle { color: Some(rgb(c).into()), ..Default::default() }))
                        .collect();
                    let underline = UnderlineStyle { thickness: px(1.), color: Some(link_c), wavy: false };
                    highlights.extend(found.iter().map(|r| (r.clone(), HighlightStyle { color: Some(link_c), underline: Some(underline), ..Default::default() })));
                    highlights.sort_by_key(|(r, _)| r.start);
                    let sel_range = sel.and_then(|s| s.on_line(i, line.len())).filter(|r| line.is_char_boundary(r.start) && line.is_char_boundary(r.end));
                    if let Some(r) = sel_range.clone() {
                        highlights = text_select::with_selection(highlights, r, sel_bg);
                    }
                    if !wrap {
                        remember_width(&cols, &line);
                    }
                    let targets: Vec<String> = found.iter().map(|r| link_target(&line[r.clone()])).collect();
                    // A line that starts in Hebrew, Arabic or Persian is laid out right to left and stands at the right edge
                    // (the first strong letter decides, as in Unicode's rule for a paragraph). Wrapped, it is cut into rows here
                    // in reading order: the toolkit wraps by the drawn order, which would put the end of the sentence first.
                    let rtl = crate::rtl::first_strong_is_rtl(&line);
                    let drawn = SharedString::from(line);
                    let line: &str = drawn.as_ref();
                    // (a left-to-right line is one text with one layout for the mouse; a right-to-left one has a layout per row)
                    let mut layout = None;
                    let text = if !rtl {
                        let styled = StyledText::new(drawn.clone()).with_highlights(highlights);
                        layout = Some(styled.layout().clone());
                        line_text(("look-text-line", i).into(), styled, found, targets)
                    } else {
                        let room = view_w - 16.0 - if numbers { f32::from(gutter) } else { 0.0 } - font_size;
                        let rows = if wrap && room > font_size * 4.0 {
                            let mut wrapper = window.text_system().line_wrapper(gpui::font(family.clone()), px(font_size));
                            let ends: Vec<usize> = wrapper.wrap_line(&[LineFragment::text(&line)], px(room), IndentAdjustment::NoIndent).map(|b| b.ix).collect();
                            rows_between(&line, &ends)
                        } else {
                            vec![0..line.len()]
                        };
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .children(rows.into_iter().enumerate().map(|(r, row)| {
                                let (piece, mut row_highlights, row_links) = rtl_row(&line, row.clone(), &highlights, &found);
                                // (a link keeps its colour but not its underline: the toolkit draws an underline by walking the glyphs
                                // left to right, and inside a right-to-left line it came out as a dot beside the link)
                                // (the selection's background too, for the same reason: it is painted below from the glyphs' places)
                                row_highlights.iter_mut().for_each(|(_, h)| {
                                    h.underline = None;
                                    h.background_color = None;
                                });
                                let row_sel = sel_range.clone().map(|s| s.start.max(row.start)..s.end.min(row.end)).filter(|s| s.start < s.end);
                                let row_targets = row_links.iter().map(|(k, _)| targets[*k].clone()).collect();
                                let row_links = row_links.into_iter().map(|(_, l)| l).collect();
                                let styled = StyledText::new(piece).with_highlights(row_highlights);
                                let row_layout = styled.layout().clone();
                                let text = line_text(("look-text-line", i).into(), styled, row_links, row_targets);
                                // a place in the row's text (after its RLE) back to a place in the line
                                let at_row = {
                                    let (row, len) = (row.clone(), line.len());
                                    let piece_text: SharedString = format!("{RLE}{}{PDF}", &line[row.clone()]).into();
                                    move |layout: &TextLayout, at: Point<Pixels>| {
                                        let k = rtl_index_at(layout, at.x - row_offset(layout), |k| k >= RLE.len() && piece_text.is_char_boundary(k)).saturating_sub(RLE.len());
                                        let off = (row.start + k).min(row.end);
                                        if off >= len { text_select::END } else { off }
                                    }
                                };
                                // (unwrapped, a long line runs out at the left: scrolling sideways brings in its end from there)
                                div()
                                    .id(r)
                                    .w_full()
                                    .text_right()
                                    .whitespace_nowrap()
                                    .when(!wrap, |d| d.ml(px(hoff)).mr(px(-hoff)))
                                    .on_mouse_down(MouseButton::Left, {
                                        let (this, layout, drawn, at_row) = (this.clone(), row_layout.clone(), drawn.clone(), at_row.clone());
                                        move |ev: &MouseDownEvent, _, cx| {
                                            let pos = Pos { line: i, off: at_row(&layout, ev.position) };
                                            let _ = this.update(cx, |v, cx| v.press(pos, &drawn, ev.click_count, ev.modifiers.shift, cx));
                                            cx.stop_propagation();
                                        }
                                    })
                                    .on_mouse_move({
                                        let (this, layout) = (this.clone(), row_layout.clone());
                                        move |ev: &MouseMoveEvent, _, cx| {
                                            let pos = Pos { line: i, off: at_row(&layout, ev.position) };
                                            let _ = this.update(cx, |v, cx| v.drag_to(pos, ev.pressed_button == Some(MouseButton::Left), cx));
                                        }
                                    })
                                    .when_some(row_sel, |d, s| {
                                        let (layout, piece_start, font_w) = (row_layout.clone(), row.start, font_size * 0.6);
                                        let chars: Vec<usize> = line[s.clone()].char_indices().map(|(k, _)| s.start + k).collect();
                                        d.relative().child(
                                            canvas(|_, _, _| {}, move |_, _, window, _| {
                                                // the selected letters' places: a right-to-left run puts them right to left, so take the span of them all
                                                let shift = row_offset(&layout);
                                                let xs: Vec<Pixels> = chars.iter().filter_map(|&k| layout.position_for_index(k - piece_start + RLE.len()).map(|p| p.x + shift)).collect();
                                                let (Some(&lo), Some(&hi)) = (xs.iter().min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)), xs.iter().max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))) else { return };
                                                let top = layout.bounds().origin.y;
                                                window.paint_quad(fill(Bounds::new(point(lo, top), size(hi - lo + px(font_w), layout.line_height())), sel_bg));
                                            })
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .size_full(),
                                        )
                                    })
                                    .child(text)
                            }))
                            .into_any_element()
                    };
                    h_flex()
                        .w_full()
                        .items_start()
                        .px_2()
                        .cursor_text()
                        .when_some(layout, |d, layout| {
                            d.on_mouse_down(MouseButton::Left, {
                                let (this, layout, drawn) = (this.clone(), layout.clone(), drawn.clone());
                                move |ev: &MouseDownEvent, _, cx| {
                                    let pos = Pos { line: i, off: offset_at(&layout, ev.position, drawn.len()) };
                                    let _ = this.update(cx, |v, cx| v.press(pos, &drawn, ev.click_count, ev.modifiers.shift, cx));
                                    // a press on the text selects: it does not also drag the file out of the window, as a press elsewhere does
                                    cx.stop_propagation();
                                }
                            })
                            .on_mouse_move({
                                let (this, len) = (this.clone(), drawn.len());
                                move |ev: &MouseMoveEvent, _, cx| {
                                    let pos = Pos { line: i, off: offset_at(&layout, ev.position, len) };
                                    let _ = this.update(cx, |v, cx| v.drag_to(pos, ev.pressed_button == Some(MouseButton::Left), cx));
                                }
                            })
                        })
                        .on_mouse_up(MouseButton::Left, {
                            let this = this.clone();
                            move |_, _, cx| {
                                let _ = this.update(cx, |v, _| v.dragging = false);
                            }
                        })
                        .when(numbers, |d| {
                            d.child(div().w(gutter).flex_shrink_0().pr_3().text_right().text_color(num_c).child((i + 1).to_string()))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(text_c)
                                .map(|d| if rtl { d.overflow_hidden().child(text) } else if wrap { d.whitespace_normal().child(text) } else { d.overflow_hidden().child(div().whitespace_nowrap().ml(px(-hoff)).child(text)) }),
                        )
                        .into_any_element()
                })
                .size_full(),
            )
            // a thin horizontal bar: where the view is along the longest line
            .when(!wrap && max_off > 0.0 && view_w > 0.0, |d| {
                let thumb = (view_w * view_w / total_w).max(24.0);
                let left = (view_w - thumb) * (hoff / max_off);
                d.child(div().absolute().bottom(px(2.)).left(px(left)).w(px(thumb)).h(px(4.)).rounded_full().bg(num_c).opacity(0.7))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{PDF, RLE, expand_tabs, link_target, links, rows_between, rtl_row};
    use gpui::HighlightStyle;

    #[test]
    fn web_links_are_found_without_the_punctuation_around_them() {
        // (a link cut off by the "…" of a shortened line is none, issue 9438; one before it stays)
        let shortened = "see https://a.b/c and https://x.y/lo…";
        let mut found = links(shortened);
        super::whole_links(shortened, &mut found);
        assert_eq!(found.into_iter().map(|r| &shortened[r]).collect::<Vec<_>>(), ["https://a.b/c"]);
        let pick = |l: &str| links(l).into_iter().map(|r| l[r].to_string()).collect::<Vec<_>>();
        assert_eq!(pick("see https://example.com/a?b=1."), ["https://example.com/a?b=1"]);
        assert_eq!(pick("see http://[::1]."), ["http://[::1]"]);
        assert_eq!(pick("[https://[2001:db8::1]] and [https://example.com]"), ["https://[2001:db8::1]", "https://example.com"]);
        assert_eq!(pick("(docs at http://x.org/wiki/Foo_(bar)) and www.rust-lang.org, ok"), ["http://x.org/wiki/Foo_(bar)", "www.rust-lang.org"]);
        assert_eq!(pick("<a href=\"https://e.com/x\">"), ["https://e.com/x"]);
        assert_eq!(pick("HTTPS://UPPER.CASE/Path"), ["HTTPS://UPPER.CASE/Path"]);
        assert!(pick("file:///C:/Windows/notepad.exe awww.x https:// ftp://a.b").is_empty());
        assert_eq!(pick("ğüş https://ü.example/ş — next"), ["https://ü.example/ş"]);
        assert_eq!(link_target("www.a.b"), "https://www.a.b");
        assert_eq!(link_target("http://a.b"), "http://a.b");
    }

    #[test]
    fn a_shorter_multibyte_line_keeps_the_longest_line_in_reach() {
        let cols = std::cell::Cell::new(0);
        super::remember_width(&cols, &"a".repeat(160));
        super::remember_width(&cols, &"é".repeat(90));
        assert_eq!(cols.get(), 160);
        super::remember_width(&cols, &"é".repeat(210));
        assert_eq!(cols.get(), 210);
    }

    #[test]
    fn spans_follow_expanded_tabs() {
        // "\tx = 1": "x" 1..2 (sekmeden sonra), "1" 5..6
        let (line, spans) = expand_tabs("\tx = 1", &[(1..2, 0xff0000), (5..6, 0x00ff00)]);
        assert_eq!(line, "    x = 1");
        assert_eq!(spans, vec![(4..5, 0xff0000), (8..9, 0x00ff00)]);
        assert_eq!(&line[spans[0].0.clone()], "x");
        assert_eq!(&line[spans[1].0.clone()], "1");
    }

    #[test]
    fn a_wrapped_right_to_left_line_keeps_its_reading_order() {
        let line = "שלום עולם ומה שלומך";
        // the wrapper starts rows after "שלום " and after "עולם "
        let a = "שלום ".len();
        let b = a + "עולם ".len();
        let rows = rows_between(line, &[a, b]);
        assert_eq!(rows.iter().map(|r| &line[r.clone()]).collect::<Vec<_>>(), ["שלום", "עולם", "ומה שלומך"]);
        assert_eq!(rows_between(line, &[]), vec![0..line.len()]);
        assert_eq!(rows_between("", &[]), vec![0..0]);
    }

    #[test]
    fn highlights_and_links_follow_a_row_into_its_embedding() {
        let line = "ראו https://a.b/c כאן";
        let link = line.find("https").unwrap()..line.find(" כאן").unwrap();
        let h = HighlightStyle::default();
        // a row that ends inside the link: the link is cut there, and keeps its number
        let row = 0..link.start + "https://".len();
        let (text, highlights, links) = rtl_row(line, row.clone(), &[(link.clone(), h)], &[link.clone()]);
        assert!(text.starts_with(RLE) && text.ends_with(PDF));
        assert_eq!(&text[RLE.len()..text.len() - PDF.len()], &line[row]);
        let (k, piece) = links[0].clone();
        assert_eq!((k, &text[piece.clone()]), (0, "https://"));
        assert_eq!(highlights[0].0, piece);
        // a row without the link has none
        let rest = line.find(" כאן").unwrap() + 1..line.len();
        let (text, highlights, links) = rtl_row(line, rest, &[(link.clone(), h)], &[link]);
        assert_eq!(&text[RLE.len()..text.len() - PDF.len()], "כאן");
        assert!(highlights.is_empty() && links.is_empty());
    }
}
