//! Read-only documents. Wrap in reading order, then use the shaped rows
//! for drawing, selection and link hits. Direction marks added for layout
//! never enter the source text.

use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use markdown::mdast as md;
use gpui::*;
use crate::selection::{self, Registration, Selection, TextBlock};
use crate::FluentBuilder as _;
use crate::tokens::{self, document, radius, space, typography};

use unicode_bidi::{BidiClass, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

/// Right-to-left embedding (RLE) and its end (PDF): the text between them is laid out right to left. Not the isolate pair: the
/// text layout leaves the base direction left to right with that (see the text viewer).
const RLE: &str = "\u{202B}";
const PDF: &str = "\u{202C}";
/// Nested unordered lists use a different marker at each depth.
const BULLETS: [&str; 5] = ["•", "◦", "▪", "‣", "⁃"];

/// How a piece of text is marked in the Markdown source.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Marks {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    /// The number of the link (in [`Rich::links`]) the piece belongs to.
    link: Option<usize>,
}

/// The text of a paragraph or heading with its marks: `spans` cover `text` from start to end, in order; a hard line break is a
/// `\n` in `text`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Rich {
    text: String,
    spans: Vec<(Range<usize>, Marks)>,
    links: Vec<Link>,
    direction: Option<bool>,
    /// Stable within one document, including its table cells.
    at: usize,
}

impl Rich {
    pub fn literal(&self) -> &str { &self.text }

    fn push(&mut self, s: &str, marks: Marks) {
        if s.is_empty() {
            return;
        }
        if self.direction.is_none() {
            self.direction = s.chars().find_map(char_rtl_strong);
        }
        let start = self.text.len();
        self.text.push_str(s);
        match self.spans.last_mut() {
            Some((r, m)) if *m == marks && r.end == start => r.end = self.text.len(),
            _ => self.spans.push((start..self.text.len(), marks)),
        }
    }

    fn spans_in(&self, range: &Range<usize>) -> &[(Range<usize>, Marks)] {
        if range.is_empty() { return &[]; }
        let first = self.spans.partition_point(|(r, _)| r.end <= range.start);
        let rest = &self.spans[first..];
        &rest[..rest.partition_point(|(r, _)| r.start < range.end)]
    }

    fn is_rtl(&self) -> bool {
        self.direction == Some(true)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Link {
    Url(SharedString),
    Paragraph(usize),
}

type OpenLink = fn(&str, &mut Window, &mut App);
/// The text of a `<sup>` or `<sub>` (the tag's name comes first) as it is shown.
type Raise = fn(&str, &str) -> String;
pub const DOCUMENT: &str = "rf-markdown";

/// The file reader builds this once off the window thread. A resize, a theme
/// change and the three preview layouts all share the same parsed document.
#[derive(Clone)]
pub struct Markdown {
    footnotes: bool,
    blocks: Arc<[Block]>,
    open: OpenLink,
}

impl Markdown {
    pub fn parse(source: &str, open: OpenLink, raise: Raise) -> Self {
        // A file can trigger markdown-rs #275. Keep the literal source
        // readable when the parser fails, including on unwinding builds.
        let parsed = std::panic::catch_unwind(|| markdown::to_mdast(source, &markdown::ParseOptions::gfm()));
        let mut parser = Parser { raise: Some(raise), ..Default::default() };
        let blocks = match &parsed {
            Ok(Ok(md::Node::Root(root))) => {
                parser.definitions(&root.children);
                parser.document(&root.children)
            }
            _ => {
                let mut text = Rich::default();
                text.push(source, Marks::default());
                vec![Block::Para(Flow::Text(Arc::new(text)))]
            }
        };
        Self { blocks: blocks.into(), open, footnotes: !parser.notes.is_empty() }
    }

    /// Use the pane's own scroll area. Only a document with internal jumps
    /// needs to control the offset itself.
    pub fn in_pane(&self, pane: Stateful<Div>, window: &mut Window) -> Stateful<Div> {
        let scroll = self.footnotes.then(|| window.with_global_id("rf-notes".into(), |id, window| {
            window.with_element_state_mut::<ScrollHandle, _>(id, |slot, _| slot.get_or_insert_default().clone())
        }));
        pane.when_some(scroll.as_ref(), |pane, handle| pane.track_scroll(handle))
            .child(Page { doc: self.clone(), scroll })
    }
}

#[derive(IntoElement)]
struct Page {
    doc: Markdown,
    scroll: Option<ScrollHandle>,
}

impl RenderOnce for Page {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.doc.blocks.len() > LONG {
            return LongPage(self).into_any_element();
        }
        let colors = Colors::of(window, cx);
        div().id(DOCUMENT).w_full().min_w_0().flex().flex_col().gap(space::MD)
            .children(self.doc.blocks.iter().map(|b| render_block(b, colors, None, &self, window, cx)))
            .into_any_element()
    }
}

/// A document of more blocks than this is a [`LongPage`].
const LONG: usize = 100;

/// A long document builds and lays out only the blocks in sight (issue 3548: 48 KB of short paragraphs, list items and table rows
/// are thousands of elements, and every frame of a scroll built them all again). Every block is laid out once for its height, and
/// again when the width or the text style changes; from then on a block out of sight is only its height and its text's place in
/// the selection.
struct LongPage(Page);

#[derive(Default)]
struct Kept {
    /// What the heights hold for.
    made_for: Option<(Arc<[Block]>, Pixels, TextStyle, Pixels)>,
    blocks: Vec<KeptBlock>,
    height: Option<Pixels>,
}

struct KeptBlock {
    height: Pixels,
    origin: Point<Pixels>,
    texts: Vec<selection::Block>,
    /// A picture gets its height when it is loaded, so its block is always laid out: the page would jump when it came into sight.
    pictures: bool,
}

impl Kept {
    fn holds_for(&self, blocks: &Arc<[Block]>, width: Pixels, style: &TextStyle, rem: Pixels) -> bool {
        self.made_for.as_ref().is_some_and(|(b, w, s, r)| Arc::ptr_eq(b, blocks) && *w == width && s == style && *r == rem)
    }
}

/// Whether something from `top`, `height` high, shows between the edges of `clip`.
fn in_sight(top: Pixels, height: Pixels, clip: &Bounds<Pixels>) -> bool {
    top < clip.bottom() && top + height > clip.top()
}

impl Element for LongPage {
    type RequestLayoutState = Rc<RefCell<Kept>>;
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> { Some(DOCUMENT.into()) }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, Rc<RefCell<Kept>>) {
        let kept = window.with_element_state_mut(id.unwrap(), |slot: &mut Option<Rc<RefCell<Kept>>>, _| slot.get_or_insert_default().clone());
        // (the first frame has only a guess, one row for each block; `prepaint` measures and asks for the next one)
        let height = kept.borrow().height.unwrap_or_else(|| window.line_height() * self.0.doc.blocks.len() as f32);
        let mut style = Style::default();
        style.size = size(relative(1.).into(), height.into());
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), kept)
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, kept: &mut Rc<RefCell<Kept>>, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
        let page = &self.0;
        let kept = &mut *kept.borrow_mut();
        let (style, rem, width) = (window.text_style(), window.rem_size(), bounds.size.width);
        if !kept.holds_for(&page.doc.blocks, width, &style, rem) {
            kept.blocks.clear();
            kept.made_for = Some((page.doc.blocks.clone(), width, style, rem));
        }
        let colors = Colors::of(window, cx);
        let gap = space::MD.to_pixels(rem);
        let mask = window.content_mask();
        let selection = Selection::for_window(window, cx);
        let mut shown = Vec::new();
        let mut origin = bounds.origin;
        for (i, block) in page.doc.blocks.iter().enumerate() {
            let height = match kept.blocks.get(i) {
                Some(k) if !k.pictures && !in_sight(origin.y, k.height, &mask.bounds) => {
                    let from = selection.len();
                    selection.keep(&k.texts, origin - k.origin, &mask);
                    // (a screen reader gets the whole document)
                    if window.is_a11y_active() { selection.read_out(from, window, cx); }
                    k.height
                }
                _ => {
                    let mut element = render_block(block, colors, None, page, window, cx);
                    let height = element.layout_as_root(size(AvailableSpace::Definite(width), AvailableSpace::MinContent), window, cx).height;
                    let before = selection.len();
                    element.prepaint_at(origin, window, cx);
                    let block = KeptBlock { height, origin, texts: selection.since(before), pictures: block.has_picture() };
                    match kept.blocks.get_mut(i) {
                        Some(k) => *k = block,
                        None => kept.blocks.push(block),
                    }
                    if in_sight(origin.y, height, &mask.bounds) { shown.push(element); }
                    height
                }
            };
            origin.y += height + gap;
        }
        let height = (origin.y - gap - bounds.top()).max(px(0.));
        if kept.height.replace(height) != Some(height) {
            // the pane's scroll range follows
            window.on_next_frame(|window, _| window.refresh());
        }
        shown
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut Rc<RefCell<Kept>>, shown: &mut Vec<AnyElement>, window: &mut Window, cx: &mut App) {
        for element in shown { element.paint(window, cx); }
    }
}

enum Block {
    Para(Flow),
    Heading { level: u8, text: Flow, first: bool },
    List { rtl: bool, items: Vec<Item> },
    Quote(Vec<Block>),
    Table(Table),
    Code { text: Arc<Rich>, lang: Option<SharedString> },
    Rule,
}

impl Block {
    fn has_picture(&self) -> bool {
        let flow = |f: &Flow| matches!(f, Flow::Mixed(parts) if parts.iter().any(|p| matches!(p, Piece::Image(_))));
        match self {
            Self::Para(f) | Self::Heading { text: f, .. } => flow(f),
            Self::List { items, .. } => items.iter().any(|i| i.blocks.iter().any(Self::has_picture)),
            Self::Quote(blocks) => blocks.iter().any(Self::has_picture),
            Self::Table(t) => t.rows.iter().flatten().any(flow),
            Self::Code { .. } | Self::Rule => false,
        }
    }
}

struct Item {
    checked: Option<bool>,
    marker: SharedString,
    blocks: Vec<Block>,
}

struct Table {
    rows: Vec<Vec<Flow>>,
    weights: Vec<f32>,
    align: Vec<md::AlignKind>,
    rtl: bool,
}

// Only a paragraph containing pictures needs a separate inline layout.
enum Flow {
    Text(Arc<Rich>),
    Mixed(Vec<Piece>),
}

enum Piece {
    Text(Arc<Rich>),
    Image(Arc<Picture>),
}

struct Picture {
    at: usize,
    alt: SharedString,
    link: Option<SharedString>,
    source: PictureSource,
}

// Keep the parsed document Send. GPUI's more general ImageSource can also
// hold a closure that belongs to the window thread.
enum PictureSource {
    Uri(SharedUri),
    Embedded(Arc<Image>),
}

impl PictureSource {
    fn new(url: &str) -> Self {
        if let Ok(data) = data_url::DataUrl::process(url) {
            let mime = data.mime_type();
            let kind = format!("{}/{}", mime.type_, mime.subtype);
            if let Some(format) = ImageFormat::from_mime_type(&kind)
                && let Ok((bytes, _)) = data.decode_to_vec() {
                return Self::Embedded(Arc::new(Image::from_bytes(format, bytes)));
            }
        }
        // A filename in an untrusted document must never become a local path.
        Self::Uri(url.into())
    }
}

impl Flow {
    fn direction(&self) -> Option<bool> {
        match self {
            Self::Text(r) => r.direction,
            Self::Mixed(parts) => parts.iter().find_map(|p| match p {
                Piece::Text(r) => r.direction,
                Piece::Image(i) => i.alt.chars().find_map(char_rtl_strong),
            }),
        }
    }

    fn width_hint(&self) -> usize {
        match self {
            Self::Text(r) => r.text.chars().take(60).count(),
            Self::Mixed(parts) => parts.iter().map(|p| match p {
                Piece::Text(r) => r.text.chars().take(60).count(),
                Piece::Image(_) => 12,
            }).sum::<usize>().min(60),
        }
    }
}

struct Note<'a> {
    at: usize,
    definition: &'a md::FootnoteDefinition,
    from: Vec<usize>,
}

#[derive(Default)]
struct Parser<'a> {
    notes: Vec<Note<'a>>,
    numbers: std::collections::HashMap<&'a str, usize>,
    references: std::collections::HashMap<&'a str, &'a str>,
    raise: Option<Raise>,
    next: usize,
}

impl<'a> Parser<'a> {
    fn definitions(&mut self, nodes: &'a [md::Node]) {
        for node in nodes {
            if let md::Node::Definition(d) = node {
                self.references.entry(&d.identifier).or_insert(&d.url);
            } else if let md::Node::FootnoteDefinition(f) = node {
                let at = self.id();
                self.numbers.insert(&f.identifier, self.notes.len());
                self.notes.push(Note { at, definition: f, from: Vec::new() });
                self.definitions(&f.children);
            } else if let Some(children) = node.children() {
                self.definitions(children);
            }
        }
    }

    // Split paragraphs and synthetic labels can share a source offset.
    // Give every selectable leaf a distinct, stable ID.
    fn id(&mut self) -> usize {
        self.next += 1;
        self.next
    }

    fn document(&mut self, nodes: &[md::Node]) -> Vec<Block> {
        let mut blocks = self.blocks(nodes, 0);
        if self.notes.is_empty() { return blocks; }
        // Notes can themselves refer to earlier notes. Collect all the
        // references before attaching the return links.
        let mut bodies = Vec::with_capacity(self.notes.len());
        for i in 0..self.notes.len() {
            let definition = self.notes[i].definition;
            bodies.push(self.blocks(&definition.children, 0));
        }
        blocks.push(Block::Rule);
        for (i, (note, body)) in self.notes.iter().zip(bodies).enumerate() {
            let mut label = Rich { at: note.at, ..Default::default() };
            label.push(&format!("[{}]", i + 1), Marks { bold: true, ..Default::default() });
            for &from in &note.from {
                let link = Some(label.links.len());
                label.links.push(Link::Paragraph(from));
                label.push(" ↩", Marks { link, ..Default::default() });
            }
            blocks.push(Block::Para(Flow::Text(Arc::new(label))));
            blocks.extend(body);
        }
        blocks
    }

    fn blocks(&mut self, nodes: &[md::Node], depth: usize) -> Vec<Block> {
        let mut blocks = Vec::with_capacity(nodes.len());
        for node in nodes {
            let block = match node {
                md::Node::Paragraph(p) => Block::Para(self.flow(&p.children)),
                md::Node::Heading(h) => Block::Heading {
                    text: self.flow(&h.children), level: h.depth, first: blocks.is_empty(),
                },
                md::Node::Blockquote(q) => Block::Quote(self.blocks(&q.children, depth)),
                md::Node::ThematicBreak(_) => Block::Rule,
                md::Node::List(l) => {
                    let mut items = Vec::with_capacity(l.children.len());
                    let mut rtl = false;
                    for child in &l.children {
                        let md::Node::ListItem(item) = child else { continue };
                        let blocks = self.blocks(&item.children, depth + 1);
                        if items.is_empty() {
                            rtl = match blocks.first() {
                                Some(Block::Para(p) | Block::Heading { text: p, .. }) => p.direction() == Some(true),
                                Some(Block::List { rtl, .. }) => *rtl,
                                _ => false,
                            };
                        }
                        let marker = marker(l, items.len(), item.checked, depth, rtl);
                        items.push(Item { marker, checked: item.checked, blocks });
                    }
                    Block::List { rtl, items }
                }
                md::Node::Table(t) => {
                    let mut rows = Vec::with_capacity(t.children.len());
                    let mut weights = Vec::<f32>::new();
                    let mut direction = None;
                    for row in &t.children {
                        let md::Node::TableRow(row) = row else { continue };
                        let mut cells = Vec::with_capacity(row.children.len());
                        for cell in &row.children {
                            let md::Node::TableCell(cell) = cell else { continue };
                            let flow = self.flow(&cell.children);
                            direction = direction.or_else(|| flow.direction());
                            let c = cells.len();
                            if c == weights.len() { weights.push(0.); }
                            weights[c] = weights[c].max(flow.width_hint() as f32 + 4.);
                            cells.push(flow);
                        }
                        rows.push(cells);
                    }
                    Block::Table(Table { rows, weights, align: t.align.clone(), rtl: direction.unwrap_or(false) })
                }
                md::Node::Code(c) => {
                    let mut rich = Rich { at: self.id(), ..Default::default() };
                    rich.push(&c.value.replace('\t', "    "), Marks::default());
                    let lang = c.lang.as_deref().filter(|s| !s.is_empty()).map(SharedString::from);
                    Block::Code { text: Arc::new(rich), lang }
                }
                md::Node::Html(h) => {
                    let mut rich = Rich { at: self.id(), ..Default::default() };
                    rich.push(&h.value, Marks::default());
                    Block::Para(Flow::Text(Arc::new(rich)))
                }
                _ => continue,
            };
            blocks.push(block);
        }
        blocks
    }

    fn flow(&mut self, nodes: &[md::Node]) -> Flow {
        let mut rich = Rich { at: self.id(), ..Default::default() };
        let mut parts = Vec::new();
        self.walk(nodes, Marks::default(), &mut rich, &mut parts);
        let end = rich.text.trim_end().len();
        rich.text.truncate(end);
        rich.spans.retain_mut(|(range, _)| {
            range.end = range.end.min(end);
            range.start < range.end
        });
        if parts.is_empty() { return Flow::Text(Arc::new(rich)); }
        if !rich.text.is_empty() { parts.push(Piece::Text(Arc::new(rich))); }
        Flow::Mixed(parts)
    }

    fn walk(&mut self, nodes: &[md::Node], marks: Marks, rich: &mut Rich, parts: &mut Vec<Piece>) {
        let mut marks = marks;
        // the `<sup>` or `<sub>` that is open
        let mut level = None;
        for node in nodes {
            let at = rich.at;
            let mut next = marks;
            match node {
                md::Node::Text(t) => {
                    // (without it `10<sup>2</sup>` reads 102)
                    let raised = level.zip(self.raise).map(|(tag, raise)| raise(tag, &t.value));
                    let text = raised.as_ref().unwrap_or(&t.value);
                    if text.contains(['\r', '\n']) {
                        rich.push(&text.replace("\r\n", " ").replace(['\r', '\n'], " "), marks);
                    } else {
                        rich.push(text, marks);
                    }
                }
                md::Node::Strong(_) => next.bold = true,
                md::Node::Emphasis(_) => next.italic = true,
                md::Node::Delete(_) => next.strike = true,
                md::Node::InlineCode(c) => rich.push(&c.value, Marks { code: true, ..marks }),
                md::Node::Link(l) => {
                    next.link = Some(rich.links.len());
                    rich.links.push(Link::Url(l.url.as_str().into()));
                }
                md::Node::LinkReference(l) => if let Some(url) = self.references.get(l.identifier.as_str()) {
                    next.link = Some(rich.links.len());
                    rich.links.push(Link::Url((*url).into()));
                },
                md::Node::Image(i) => self.image(&i.alt, &i.url, marks, rich, parts),
                md::Node::ImageReference(i) => {
                    if let Some(&url) = self.references.get(i.identifier.as_str()) {
                        self.image(&i.alt, url, marks, rich, parts);
                    } else { rich.push(&i.alt, marks); }
                }
                md::Node::Break(_) => rich.push("\n", marks),
                md::Node::FootnoteReference(f) => {
                    if let Some(&i) = self.numbers.get(f.identifier.as_str()) {
                        let note = &mut self.notes[i];
                        note.from.push(rich.at);
                        let link = Some(rich.links.len());
                        rich.links.push(Link::Paragraph(note.at));
                        rich.push(&format!("[{}]", i + 1), Marks { link, ..marks });
                    } else {
                        rich.push(&format!("[^{}]", f.identifier), marks);
                    }
                }
                md::Node::Html(h) if matches!(h.value.to_ascii_lowercase().as_str(), "<br>" | "<br/>" | "<br />") => rich.push("\n", marks),
                md::Node::Html(h) => {
                    let tag = h.value.to_ascii_lowercase();
                    let name = tag.trim_matches(['<', '>']).split_ascii_whitespace().next();
                    match name {
                        Some("sup") => level = Some("sup"),
                        Some("sub") => level = Some("sub"),
                        Some("/sup" | "/sub") => level = None,
                        _ => {}
                    }
                }
                _ => {}
            }
            if let Some(children) = node.children() {
                self.walk(children, next, rich, parts);
            }
            // A picture splits the run even inside nested emphasis. The
            // continued link is always first in the new run.
            if marks.link.is_some() && rich.at != at { marks.link = Some(0); }
        }
    }

    fn image(&mut self, alt: &str, url: &str, marks: Marks, rich: &mut Rich, parts: &mut Vec<Piece>) {
        let link = marks.link.and_then(|i| match &rich.links[i] {
            Link::Url(url) => Some(url.clone()),
            Link::Paragraph(_) => None,
        });
        let picture = Picture {
            at: self.id(), alt: if alt.is_empty() { "\u{fffc}" } else { alt }.into(),
            link, source: PictureSource::new(url),
        };
        let mut tail = Rich { at: self.id(), ..Default::default() };
        // A link can contain both a picture and text on either side.
        if let Some(k) = marks.link {
            tail.links.push(rich.links[k].clone());
        }
        let before = std::mem::replace(rich, tail);
        if !before.text.is_empty() { parts.push(Piece::Text(Arc::new(before))); }
        parts.push(Piece::Image(Arc::new(picture)));
    }
}

fn char_rtl_strong(c: char) -> Option<bool> {
    match bidi_class(c) {
        BidiClass::R | BidiClass::AL => Some(true),
        BidiClass::L => Some(false),
        _ => None,
    }
}

fn marker(list: &md::List, ix: usize, checked: Option<bool>, depth: usize, rtl: bool) -> SharedString {
    if let Some(checked) = checked {
        return if checked { "☑" } else { "☐" }.into();
    }
    if !list.ordered {
        return BULLETS[depth.min(BULLETS.len() - 1)].into();
    }
    let n = list.start.unwrap_or(1).saturating_add(ix as u32);
    let label = if depth == 0 || list.start == Some(0) {
        n.to_string()
    } else {
        let first = if depth == 1 { b'A' } else { b'a' };
        let (mut rest, mut letters) = (n, Vec::new());
        while rest > 0 {
            rest -= 1;
            letters.push((first + (rest % 26) as u8) as char);
            rest /= 26;
        }
        letters.into_iter().rev().collect()
    };
    // (in a right-to-left list laid out right to left: the full stop stands left of the number, as a Hebrew reader expects)
    if rtl { format!("{RLE}{label}.{PDF}").into() } else { format!("{label}.").into() }
}

/// Rich text inherits the window ink, including a preview pane's override.
#[derive(Clone, Copy, PartialEq)]
struct Colors {
    text: Hsla,
    link: Hsla,
    muted: Hsla,
    code_bg: Hsla,
}

impl Colors {
    fn of(window: &Window, cx: &App) -> Self {
        let doc = cx.global::<crate::Theme>().document();
        Colors { text: window.text_style().color, link: doc.ink, muted: doc.muted, code_bg: doc.code }
    }
}

/// Mail is literal text. Keep hard breaks and indentation, starting a new
/// paragraph after a blank line so it can choose its own base direction.
pub fn mail_paragraphs(text: &str) -> Vec<Arc<Rich>> {
    let mut paragraphs = Vec::new();
    let mut rich = Rich::default();
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            if rich.text.ends_with('\n') && !line.trim().is_empty() {
                paragraphs.push(Arc::new(rich));
                rich = Rich { at: i, ..Default::default() };
            } else {
                rich.push("\n", Marks::default());
            }
        }
        rich.push(line, Marks::default());
    }
    paragraphs.push(Arc::new(rich));
    paragraphs
}

pub fn mail_body(paragraphs: &[Arc<Rich>], window: &Window, cx: &App) -> AnyElement {
    let colors = Colors::of(window, cx);
    div().w_full().flex().flex_col()
        .children(paragraphs.iter().map(|p| RichText::new(p.clone(), colors).right(p.is_rtl())))
        .into_any_element()
}

/// Plain text (a text file in the file manager's preview pane), each line in its own direction: a line whose first strong
/// letter is right-to-left stands at the right edge and is cut into rows in reading order, as in DirectLook's text viewer; any
/// other line is drawn as before. A text without right-to-left letters is drawn as one text, as it always was.
pub fn plain_text(text: &SharedString, window: &Window, cx: &App) -> AnyElement {
    if !crate::input::has_rtl(text) {
        return text.clone().into_any_element();
    }
    let colors = Colors::of(window, cx);
    div()
        .w_full()
        .flex()
        .flex_col()
        .children(text.lines().map(|line| {
            if crate::input::first_strong_is_rtl(line) {
                let at = line.as_ptr() as usize - text.as_ptr() as usize;
                // (a tab as four spaces, as in DirectLook's text viewer: inside a right-to-left row a tab's width came out wrong and
                // the row ran past the right edge)
                let trimmed = line.trim_end();
                let line = if trimmed.contains('\t') { trimmed.replace('\t', "    ") } else { trimmed.to_string() };
                let rich = Rich { spans: vec![(0..line.len(), Marks::default())], text: line, direction: Some(true), at, ..Rich::default() };
                RichText::new(Arc::new(rich), colors).into_any_element()
            } else {
                // (an empty line keeps its height)
                div().child(if line.is_empty() { " ".to_string() } else { line.to_string() }).into_any_element()
            }
        }))
        .into_any_element()
}


fn alignment(rtl: bool) -> TextAlign {
    if rtl { TextAlign::Right } else { TextAlign::Left }
}

fn column_alignment(align: Option<&md::AlignKind>, rtl: bool) -> TextAlign {
    match align {
        Some(md::AlignKind::Center) => TextAlign::Center,
        Some(md::AlignKind::Left) => TextAlign::Left,
        Some(md::AlignKind::Right) => TextAlign::Right,
        _ => alignment(rtl),
    }
}

impl Flow {
    fn draw(&self, colors: Colors, align: TextAlign, separator: &'static str, page: &Page) -> AnyElement {
        let text = |rich: &Arc<Rich>, separator, inline| {
            let mut element = RichText::new(rich.clone(), colors);
            element.align = align;
            element.separator = separator;
            if !rich.links.is_empty() {
                element.open = Some(page.doc.open);
                element.scroll = page.scroll.clone();
            }
            element.inline = inline;
            element
        };
        match self {
            Self::Text(r) => text(r, separator, false).into_any_element(),
            Self::Mixed(parts) => div().flex().flex_wrap().items_center().w_full()
                .when(align == TextAlign::Right, |d| d.flex_row_reverse())
                .when(align == TextAlign::Center, |d| d.justify_center())
                .children(parts.iter().enumerate().map(|(i, part)| {
                    let before = if i == 0 { separator } else { "" };
                    match part {
                        Piece::Text(r) => text(r, before, true).into_any_element(),
                        Piece::Image(picture) => PictureElement::new(picture.clone(), before, page.doc.open).into_any_element(),
                    }
                })).into_any_element(),
        }
    }
}

struct PictureHit {
    picture: Arc<Picture>,
    bounds: Bounds<Pixels>,
    separator: &'static str,
}

impl TextBlock for PictureHit {
    fn text(&self) -> &str { &self.picture.alt }
    fn separator(&self) -> &'static str { self.separator }
    fn contains(&self, pos: Point<Pixels>) -> bool { self.bounds.contains(&pos) }
    fn caret(&self, pos: Point<Pixels>) -> usize {
        if pos.y < self.bounds.top() || (pos.y <= self.bounds.bottom() && pos.x < self.bounds.center().x) {
            0
        } else {
            self.text().len()
        }
    }
    fn unit(&self, _: usize, _: usize) -> Range<usize> { 0..self.text().len() }
}

struct PictureElement {
    picture: Arc<Picture>,
    separator: &'static str,
    image: AnyElement,
}

fn opens(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(m) => matches!(m.up.button, MouseButton::Left | MouseButton::Middle)
            && m.up.click_count == 1 && !m.down.modifiers.shift
            && !tokens::selection::dragged(m.up.position - m.down.position),
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(t) => !t.long_press,
    }
}

impl PictureElement {
    fn new(picture: Arc<Picture>, separator: &'static str, open: OpenLink) -> Self {
        let source = match &picture.source {
            PictureSource::Uri(uri) => ImageSource::from(uri.clone()),
            PictureSource::Embedded(image) => ImageSource::from(image.clone()),
        };
        let alt = picture.alt.clone();
        let image = img(source).id("picture").object_fit(ObjectFit::Contain).max_w(relative(1.))
            .with_fallback(move || alt.clone().into_any_element())
            .when_some(picture.link.clone(), |img, url| {
                let click = move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if opens(event) {
                        cx.stop_propagation();
                        open(&url, window, cx);
                    }
                };
                img.cursor_pointer().focusable().tab_stop(true).role(Role::Link)
                    .aria_label(picture.alt.clone()).on_click(click.clone()).on_aux_click(click)
            });
        Self { picture, separator, image: image.into_any_element() }
    }
}

impl Element for PictureElement {
    type RequestLayoutState = ();
    type PrepaintState = Registration;

    fn id(&self) -> Option<ElementId> { Some(("rf-picture", self.picture.at).into()) }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }
    fn a11y_role(&self) -> Option<Role> { self.picture.link.is_none().then_some(Role::Image) }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_label(self.picture.alt.as_str());
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.image.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Registration {
        self.image.prepaint(window, cx);
        let hit = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let block = PictureHit { picture: self.picture.clone(), bounds, separator: self.separator };
        Selection::for_window(window, cx).register_block(id.unwrap(), hit, Rc::new(block))
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), registration: &mut Registration, window: &mut Window, cx: &mut App) {
        self.image.paint(window, cx);
        if registration.range().is_some() {
            window.paint_quad(fill(bounds, cx.global::<crate::Theme>().selection()));
        }
    }
}

fn render_block(block: &Block, colors: Colors, inside: Option<bool>, page: &Page, window: &Window, cx: &App) -> AnyElement {
    let body = window.text_style().font_size.to_pixels(window.rem_size());
    let theme = cx.global::<crate::Theme>();
    let border = theme.document().rule;
    match block {
        Block::Para(r) => r.draw(colors, alignment(inside.unwrap_or_else(|| r.direction() == Some(true))), "\n", page),
        Block::Heading { level, text, first } => {
            let (scale, line_height, gap) = document::heading(*level);
            let size = body * scale;
            let top = if *first { px(0.) } else { (size * gap - space::MD.to_pixels(window.rem_size())).max(px(0.)) };
            div().w_full().pt(top).text_size(size).line_height(relative(line_height))
                .font_weight(typography::TITLE.weight)
                .when(*level >= 6, |d| d.text_color(colors.muted))
                .child(text.draw(colors, alignment(text.direction() == Some(true)), "\n", page))
                .into_any_element()
        }
        Block::Rule => div().w_full().h(tokens::BORDER).bg(border).into_any_element(),
        Block::Quote(children) => div().w_full().flex().flex_col().gap(space::SM)
            .border_l(document::RULE).border_color(border).pl(space::MD).text_color(colors.muted)
            .children(children.iter().map(|b| render_block(b, colors, inside, page, window, cx)))
            .into_any_element(),
        Block::List { rtl, items } => {
            div().w_full().flex().flex_col().gap(body * document::ITEM_GAP)
                .children(items.iter().map(|item| {
                    div().w_full().flex().when(*rtl, |d| d.flex_row_reverse()).items_start()
                        .child(div().flex_none().min_w(body * document::INDENT)
                            .when(*rtl, |d| d.pl(body * document::MARKER_GAP))
                            .when(!*rtl, |d| d.pr(body * document::MARKER_GAP))
                            .text_color(colors.muted).child(item.marker.clone()))
                        .child(div().flex_1().min_w_0().flex().flex_col()
                            .when(item.checked == Some(true), |d| d.text_color(colors.muted))
                            .children(item.blocks.iter().map(|b| render_block(b, colors, Some(*rtl), page, window, cx))))
                })).into_any_element()
        }
        Block::Table(table) => {
            let rtl = table.rtl;
            div().w_full().text_size(body * document::TABLE_SCALE).bg(theme.card)
                .border(tokens::BORDER).border_color(border).rounded(radius::SMALL).overflow_hidden()
                .children(table.rows.iter().enumerate().map(|(r, row)| {
                    div().w_full().flex().when(rtl, |d| d.flex_row_reverse())
                        .when(r + 1 < table.rows.len(), |d| d.border_b(tokens::BORDER)).border_color(border)
                        .when(r == 0, |d| d.bg(colors.code_bg).font_weight(typography::LABEL.weight))
                        .children(table.weights.iter().enumerate().map(|(c, &weight)| {
                            let more = c + 1 < table.weights.len();
                            div().flex_basis(px(0.)).flex_grow(weight).min_w_0().px(space::MD).py(document::CELL_Y)
                                .when(more && rtl, |d| d.border_l(tokens::BORDER))
                                .when(more && !rtl, |d| d.border_r(tokens::BORDER))
                                .border_color(border)
                                .when_some(row.get(c), |d, cell| {
                                    let align = column_alignment(table.align.get(c), rtl);
                                    d.child(cell.draw(colors, align, if c == 0 { "\n" } else { "\t" }, page))
                                })
                        }))
                })).into_any_element()
        }
        Block::Code { text, lang } => {
            let pad_x = space::LG.to_pixels(window.rem_size());
            div()
                .w_full()
                .min_w_0()
                .relative()
                .px(pad_x)
                .pt(document::CODE_Y * if lang.is_some() { 2. } else { 1. })
                .pb(document::CODE_Y)
                .bg(colors.code_bg)
                .border(tokens::BORDER)
                .border_color(theme.document().rule)
                .rounded(radius::SMALL)
                .font_family(crate::theme::mono_font(cx))
                .text_size(typography::CODE)
                .line_height(relative(document::CODE_LINE))
                .child(RichText::new(text.clone(), colors).right(false).embed(false))
                .when_some(lang.clone(), |d, lang| {
                    d.child(
                        div()
                            .absolute()
                            .top(document::CELL_Y)
                            .right(space::MD)
                            .font_family(theme.font_family.clone())
                            .text_size(typography::CODE_LABEL)
                            .line_height(typography::CODE_LABEL_HEIGHT)
                            .text_color(colors.muted)
                            .child(lang),
                    )
                })
                .into_any_element()
        }
    }
}

/// Largest prefix of `ends` (at least 1 grapheme) whose `width(start..end) <= max`,
/// or `Err(w)` when the entire slice fits with width `w`. `hint == 0` means the caller
/// already proved `ends.last()` overflows `max`.
fn fit_graphemes(ends: &[usize], start: usize, max: f32, hint: usize, width: &impl Fn(Range<usize>) -> f32) -> Result<usize, f32> {
    let last = ends.len() - 1;
    let (lo, hi) = if hint == 0 {
        // Gallop from 1 so narrow cells stay O(1) per row while wide rows reach `O(log k)`.
        let (mut lo, mut step) = (0, 1);
        let hi = loop {
            let probe = lo + step;
            if probe >= last { break last; }
            if width(start..ends[probe]) <= max {
                lo = probe;
                step *= 2;
            } else {
                break probe;
            }
        };
        (lo, hi)
    } else {
        let p = hint.min(last);
        let pw = width(start..ends[p]);
        if pw <= max {
            if p == last { return Err(pw); }
            let (mut lo, mut step) = (p, 1);
            let hi = loop {
                let probe = (lo + step).min(last);
                let w = width(start..ends[probe]);
                if w <= max {
                    if probe == last { return Err(w); }
                    lo = probe;
                    step *= 2;
                } else {
                    break probe;
                }
            };
            (lo, hi)
        } else if p <= 1 {
            (0, 1)
        } else {
            let (mut hi, mut step) = (p, 1);
            let lo = loop {
                if step >= hi { break 0; }
                let probe = hi - step;
                if width(start..ends[probe]) <= max { break probe; }
                hi = probe;
                step *= 2;
            };
            (lo, hi)
        }
    };
    Ok(lo + 1 + ends[lo + 1..hi].partition_point(|&e| width(start..e) <= max))
}

/// The rows of `text` for a width of `max`, in reading order: each hard line (`\n`) starts a row, and a row ends after the last
/// word that fits (a word wider than a row is cut between letters). `width` measures a piece of the text. A row leaves out the
/// spaces it ends with, which would stand at its left edge.
fn cut_rows(text: &str, max: f32, width: impl Fn(Range<usize>) -> f32) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let trim = |r: Range<usize>| r.start..r.start + text[r].trim_end().len();
    let mut line_start = 0;
    for line in text.split('\n') {
        let line_end = line_start + line.len();
        // Keep the space after each word for the next width calculation.
        let mut prev_space = false;
        let ends = line.char_indices().filter_map(|(k, c)| {
            let space = c.is_whitespace();
            let boundary = prev_space && !space;
            prev_space = space;
            boundary.then_some(line_start + k)
        });
        let (mut row_start, mut used) = (line_start, 0.0f32);
        let mut start = line_start;
        for end in ends.chain(std::iter::once(line_end)) {
            let word = start..end;
            start = end;
            let bare = trim(word.clone());
            let bare_w = width(bare.clone());
            if used > 0.0 && used + bare_w > max {
                rows.push(trim(row_start..word.start));
                (row_start, used) = (word.start, 0.0);
            }
            if used == 0.0 && bare_w > max {
                // a word wider than the row: as many letters as fit, row after row
                let ends: Vec<usize> = text[bare.clone()]
                    .grapheme_indices(true)
                    .map(|(k, g)| bare.start + k + g.len())
                    .collect();
                let mut piece_start = word.start;
                let mut i = 0;
                let mut hint = 0;
                let mut tail_w = None;
                while i + 1 < ends.len() {
                    match fit_graphemes(&ends[i..], piece_start, max, hint, &width) {
                        Ok(take) => {
                            let cut = ends[i + take - 1];
                            rows.push(piece_start..cut);
                            piece_start = cut;
                            i += take;
                            hint = take;
                        }
                        Err(w) => {
                            tail_w = Some(w);
                            break;
                        }
                    }
                }
                row_start = piece_start;
                used = match tail_w {
                    Some(w) if word == bare => w,
                    _ => width(piece_start..word.end),
                }.max(f32::MIN_POSITIVE);
                continue;
            }
            used += (if word == bare { bare_w } else { width(word) }).max(f32::MIN_POSITIVE);
        }
        rows.push(trim(row_start..line_end));
        line_start = line_end + 1;
    }
    rows
}

/// The text runs of piece `range` of a rich text: its marks as fonts and colours, starting from the surrounding text style.
/// `embed`: the piece is laid out between RLE and PDF, whose bytes the first and last runs take in.
fn runs(rich: &Rich, range: Range<usize>, base: &TextRun, colors: Colors, embed: bool, mono: impl Fn() -> SharedString) -> Vec<TextRun> {
    let mut out: Vec<TextRun> = Vec::new();
    for (r, m) in rich.spans_in(&range) {
        let (start, end) = (r.start.max(range.start), r.end.min(range.end));
        if start >= end {
            continue;
        }
        let mut font = base.font.clone();
        if m.code { font.family = mono(); }
        if m.bold {
            font.weight = document::STRONG;
        }
        if m.italic {
            font.style = FontStyle::Italic;
        }
        out.push(TextRun {
            len: end - start,
            font,
            color: if m.link.is_some() { colors.link } else { base.color },
            // Decorations follow visual glyph spans. A logical range can split into
            // several separate pieces in a mixed-direction row.
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    if out.is_empty() {
        out.push(TextRun { len: 0, ..base.clone() });
    }
    if embed {
        out[0].len += RLE.len();
        if let Some(last) = out.last_mut() {
            last.len += PDF.len();
        }
    }
    out
}

// The links clicked in our blocks: the link pressed (by the address of its text and its number), so that the release opens it
// only if it comes on the same link. One interface thread, one mouse.
thread_local! {
    static PRESSED: Cell<Option<(usize, usize, MouseButton, Point<Pixels>)>> = const { Cell::new(None) };
}

/// The direction of a letter: right to left (Hebrew, Arabic), left to right (Latin, and digits, which stand left to right inside
/// right-to-left text), or `None` for a space or a mark that takes the direction around it.
fn char_rtl(c: char) -> Option<bool> {
    match bidi_class(c) {
        BidiClass::R | BidiClass::AL => Some(true),
        BidiClass::L | BidiClass::EN | BidiClass::AN => Some(false),
        _ => None,
    }
}

/// The place between letters (an index of the shaped row, `start..=end`) nearest to `x`, a place from the row's left edge.
/// `glyphs` come left to right (see [`Row::glyphs`]); `rtl` is the row's direction, and `dir` the direction of the letter at an
/// index. A letter's left half is before it if it reads left to right, after it if it reads right to left.
fn row_caret(glyphs: &[(usize, f32)], width: f32, x: f32, rtl: bool, start: usize, end: usize, dir: impl Fn(usize) -> Option<bool>) -> usize {
    // left of the letters is the row's end if it reads right to left, its start if not; right of them the other way round
    let (left_end, right_end) = if rtl { (end, start) } else { (start, end) };
    let Some(first) = glyphs.first() else { return left_end };
    if x < first.1 {
        return left_end;
    }
    if x >= width {
        return right_end;
    }
    let k = glyphs.partition_point(|g| g.1 <= x).saturating_sub(1);
    let (index, left) = glyphs[k];
    let right = glyphs.get(k + 1).map_or(width, |g| g.1);
    // the letter that comes next in the text is the glyph with the smallest index after this one
    let after = glyphs.iter().map(|g| g.0).filter(|&i| i > index).min().unwrap_or(end);
    // a space takes the direction its neighbours show: the one on its right comes before it in the text if they read right to left
    let glyph_rtl = dir(index).unwrap_or_else(|| match (k.checked_sub(1).map(|j| glyphs[j].0), glyphs.get(k + 1).map(|g| g.0)) {
        (_, Some(next)) if next != index => next < index,
        (Some(prev), _) if prev != index => prev > index,
        _ => rtl,
    });
    let in_right_half = x >= (left + right) / 2.;
    (if glyph_rtl == in_right_half { index } else { after }).clamp(start, end)
}

/// The place in the paragraph's text (a byte) that a point in window coordinates stands at: above the paragraph its start,
/// below it its end, in a row the place between letters nearest to it.
fn caret(rich: &Rich, laid: &Laid, bounds: Bounds<Pixels>, pos: Point<Pixels>) -> usize {
    if laid.rows.is_empty() || laid.line_height <= px(0.) || pos.y < bounds.top() {
        return 0;
    }
    let Some(row) = laid.rows.get(((pos.y - bounds.top()) / laid.line_height).floor() as usize) else { return rich.text.len() };
    let x = f32::from(pos.x - laid.left(bounds, row));
    let (start, end) = (row.shift, row.shift + row.range.len());
    let dir = |i: usize| {
        let at = (row.range.start + i).checked_sub(row.shift)?;
        rich.text.get(at..)?.chars().next().and_then(char_rtl)
    };
    let i = row_caret(row.glyphs(), f32::from(row.line.width()), x, row.shift > 0, start, end, dir);
    row.range.start + i - row.shift
}

/// The word (a double click) or the paragraph (a triple click) at a place of the text.
fn unit_at(text: &str, at: usize, clicks: usize) -> Range<usize> {
    if clicks >= 3 {
        return 0..text.len();
    }
    text.split_word_bound_indices()
        .map(|(i, w)| i..i + w.len())
        .find(|r| r.contains(&at))
        .or_else(|| text.split_word_bound_indices().last().map(|(i, w)| i..i + w.len()))
        .unwrap_or(0..0)
}

struct Row {
    /// The row's piece of the text.
    range: Range<usize>,
    line: ShapedLine,
    /// The bytes the shaped text has before the piece: the RLE, if it is laid out right to left.
    shift: usize,
    edges: OnceCell<Vec<(usize, f32)>>,
    marks: OnceCell<Vec<(Marks, Range<f32>)>>,
}

impl Row {
    /// The glyphs of the row by their place from its left edge: (the byte of the text the glyph is for, its place), left to right.
    fn glyphs(&self) -> &[(usize, f32)] {
        self.edges.get_or_init(|| {
            let mut g: Vec<_> = self.line.runs.iter().flat_map(|r| &r.glyphs).map(|g| (g.index, f32::from(g.position.x))).collect();
            if !g.is_sorted_by(|a, b| a.1 <= b.1) { g.sort_by(|a, b| a.1.total_cmp(&b.1)); }
            g
        })
    }

    fn marked(&self, rich: &Rich) -> &[(Marks, Range<f32>)] {
        self.marks.get_or_init(|| {
            let mut pieces = Vec::new();
            for (r, m) in rich.spans_in(&self.range) {
                if !m.code && !m.strike && m.link.is_none() { continue; }
                let (a, b) = (r.start.max(self.range.start), r.end.min(self.range.end));
                if a < b {
                    let shaped = a - self.range.start + self.shift..b - self.range.start + self.shift;
                    visit_pieces(self.glyphs(), f32::from(self.line.width()), shaped, |x| pieces.push((*m, x)));
                }
            }
            pieces
        })
    }
}

/// Where the letters of `range` (bytes of a shaped row) stand, from the row's left edge: one piece for each run of them that
/// stands side by side (a right-to-left run puts them right to left, and a mixed one can split them). `glyphs` come left to
/// right (see [`Row::glyphs`]); a glyph ends where the next one starts, the last one at the row's end.
fn visit_pieces(glyphs: &[(usize, f32)], row_width: f32, range: Range<usize>, mut emit: impl FnMut(Range<f32>)) {
    let mut left = None;
    for &(index, x) in glyphs {
        if range.contains(&index) {
            left.get_or_insert(x);
        } else if let Some(start) = left.take() {
            emit(start..x);
        }
    }
    if let Some(start) = left { emit(start..row_width); }
}

#[cfg(test)]
fn pieces_x(glyphs: &[(usize, f32)], row_width: f32, range: Range<usize>) -> Vec<Range<f32>> {
    let mut pieces = Vec::new();
    visit_pieces(glyphs, row_width, range, |x| pieces.push(x));
    pieces
}

#[derive(Default)]
struct Laid {
    width: Option<Pixels>,
    rows: Vec<Row>,
    line_height: Pixels,
    align: TextAlign,
}

/// A change to the selection alone must not rewrap a paragraph or sort its glyphs again.
struct Paragraph {
    rich: Arc<Rich>,
    colors: Colors,
    base: TextRun,
    size: Pixels,
    height: Pixels,
    direction: (bool, TextAlign),
    separator: &'static str,
    bounds: Cell<Bounds<Pixels>>,
    laid: RefCell<Laid>,
}

// The window keeps a paragraph only while its content, font, colours and
// direction match. Keep its identity alive across GPUI's measurement probes.
struct MeasureKey(Rc<Paragraph>, bool);

impl PartialEq for MeasureKey {
    fn eq(&self, other: &Self) -> bool {
        self.1 == other.1 && Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Paragraph {
    /// Whether this cached paragraph can be reused for the incoming render inputs.
    /// Shared `Arc`s (Markdown, mail) match in O(1); freshly built `plain_text` lines fall back to value equality.
    fn matches(
        &self,
        rich: &Arc<Rich>,
        base: &TextRun,
        colors: Colors,
        size: Pixels,
        height: Pixels,
        direction: (bool, TextAlign),
        separator: &'static str,
    ) -> bool {
        (Arc::ptr_eq(&self.rich, rich) || *self.rich == **rich)
            && self.base == *base
            && self.colors == colors
            && self.size == size
            && self.height == height
            && self.direction == direction
            && self.separator == separator
    }

    fn measure(&self, width: Option<Pixels>, window: &Window, cx: &App) {
        if self.laid.borrow().as_ref_if(width).is_none() {
            *self.laid.borrow_mut() = lay_out(&self.rich, &self.base, self.colors, self.size, self.height, width, self.direction, window, cx);
        }
    }
}

impl TextBlock for Paragraph {
    fn text(&self) -> &str { &self.rich.text }
    fn separator(&self) -> &'static str { self.separator }

    fn contains(&self, pos: Point<Pixels>) -> bool {
        let bounds = self.bounds.get();
        let laid = self.laid.borrow();
        if !bounds.contains(&pos) || laid.line_height <= px(0.) { return false; }
        let Some(row) = laid.rows.get(((pos.y - bounds.top()) / laid.line_height).floor() as usize) else { return false };
        let x = pos.x - laid.left(bounds, row);
        x >= px(0.) && x < row.line.width()
    }

    fn caret(&self, pos: Point<Pixels>) -> usize {
        caret(&self.rich, &self.laid.borrow(), self.bounds.get(), pos)
    }

    fn unit(&self, at: usize, clicks: usize) -> Range<usize> { unit_at(self.text(), at, clicks) }
}

struct RichText {
    rich: Arc<Rich>,
    colors: Colors,
    hitbox: Option<Hitbox>,
    open: Option<OpenLink>,
    scroll: Option<ScrollHandle>,
    inline: bool,
    separator: &'static str,
    align: TextAlign,
    /// Whether the rows are laid out right to left (between RLE and PDF).
    embed: bool,
}

impl RichText {
    fn new(rich: Arc<Rich>, colors: Colors) -> Self {
        Self { embed: rich.is_rtl(), rich, colors, hitbox: None, open: None, scroll: None, inline: false, separator: "\n", align: TextAlign::Right }
    }

    fn right(mut self, right: bool) -> Self {
        self.align = alignment(right);
        self
    }

    fn embed(mut self, embed: bool) -> Self {
        self.embed = embed;
        self
    }
}

/// A paragraph cut into rows for `width` (unwrapped without one) and laid out row by row.
fn lay_out(rich: &Rich, base: &TextRun, colors: Colors, font_size: Pixels, line_height: Pixels, width: Option<Pixels>, (embed, align): (bool, TextAlign), window: &Window, cx: &App) -> Laid {
    let text_system = window.text_system().clone();
    let shape = |range: Range<usize>, embed: bool| {
        let piece = if embed { format!("{RLE}{}{PDF}", &rich.text[range.clone()]) } else { rich.text[range.clone()].to_string() };
        text_system.shape_line(piece.into(), font_size, &runs(rich, range, base, colors, embed, || crate::theme::mono_font(cx)), None)
    };
    let mut rows = Vec::new();
    let max = width.map_or(f32::MAX, f32::from);
    let shift = if embed { RLE.len() } else { 0 };
    let row = |range, line| Row { line, range, shift, edges: OnceCell::new(), marks: OnceCell::new() };
    let mut start = 0;
    for text in rich.text.split('\n') {
        let end = start + text.len();
        let line = shape(start..end, embed);
        if f32::from(line.width()) <= max {
            rows.push(row(start..end, line));
        } else if !embed && (text.is_ascii() || !crate::input::has_rtl(text))
            && line.runs.iter().flat_map(|r| &r.glyphs).map(|g| g.index).is_sorted() {
            // The common case needs just one shaping pass per hard line.
            // Slice its glyphs in order, skipping spaces at soft wraps.
            let ranges = cut_rows(text, max, |r| f32::from(line.x_for_index(r.end) - line.x_for_index(r.start)));
            let mut cursor = line.cursor();
            let mut last = 0;
            for r in ranges {
                if last < r.start { cursor.take_until(r.start); }
                rows.push(row(start + r.start..start + r.end, cursor.take_until(r.end)));
                last = r.end;
            }
        } else {
            // The visual position of the last byte is not a width in a
            // mixed run. Break in logical order and shape each row in context.
            let ranges = cut_rows(text, max, |r| f32::from(shape(start + r.start..start + r.end, false).width()));
            for r in ranges {
                let range = start + r.start..start + r.end;
                rows.push(row(range.clone(), shape(range, embed)));
            }
        }
        start = end + 1;
    }
    Laid { width, rows, line_height, align }
}

/// The text of the link under `pos`, if any.
fn link_at(rich: &Rich, laid: &Laid, bounds: Bounds<Pixels>, pos: Point<Pixels>) -> Option<usize> {
    if !bounds.contains(&pos) || laid.line_height <= px(0.) {
        return None;
    }
    let row = laid.rows.get(((pos.y - bounds.top()) / laid.line_height).floor() as usize)?;
    // a glyph's place is its left edge, so the glyph under the pointer is the rightmost one that starts left of it (in a
    // right-to-left row the glyphs do not come in the text's order)
    let left = laid.left(bounds, row);
    let x = pos.x - left;
    if x < px(0.) || x > row.line.width() {
        return None;
    }
    let edges = row.glyphs();
    let i = edges.partition_point(|g| g.1 <= f32::from(x)).checked_sub(1)?;
    let at = (row.range.start + edges[i].0).checked_sub(row.shift)?;
    let span = rich.spans.partition_point(|(r, _)| r.end <= at);
    rich.spans.get(span).filter(|(r, _)| r.contains(&at)).and_then(|(_, m)| m.link)
}

impl Element for RichText {
    type RequestLayoutState = Rc<Paragraph>;
    type PrepaintState = Registration;

    fn id(&self) -> Option<ElementId> {
        // (the paragraph keeps its place in the window's selection from frame to frame by this)
        Some(("rf-paragraph", self.rich.at).into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> { Some(Role::Document) }

    fn a11y_synthetic_children(&mut self, registration: &mut Registration, builder: &mut A11ySubtreeBuilder) {
        registration.accessible(builder);
    }

    fn request_layout(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, _: &mut App) -> (LayoutId, Rc<Paragraph>) {
        let style = window.text_style();
        let size_px = style.font_size.to_pixels(window.rem_size());
        let height = window.pixel_snap(style.line_height.to_pixels(size_px.into(), window.rem_size()));
        let base = style.to_run(0);
        let direction = (self.embed, self.align);
        let paragraph = window.with_element_state_mut(id.unwrap(), |slot: &mut Option<Rc<Paragraph>>, _| {
            if let Some(p) = slot && p.matches(&self.rich, &base, self.colors, size_px, height, direction, self.separator) {
                return p.clone();
            }
            slot.insert(Rc::new(Paragraph {
                rich: self.rich.clone(), colors: self.colors, base, size: size_px, height, direction, separator: self.separator,
                bounds: Cell::default(), laid: RefCell::default(),
            })).clone()
        });
        let p = paragraph.clone();
        let mut layout_style = Style::default();
        let inline = self.inline;
        if !inline { layout_style.size.width = relative(1.).into(); }
        let key = MeasureKey(paragraph.clone(), inline);
        let id = window.request_keyed_measured_layout(layout_style, key, move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            });
            p.measure(width, window, cx);
            let l = p.laid.borrow();
            size(if inline && known.width.is_none() { l.widest() } else { width.unwrap_or_else(|| l.widest()) }, height * l.rows.len().max(1) as f32)
        });
        (id, paragraph)
    }

    fn prepaint(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, paragraph: &mut Rc<Paragraph>, window: &mut Window, cx: &mut App) -> Registration {
        // The last measurement may have been for the unwrapped width.
        paragraph.measure(Some(bounds.size.width), window, cx);
        paragraph.bounds.set(bounds);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.hitbox = Some(hitbox.clone());
        Selection::for_window(window, cx).register_block(id.unwrap(), hitbox, paragraph.clone())
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, paragraph: &mut Rc<Paragraph>, registration: &mut Registration, window: &mut Window, cx: &mut App) {
        let clip = window.content_mask().bounds;
        // Skip drawing and per-frame mouse-event registration for paragraphs scrolled out of view (#3548).
        // Selection bounds and footnote jump targets are registered in `prepaint`, so keeping this cull
        // in `paint` leaves Ctrl+A, drag-scroll selection, and footnote jumps working.
        if !bounds.intersects(&clip) {
            return;
        }
        let selected = registration.range();
        let selection = cx.global::<crate::Theme>().selection();
        let laid = paragraph.laid.borrow();
        let lh = laid.line_height;
        if lh <= px(0.) { return; }
        let first = ((clip.top() - bounds.top()).max(px(0.)) / lh).floor() as usize;
        for (i, row) in laid.rows.iter().enumerate().skip(first) {
            let origin = point(bounds.left(), bounds.top() + lh * i as f32);
            if origin.y >= clip.bottom() { break; }
            if origin.y + lh <= clip.top() { continue; }
            let left = laid.left(bounds, row);
            // Code has its own opaque background. Paint the selection over it.
            let marked = row.marked(&self.rich);
            for (_, x) in marked.iter().filter(|(m, _)| m.code) {
                let pad = tokens::BORDER * 2.;
                let b = Bounds::new(point(left + px(x.start) - pad, origin.y + lh * 0.08), size(px(x.end - x.start) + pad * 2., lh * 0.84));
                window.paint_quad(fill(b, self.colors.code_bg).corner_radii(radius::SMALL / 2.));
            }
            // the selection behind the letters, where they stand (a right-to-left row puts them right to left)
            if let Some(sel) = &selected {
                let (start, end) = (sel.start.max(row.range.start), sel.end.min(row.range.end));
                if start < end {
                    let shaped = start - row.range.start + row.shift..end - row.range.start + row.shift;
                    visit_pieces(row.glyphs(), f32::from(row.line.width()), shaped, |x| {
                        window.paint_quad(fill(Bounds::new(point(left + px(x.start), origin.y), size(px(x.end - x.start), lh)), selection));
                    });
                }
            }
            let align = laid.align;
            let _ = row.line.paint(origin, lh, align, Some(bounds.size.width), window, cx);
            let (ascent, descent) = (row.line.ascent, row.line.descent);
            for (m, x) in marked {
                let at = |y: Pixels| point(left + px(x.start), origin.y + y);
                let w = px(x.end - x.start);
                if m.link.is_some() {
                    let style = UnderlineStyle { thickness: tokens::BORDER, color: Some(self.colors.link), wavy: false };
                    window.paint_underline(at(underline_y_offset(lh, ascent, descent)), w, &style);
                }
                if m.strike {
                    // (through the middle of the small letters: a third of the way up from the baseline)
                    let baseline = (lh - ascent - descent) / 2. + ascent;
                    window.paint_strikethrough(at(baseline - ascent * 0.3), w, &StrikethroughStyle { thickness: tokens::BORDER, color: Some(self.colors.text) });
                }
            }
        }
        drop(laid);
        let Some(hitbox) = self.hitbox.clone() else { return };
        if hitbox.is_hovered(window) && paragraph.contains(window.mouse_position()) {
            window.set_cursor_style(CursorStyle::IBeam, &hitbox);
        }
        if self.rich.links.is_empty() {
            return;
        }
        let Some(open) = self.open else { return };
        let key = Arc::as_ptr(&paragraph.rich) as usize;
        if hitbox.is_hovered(window) && link_at(&self.rich, &paragraph.laid.borrow(), bounds, window.mouse_position()).is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, &hitbox);
        }
        window.on_mouse_event({
            let (rich, paragraph, hitbox) = (self.rich.clone(), paragraph.clone(), hitbox.clone());
            move |ev: &MouseDownEvent, phase, window, _| {
                if phase == DispatchPhase::Bubble && matches!(ev.button, MouseButton::Left | MouseButton::Middle) && hitbox.is_hovered(window) {
                    let link = link_at(&rich, &paragraph.laid.borrow(), bounds, ev.position);
                    PRESSED.set(link.filter(|_| ev.click_count == 1 && !ev.modifiers.shift).map(|k| (key, k, ev.button, ev.position)));
                }
            }
        });
        window.on_mouse_event({
            let (rich, paragraph, scroll) = (self.rich.clone(), paragraph.clone(), self.scroll.clone());
            move |ev: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !matches!(ev.button, MouseButton::Left | MouseButton::Middle) || !hitbox.is_hovered(window) {
                    return;
                }
                let k = link_at(&rich, &paragraph.laid.borrow(), bounds, ev.position);
                if let Some((owner, link, button, down)) = PRESSED.take()
                    && button == ev.button && owner == key && k == Some(link) && !tokens::selection::dragged(ev.position - down) {
                    cx.stop_propagation();
                    match &rich.links[link] {
                        Link::Url(url) => open(url, window, cx),
                        Link::Paragraph(at) => {
                            let id = ("rf-paragraph", *at).into();
                            if let Some(scroll) = &scroll
                                && let Some(bounds) = Selection::for_window(window, cx).block_bounds(&id) {
                                let offset = scroll.offset();
                                let y = offset.y + scroll.bounds().top() - bounds.top();
                                scroll.set_offset(point(offset.x, y.clamp(-scroll.max_offset().y, px(0.))));
                                window.refresh();
                            }
                        }
                    }
                }
            }
        });
    }
}

impl Laid {
    /// This layout, if it was made for the same width.
    fn as_ref_if(&self, width: Option<Pixels>) -> Option<&Self> {
        (!self.rows.is_empty() && self.width == width).then_some(self)
    }

    /// Where a row starts on screen: against the right edge or the left one.
    fn left(&self, bounds: Bounds<Pixels>, row: &Row) -> Pixels {
        match self.align {
            TextAlign::Left => bounds.left(),
            TextAlign::Center => bounds.left() + (bounds.size.width - row.line.width()) / 2.,
            TextAlign::Right => bounds.right() - row.line.width(),
        }
    }

    fn widest(&self) -> Pixels {
        self.rows.iter().map(|r| r.line.width()).fold(px(0.), Pixels::max)
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, Colors, Flow, Link, Markdown, Marks, PDF, Piece, PictureSource, RLE, Rich, column_alignment, cut_rows, md, pieces_x, row_caret, runs, unit_at};
    use gpui::{FontWeight, Hsla, TextAlign, TextRun, font};
    use std::ops::Range;

    fn parse(text: &str) -> Markdown {
        Markdown::parse(text, |_, _, _| unreachable!(), |tag, text| format!("{tag}({text})"))
    }

    #[test]
    fn parsing_runs_on_the_reader_and_clones_share_the_result() {
        fn send<T: Send + Sync>() {}
        send::<Markdown>();
        let doc = parse("# כותרת\n\n123 مرحبا\n\nHello שלום\n\n## Next");
        let [Block::Heading { level: 1, first: true, text }, Block::Para(ar), Block::Para(en),
            Block::Heading { first: false, .. }] = doc.blocks.as_ref() else { panic!("missing headings") };
        assert_eq!(text.direction(), Some(true));
        assert_eq!(ar.direction(), Some(true));
        assert_eq!(en.direction(), Some(false));
        assert!(std::sync::Arc::ptr_eq(&doc.blocks, &doc.clone().blocks));
    }

    #[test]
    fn marks_links_and_breaks_become_spans_in_source_order() {
        let doc = parse("ראו\nאת **חזק** ו[קישור][ref]  \nסוף  \n\n[ref]: https://e.com");
        let [Block::Para(Flow::Text(r))] = doc.blocks.as_ref() else { panic!("missing paragraph") };
        assert_eq!(r.text, "ראו את חזק וקישור\nסוף");
        let piece = |m: fn(&Marks) -> bool| r.spans.iter().filter(|(_, k)| m(k)).map(|(x, _)| &r.text[x.clone()]).collect::<Vec<_>>();
        assert_eq!(piece(|m| m.bold), ["חזק"]);
        assert_eq!(piece(|m| m.link == Some(0)), ["קישור"]);
        assert_eq!(r.links, [Link::Url("https://e.com".into())]);
        assert_eq!(r.spans.first().unwrap().0.start, 0);
        assert_eq!(r.spans.last().unwrap().0.end, r.text.len());
        assert!(r.spans.windows(2).all(|w| w[0].0.end == w[1].0.start));
    }

    #[test]
    fn raised_and_lowered_text_goes_through_the_programs_own_signs() {
        let text = |source: &str| {
            let doc = parse(source);
            let [Block::Para(Flow::Text(r))] = doc.blocks.as_ref() else { panic!("missing paragraph") };
            r.text.clone()
        };
        assert_eq!(text("10<sup>2</sup> m, H<SUB class=\"x\">2</SUB>O"), "10sup(2) m, Hsub(2)O");
        // the text after it, a code span and another tag are left alone
        assert_eq!(text("**Note:**<sup>1</sup> 2 `a<sup>3</sup>` <kbd>4</kbd>"), "Note:sup(1) 2 a<sup>3</sup> 4");
        // a line break in it is a space, as in any other text
        assert_eq!(text("see <sub>two\nlines</sub> here"), "see sub(two lines) here");
    }

    #[test]
    fn a_link_after_an_image_does_not_inherit_an_earlier_url() {
        let doc = parse("[one](first) [two ![logo](image) **more**](second) [three](third)");
        let [Block::Para(Flow::Mixed(parts))] = doc.blocks.as_ref() else { panic!("missing picture") };
        let Piece::Text(tail) = &parts[2] else { panic!("missing tail") };
        assert_eq!(tail.links, [Link::Url("second".into()), Link::Url("third".into())]);
        assert!(tail.spans.iter().any(|(_, m)| m.bold && m.link == Some(0)));
        assert_eq!(tail.spans.last().unwrap().1.link, Some(1));
    }

    #[test]
    fn footnote_jumps_and_returns_never_go_to_the_shell() {
        let doc = parse("first[^a]\n\nsecond[^a]\n\n[^a]: note");
        let [Block::Para(Flow::Text(first)), Block::Para(Flow::Text(second)), Block::Rule,
            Block::Para(Flow::Text(label)), Block::Para(_)] = doc.blocks.as_ref() else { panic!("missing note") };
        assert_eq!(first.links, [Link::Paragraph(label.at)]);
        assert_eq!(label.links, [Link::Paragraph(first.at), Link::Paragraph(second.at)]);
        assert!(doc.footnotes);
    }

    #[test]
    fn lists_keep_their_direction_numbering_and_nested_blocks() {
        let doc = parse("3. פריט\n   1. תת\n4. English\n\n- [x] Done\n- [ ] Later\n\n> Quote\n\n---");
        let [Block::List { rtl: true, items }, Block::List { items: tasks, .. }, Block::Quote(quote), Block::Rule] =
            doc.blocks.as_ref() else { panic!("missing list or quote") };
        assert_eq!(items[1].marker.as_str(), format!("{RLE}4.{PDF}"));
        let Block::List { items: sub, .. } = &items[0].blocks[1] else { panic!("missing nested list") };
        assert_eq!(sub[0].marker.as_str(), format!("{RLE}A.{PDF}"));
        assert_eq!(tasks[0].marker.as_str(), "☑");
        assert_eq!(tasks[1].marker.as_str(), "☐");
        assert!(matches!(&quote[..], [Block::Para(_)]));
    }

    #[test]
    fn table_widths_and_alignment_are_resolved_before_drawing() {
        let doc = parse("|רכיב|דגם|\n|---|:---:|\n|CPU|Intel|\n\n~~~text\na\tb\nשלום\n~~~");
        let [Block::Table(table), Block::Code { text, lang }] = doc.blocks.as_ref() else { panic!("missing table or code") };
        assert!(table.rtl);
        assert_eq!(table.weights, [8., 9.]);
        assert_eq!(column_alignment(table.align.first(), table.rtl), TextAlign::Right);
        assert_eq!(column_alignment(table.align.get(1), table.rtl), TextAlign::Center);
        assert_eq!(lang.as_ref().unwrap().as_str(), "text");
        assert_eq!(text.literal(), "a    b\nשלום");
    }

    /// Issue 3548: a block out of sight is not built again, except one with a picture, whose height is known only once it is loaded.
    #[test]
    fn a_long_page_builds_what_is_in_sight_and_every_picture() {
        use gpui::{Bounds, point, px, size};
        let clip = Bounds::new(point(px(0.), px(100.)), size(px(300.), px(200.)));
        for (top, height, shows) in [(0., 100., false), (0., 101., true), (150., 10., true), (0., 900., true), (299., 5., true), (300., 5., false)] {
            assert_eq!(super::in_sight(px(top), px(height), &clip), shows, "{top} {height}");
        }
        for (source, picture) in [
            ("text", false), ("# title", false), ("- a\n- b", false), ("|a|\n|-|\n|b|", false), ("~~~\n![a](b.png)\n~~~", false),
            ("a ![a](b.png)", true), ("# ![a](b.png)", true), ("- a\n  - ![a](b.png)", true), ("> ![a](b.png)", true), ("|a|\n|-|\n|![a](b.png)|", true),
        ] {
            assert_eq!(parse(source).blocks[0].has_picture(), picture, "{source:?}");
        }
    }

    #[test]
    fn pictures_and_surrounding_links_have_distinct_selection_ids() {
        let doc = parse("[before ![logo][pic] after](file:///x)\n\n[pic]: data:image/png;base64,iVBORw0KGgo=");
        let [Block::Para(Flow::Mixed(parts))] = doc.blocks.as_ref() else { panic!("missing image") };
        let [Piece::Text(left), Piece::Image(pic), Piece::Text(right)] = &parts[..] else { panic!("lost text") };
        assert!(left.at < pic.at && pic.at < right.at);
        assert_eq!(pic.alt.as_str(), "logo");
        assert!(matches!(&pic.source, PictureSource::Embedded(_)));
        assert_eq!(pic.link.as_ref().unwrap().as_str(), "file:///x");
        for r in [left, right] {
            assert_eq!(r.links[r.spans[0].1.link.unwrap()], Link::Url("file:///x".into()));
        }
        for url in ["file:///x", "c.png", "data:text/plain,hi", "data:image/png;base64,!"] {
            assert!(matches!(PictureSource::new(url), PictureSource::Uri(_)));
        }
    }

    /// One unit per letter, so that the rows can be counted by hand.
    fn letters(text: &str) -> impl Fn(Range<usize>) -> f32 + '_ {
        move |r| text[r].chars().count() as f32
    }

    #[test]
    fn rows_are_cut_in_reading_order_between_words() {
        let t = "שלום עולם ומה שלומך";
        let rows = cut_rows(t, 10.0, letters(t));
        assert_eq!(rows.iter().map(|r| &t[r.clone()]).collect::<Vec<_>>(), ["שלום עולם", "ומה שלומך"]);
        // everything fits: one row; a hard break starts a row of its own
        assert_eq!(cut_rows(t, 100.0, letters(t)), vec![0..t.len()]);
        let t2 = "אב גד\nהו";
        assert_eq!(cut_rows(t2, 100.0, letters(t2)).iter().map(|r| &t2[r.clone()]).collect::<Vec<_>>(), ["אב גד", "הו"]);
        // an empty text is one empty row
        assert_eq!(cut_rows("", 10.0, letters("")), vec![0..0]);
    }

    #[test]
    fn a_word_wider_than_the_row_is_cut_between_letters() {
        let t = "קישור https://example.com/a/b סוף";
        let rows = cut_rows(t, 8.0, letters(t));
        let got: Vec<&str> = rows.iter().map(|r| &t[r.clone()]).collect();
        assert_eq!(got, ["קישור", "https://", "example.", "com/a/b", "סוף"]);
        assert!(rows.iter().all(|r| t.is_char_boundary(r.start) && t.is_char_boundary(r.end)));
        // no letter is lost or doubled
        assert_eq!(got.concat().replace(' ', ""), t.replace(' ', ""));
    }

    #[test]
    fn even_a_zero_width_cell_breaks_only_at_whole_graphemes() {
        let s = "a\u{301}🇹🇷b";
        let rows = cut_rows(s, 0., letters(s));
        assert_eq!(rows.iter().map(|r| &s[r.clone()]).collect::<Vec<_>>(), ["a\u{301}", "🇹🇷", "b"]);
    }

    #[test]
    fn runs_cover_a_row_and_its_direction_marks() {
        let r = Rich {
            text: "אב גד הו".into(),
            spans: vec![(0..5, Marks::default()), (5..9, Marks { bold: true, ..Default::default() }),
                (9..14, Marks { code: true, ..Default::default() })],
            ..Rich::default()
        };
        assert_eq!(r.spans_in(&(5..9)).len(), 1);
        assert!(r.spans_in(&(14..14)).is_empty());
        let base = TextRun { len: 0, font: font("x"), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
        let c = Colors { text: Hsla::default(), link: Hsla::default(), muted: Hsla::default(), code_bg: Hsla::default() };
        let row = 2..r.text.len();
        let got = runs(&r, row.clone(), &base, c, true, || "mono".into());
        assert_eq!(got[2].font.family.as_str(), "mono");
        assert_eq!(got.iter().map(|x| x.len).sum::<usize>(), RLE.len() + row.len() + PDF.len());
        assert_eq!(got.iter().map(|x| x.font.weight).collect::<Vec<_>>(), [FontWeight::default(), FontWeight::BOLD, FontWeight::default()]);
        assert_eq!(runs(&r, row.clone(), &base, c, false, || "mono".into()).iter().map(|x| x.len).sum::<usize>(), row.len());
    }

    #[test]
    fn a_marked_piece_is_found_where_it_stands_in_a_right_to_left_row() {
        // "אב גד" laid out right to left: א at the right (x 40), then ב, the space, ג, and ד at the left (x 0); RLE and PDF draw
        // nothing; each letter is 10 wide but the space, 5
        let glyphs = [(10, 0.0), (8, 10.0), (7, 20.0), (5, 25.0), (3, 35.0)];
        let (w, rle) = (45.0, RLE.len());
        // the word גד (bytes 6..10 of the text, after the RLE): the two leftmost glyphs, side by side
        assert_eq!(pieces_x(&glyphs, w, rle + 5..rle + 9), vec![0.0..20.0]);
        // א alone: the rightmost glyph, to the row's end
        assert_eq!(pieces_x(&glyphs, w, rle..rle + 2), vec![35.0..45.0]);
        // nothing of it on the row
        assert!(pieces_x(&glyphs, w, 100..120).is_empty());
        // a range whose letters do not stand together comes in two pieces
        let mixed = [(0, 0.0), (5, 10.0), (1, 20.0)];
        assert_eq!(pieces_x(&mixed, 30.0, 0..2), vec![0.0..10.0, 20.0..30.0]);
    }

    #[test]
    fn a_point_in_a_right_to_left_row_finds_the_gap_between_letters_it_is_nearest() {
        // three two-byte letters drawn right to left: the first one (bytes 0..2) at the right
        let g = [(4, 0.0), (2, 10.0), (0, 20.0)];
        let rtl = |_: usize| Some(true);
        assert_eq!(row_caret(&g, 30., 25., true, 0, 6, rtl), 0, "the right half of the first letter is before it");
        assert_eq!(row_caret(&g, 30., 22., true, 0, 6, rtl), 2, "its left half after it");
        assert_eq!(row_caret(&g, 30., 3., true, 0, 6, rtl), 6);
        assert_eq!(row_caret(&g, 30., -5., true, 0, 6, rtl), 6, "left of the letters is the row's end");
        assert_eq!(row_caret(&g, 30., 35., true, 0, 6, rtl), 0, "right of them its start");
        // a left-to-right row
        let g = [(0, 0.0), (1, 10.0)];
        let ltr = |_: usize| Some(false);
        assert_eq!(row_caret(&g, 20., 4., false, 0, 2, ltr), 0);
        assert_eq!(row_caret(&g, 20., 6., false, 0, 2, ltr), 1);
        assert_eq!(row_caret(&g, 20., 25., false, 0, 2, ltr), 2);
    }

    #[test]
    fn a_double_click_takes_the_word_and_a_triple_click_the_paragraph() {
        let text = "שלום עולם.";
        assert_eq!(&text[unit_at(text, 2, 2)], "שלום");
        assert_eq!(&text[unit_at(text, 9, 2)], "עולם");
        assert_eq!(unit_at(text, 2, 3), 0..text.len());
    }

    #[test]
    fn overflowing_words_wrap_identically_to_a_linear_scan_with_logarithmic_probes() {
        use std::cell::Cell;
        use unicode_segmentation::UnicodeSegmentation;

        fn linear_cut_rows(text: &str, max: f32, width: impl Fn(Range<usize>) -> f32) -> Vec<Range<usize>> {
            let mut rows = Vec::new();
            let trim = |r: Range<usize>| r.start..r.start + text[r].trim_end().len();
            let mut line_start = 0;
            for line in text.split('\n') {
                let line_end = line_start + line.len();
                let mut prev_space = false;
                let ends = line.char_indices().filter_map(|(k, c)| {
                    let space = c.is_whitespace();
                    let boundary = prev_space && !space;
                    prev_space = space;
                    boundary.then_some(line_start + k)
                });
                let (mut row_start, mut used) = (line_start, 0.0f32);
                let mut start = line_start;
                for end in ends.chain(std::iter::once(line_end)) {
                    let word = start..end;
                    start = end;
                    let bare = trim(word.clone());
                    let bare_w = width(bare.clone());
                    if used > 0.0 && used + bare_w > max {
                        rows.push(trim(row_start..word.start));
                        (row_start, used) = (word.start, 0.0);
                    }
                    if used == 0.0 && bare_w > max {
                        let mut piece_start = word.start;
                        let mut last_fit = piece_start;
                        for (k, g) in text[bare.clone()].grapheme_indices(true) {
                            let end = bare.start + k + g.len();
                            if width(piece_start..end) > max && last_fit > piece_start {
                                rows.push(piece_start..last_fit);
                                piece_start = last_fit;
                            }
                            last_fit = end;
                        }
                        row_start = piece_start;
                        used = width(piece_start..word.end).max(f32::MIN_POSITIVE);
                        continue;
                    }
                    used += (if word == bare { bare_w } else { width(word) }).max(f32::MIN_POSITIVE);
                }
                rows.push(trim(row_start..line_end));
                line_start = line_end + 1;
            }
            rows
        }

        let prop = |s: &str, r: Range<usize>| -> f32 {
            s[r].chars().map(|c| match c {
                '.' | '/' | ':' | '?' | '&' | '=' | '-' | 'i' | 'l' => 0.65,
                c if c.is_ascii() => 1.0,
                _ => 1.15,
            }).sum()
        };

        let url_200 = format!(
            "انظر الرابط التالي https://example.com/archive/2026/12/24/{} نهاية الفقرة",
            "segment-abcdef0123456789/".repeat(7)
        );
        let tok_1000 = format!("البيانات {} انتهى", "abcdefghij0123456789".repeat(50));
        let cases = [
            "",
            "short ascii line",
            "שלום עולם ומה שלומך",
            "مَرْحَبًا بِكُمْ a\u{301}🇹🇷b\nسطر ثاني https://example.com/a/b/c/d/e/f",
            url_200.as_str(),
            tok_1000.as_str(),
        ];
        for text in cases {
            for max in [0.0f32, 1.0, 3.0, 8.0, 17.5, 50.0, 500.0] {
                let got = cut_rows(text, max, |r| prop(text, r));
                let want = linear_cut_rows(text, max, |r| prop(text, r));
                assert_eq!(got, want, "wrap mismatch at max={max} for {text:?}");
                assert!(got.iter().all(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end)));
            }
        }

        let calls = Cell::new(0usize);
        let _ = cut_rows(&url_200, 50.0, |r| { calls.set(calls.get() + 1); prop(&url_200, r) });
        assert!(calls.get() <= 50, "expected <=50 probes for 200-char URL, got {}", calls.get());

        calls.set(0);
        let _ = cut_rows(&tok_1000, 50.0, |r| { calls.set(calls.get() + 1); prop(&tok_1000, r) });
        assert!(calls.get() <= 120, "expected <=120 probes for 1000-char token, got {}", calls.get());
    }

    #[test]
    fn paragraph_cache_reuses_identical_plain_text_and_invalidates_on_any_change() {
        use std::cell::{Cell, RefCell};
        use std::sync::Arc;

        let rich = Arc::new(Rich {
            text: "مرحبا بالعالم".into(),
            spans: vec![(0.."مرحبا بالعالم".len(), Marks::default())],
            links: vec![Link::Url("https://example.com".into())],
            direction: Some(true),
            at: 42,
        });
        let base = TextRun { len: 0, font: font("Segoe UI"), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
        let colors = Colors { text: Hsla::default(), link: Hsla::default(), muted: Hsla::default(), code_bg: Hsla::default() };
        let size = gpui::px(14.);
        let height = gpui::px(20.);
        let direction = (true, TextAlign::Right);
        let p = super::Paragraph {
            rich: rich.clone(), colors, base: base.clone(), size, height, direction, separator: "\n",
            bounds: Cell::default(), laid: RefCell::default(),
        };

        // Shared Arc (Markdown, mail) hits the O(1) pointer fast path.
        assert!(p.matches(&rich, &base, colors, size, height, direction, "\n"));
        // Fresh Arc with equal content (plain_text across frames) also hits.
        let fresh_same = Arc::new((*rich).clone());
        assert!(!Arc::ptr_eq(&rich, &fresh_same));
        assert!(p.matches(&fresh_same, &base, colors, size, height, direction, "\n"));

        // Any change to text, marks, links, style, colors, metrics, direction, or separator invalidates.
        let mut diff_text = (*rich).clone();
        diff_text.text.push('!');
        assert!(!p.matches(&Arc::new(diff_text), &base, colors, size, height, direction, "\n"));

        let mut diff_marks = (*rich).clone();
        diff_marks.spans[0].1.bold = true;
        assert!(!p.matches(&Arc::new(diff_marks), &base, colors, size, height, direction, "\n"));

        let mut diff_link = (*rich).clone();
        diff_link.links[0] = Link::Url("https://other.example".into());
        assert!(!p.matches(&Arc::new(diff_link), &base, colors, size, height, direction, "\n"));

        let mut diff_font = base.clone();
        diff_font.font = font("Consolas");
        assert!(!p.matches(&rich, &diff_font, colors, size, height, direction, "\n"));

        let diff_color = Colors { link: gpui::hsla(0.5, 0.5, 0.5, 1.0), ..colors };
        assert!(!p.matches(&rich, &base, diff_color, size, height, direction, "\n"));
        assert!(!p.matches(&rich, &base, colors, gpui::px(16.), height, direction, "\n"));
        assert!(!p.matches(&rich, &base, colors, size, gpui::px(22.), direction, "\n"));
        assert!(!p.matches(&rich, &base, colors, size, height, (false, TextAlign::Right), "\n"));
        assert!(!p.matches(&rich, &base, colors, size, height, (true, TextAlign::Left), "\n"));
        assert!(!p.matches(&rich, &base, colors, size, height, direction, "\t"));
    }

}
