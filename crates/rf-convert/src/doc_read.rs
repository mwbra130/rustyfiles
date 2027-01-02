//! The readers of the document family: plain text, Markdown, HTML, DOCX, EPUB and ODT into [`Document`] (see `doc.rs`). Pure Rust: the
//! ZIP containers are read with the `zip` crate, the XML with `roxmltree`, Markdown with `markdown`, and HTML with a small lenient
//! reader of our own (pages out in the world are not well-formed XML).
//!
//! A reader keeps what the model holds (see `Block`) and counts what it does not, into `Document::notes`.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::doc::{Block, Document, Image, Level, Span};
use crate::text::decode_entities;

/// The most one entry of a container is read as (a bomb of a file does not fill the memory).
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
/// The most pixels a picture inside a document may have to be carried.
const MAX_PIXELS: u64 = 60_000_000;

// ---------------------------------------------------------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------------------------------------------------------

/// What was not kept, counted, and put into words at the end.
#[derive(Default)]
struct Lost {
    pictures: usize,
    remote_pictures: usize,
    footnotes: bool,
    other: Vec<String>,
}

impl Lost {
    fn into_notes(self) -> Vec<String> {
        let mut v = Vec::new();
        if self.pictures > 0 {
            v.push(format!("{} picture(s) could not be read and were left out", self.pictures));
        }
        if self.remote_pictures > 0 {
            v.push(format!("{} picture(s) that live on the web were not downloaded", self.remote_pictures));
        }
        if self.footnotes {
            v.push("footnotes and endnotes are not carried".to_string());
        }
        for o in self.other {
            if !v.contains(&o) {
                v.push(o);
            }
        }
        v
    }

    fn other(&mut self, s: &str) {
        if !self.other.iter().any(|o| o == s) {
            self.other.push(s.to_string());
        }
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// The size of a JPEG and its number of colour components, from its first frame header.
pub(crate) fn jpeg_info(d: &[u8]) -> Option<(u32, u32, u8)> {
    if d.len() < 4 || d[0] != 0xFF || d[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = d[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0x00 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let f = d.get(i + 4..i + 4 + 6)?;
            let (h, w, comps) = (u16::from_be_bytes([f[1], f[2]]) as u32, u16::from_be_bytes([f[3], f[4]]) as u32, f[5]);
            return Some((w, h, comps));
        }
        i += 2 + len;
    }
    None
}

/// A picture's bytes as an [`Image`] the writers carry: JPEG (three or one colour) and PNG as they are, anything else the `image`
/// crate reads is made PNG. `None` for what cannot be read or is huge.
pub(crate) fn image_from_bytes(bytes: Vec<u8>, alt: &str) -> Option<Image> {
    if let Some((w, h, comps)) = jpeg_info(&bytes) {
        if (comps == 1 || comps == 3) && w > 0 && h > 0 && (w as u64) * (h as u64) <= MAX_PIXELS {
            return Some(Image { data: bytes, ext: "jpg", width: w, height: h, alt: alt.to_string() });
        }
    }
    let reader = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok()?;
    let is_png = reader.format() == Some(image::ImageFormat::Png);
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_PIXELS {
        return None;
    }
    if is_png {
        return Some(Image { data: bytes, ext: "png", width: w, height: h, alt: alt.to_string() });
    }
    let img = image::load_from_memory(&bytes).ok()?;
    let mut png = Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(Image { data: png.into_inner(), ext: "png", width: w, height: h, alt: alt.to_string() })
}

/// [`image_from_bytes`] for a picture of a web page, a Markdown file or a book, upright as a browser shows it. Phones often store a photo
/// sideways, with a note (EXIF) that says how to turn it. A PDF has no place for that note, so the photo lay on its side there.
fn page_image_from_bytes(bytes: Vec<u8>, alt: &str) -> Option<Image> {
    let upright = turned_upright(&bytes).unwrap_or(bytes);
    image_from_bytes(upright, alt)
}

/// The picture turned the way its EXIF note says: a JPEG stays a JPEG, anything else becomes PNG. `None` when there is nothing to turn,
/// or the picture cannot be read or is huge.
fn turned_upright(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, codecs::{jpeg::JpegEncoder, png::PngEncoder}, metadata::Orientation};
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let is_jpeg = reader.format() == Some(ImageFormat::Jpeg);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok().filter(|o| *o != Orientation::NoTransforms)?;
    let (w, h) = decoder.dimensions();
    if (w as u64) * (h as u64) > MAX_PIXELS {
        return None;
    }
    // (a four-colour JPEG is read as RGB: its profile does not fit any more)
    let profile = decoder.icc_profile().ok().flatten().filter(|_| !matches!(jpeg_info(bytes), Some((_, _, 4))));
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let mut out = Vec::new();
    if is_jpeg {
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
        if let Some(p) = profile {
            let _ = encoder.set_icc_profile(p);
        }
        img.write_with_encoder(encoder).ok()?;
    } else {
        let mut encoder = PngEncoder::new(&mut out);
        if let Some(p) = profile {
            let _ = encoder.set_icc_profile(p);
        }
        img.write_with_encoder(encoder).ok()?;
    }
    Some(out)
}

/// Joins neighbouring spans that look the same, drops empty ones.
fn merge_spans(spans: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans {
        if s.text.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.bold == s.bold && l.italic == s.italic && l.code == s.code && l.strike == s.strike && l.level == s.level && l.link == s.link && l.text != "\n" && s.text != "\n" => l.text.push_str(&s.text),
            _ => out.push(s),
        }
    }
    out
}

/// A paragraph's spans with the white space the way a page shows it: runs of it one space, none at the ends or around a break.
fn tidy_spans(spans: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for mut s in spans {
        if s.text == "\n" {
            if let Some(l) = out.last_mut() {
                l.text.truncate(l.text.trim_end().len());
            }
            out.push(s);
            continue;
        }
        let prev_space = out.last().is_none_or(|l| l.text.ends_with(' ') || l.text == "\n");
        if prev_space {
            let start = s.text.len() - s.text.trim_start().len();
            s.text.drain(..start);
        }
        out.push(s);
    }
    if let Some(l) = out.last_mut() {
        l.text.truncate(l.text.trim_end().len());
    }
    let mut out = merge_spans(out);
    // (a break at the very end or start says nothing)
    while out.last().is_some_and(|s| s.text == "\n") {
        out.pop();
    }
    let lead = out.iter().take_while(|s| s.text == "\n").count();
    out.drain(..lead);
    out
}

/// A paragraph of code as its text: white space at the start of a line means something there.
fn spans_code(spans: &[Span]) -> String {
    let mut text = String::with_capacity(spans.iter().map(|s| s.text.len()).sum());
    for s in spans {
        text.push_str(&s.text);
    }
    text.truncate(text.trim_end().len());
    text
}

/// The empty lines at the end of a block of code say nothing.
fn trim_code(blocks: &mut [Block]) {
    for b in blocks {
        if let Block::Code(c) = b {
            c.truncate(c.trim_end().len());
        }
    }
}

/// The reading that stands above a word in Japanese and Chinese texts (furigana, pinyin), as words of the line: in brackets after its
/// word, as a browser that cannot set it above shows it. Nothing for an empty one (issue #8634).
pub(crate) fn reading(words: &str) -> String {
    let words = collapse_ws(words.trim());
    if words.is_empty() { words } else { format!("({words})") }
}

fn spans_blank(spans: &[Span]) -> bool {
    spans.iter().all(|s| s.text.trim().is_empty())
}

fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// A ZIP container held in memory.
type Zip = zip::ZipArchive<Cursor<Vec<u8>>>;

fn zip_read(zip: &mut Zip, name: &str) -> Option<Vec<u8>> {
    let f = zip.by_name(name).ok()?;
    let mut v = Vec::with_capacity(f.size().min(MAX_ENTRY) as usize);
    f.take(MAX_ENTRY).read_to_end(&mut v).ok()?;
    Some(v)
}

/// Whether `text` begins with `with`, letter case aside, without copying either.
fn starts_ci(text: &str, with: &str) -> bool {
    text.get(..with.len()).is_some_and(|head| head.eq_ignore_ascii_case(with))
}

/// Where `needle` first stands in `text`, letter case aside. The needle is plain ASCII, so this finds the
/// same place a lowercased copy would, without making one.
fn find_ci(text: &str, needle: &str) -> Option<usize> {
    text.as_bytes().windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn zip_text(zip: &mut Zip, name: &str) -> Option<String> {
    zip_read(zip, name).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn open_zip(bytes: &[u8]) -> anyhow::Result<Zip> {
    zip::ZipArchive::new(Cursor::new(bytes.to_vec())).map_err(|_| anyhow::anyhow!("the file is not a valid container (it may be damaged or protected)"))
}

fn xml(text: &str) -> anyhow::Result<roxmltree::Document<'_>> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    roxmltree::Document::parse_with_options(text, options).map_err(|e| anyhow::anyhow!("the file's XML is damaged: {e}"))
}

/// An attribute by its local name (the prefix does not matter).
fn attr<'a>(n: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}

fn is_el(n: roxmltree::Node<'_, '_>, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}

/// The path `rel` names, seen from the folder of `from_file` inside a container (`..` and `.` resolved, percent signs decoded).
fn resolve_in_zip(from_file: &str, rel: &str) -> String {
    let rel = rel.split('#').next().unwrap_or("");
    let rel = percent_decode(rel);
    let mut parts: Vec<&str> = if rel.starts_with('/') { Vec::new() } else { from_file.split('/').collect() };
    if !rel.starts_with('/') {
        parts.pop();
    }
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && s.is_char_boundary(i + 1) && s.is_char_boundary(i + 3) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------------------------------------------------------
// plain text
// ---------------------------------------------------------------------------------------------------------------------------

/// Plain text: paragraphs between empty lines, the line breaks inside one kept, tabs as four spaces.
pub fn plain(text: &str) -> Document {
    // (a file with no carriage return and no tab is read as it stands; one with either is fixed in one pass)
    let fixed;
    let text = if text.contains(['\r', '\t']) {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    out.push('\n');
                }
                '\t' => out.push_str("    "),
                c => out.push(c),
            }
        }
        fixed = out;
        fixed.as_str()
    } else {
        text
    };
    let mut blocks = Vec::new();
    for para in text.split("\n\n") {
        let lines: Vec<&str> = para.split('\n').collect();
        // (empty lines at the ends of a paragraph, from three in a row, say nothing)
        let start = lines.iter().position(|x| !x.trim().is_empty()).unwrap_or(lines.len());
        let end = lines.iter().rposition(|x| !x.trim().is_empty()).map_or(start, |i| i + 1);
        let lines = &lines[start..end];
        if lines.is_empty() {
            continue;
        }
        let mut spans = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                spans.push(Span::line_break());
            }
            spans.push(Span::plain(line.trim_end()));
        }
        blocks.push(Block::Para(spans));
    }
    Document { blocks, ..Document::default() }
}

// ---------------------------------------------------------------------------------------------------------------------------
// Markdown
// ---------------------------------------------------------------------------------------------------------------------------

struct MdCx<'a> {
    /// The addresses given apart from their links and pictures (`[1]: https://…`), by label.
    addresses: HashMap<String, String>,
    base: Option<&'a Path>,
    lost: Lost,
    /// How deep `md_blocks` is inside quotes and lists (a file of thousands of nested `>` must not overflow the stack).
    depth: usize,
}

/// The deepest nesting of quotes / lists / HTML elements that is read; what is deeper is dropped (no real document goes near it).
const MAX_DEPTH: usize = 64;

/// Markdown as GitHub writes it. `base` is the folder relative picture paths are read from.
pub fn markdown(text: &str, base: Option<&Path>) -> Document {
    use markdown::mdast::Node;
    let text: std::borrow::Cow<'_, str> = if text.contains("\r\n") { text.replace("\r\n", "\n").into() } else { text.into() };
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.frontmatter = true;
    let tree = markdown::to_mdast(&crate::text::heading_signs(&text), &options).unwrap_or_else(|_| Node::Root(markdown::mdast::Root { children: Vec::new(), position: None }));
    let mut cx = MdCx { addresses: HashMap::new(), base, lost: Lost::default(), depth: 0 };
    md_addresses(&tree, &mut cx.addresses);
    let mut blocks = Vec::new();
    md_blocks(tree.children().map(|c| c.as_slice()).unwrap_or(&[]), &mut blocks, &mut cx);
    Document { blocks, notes: cx.lost.into_notes(), ..Document::default() }
}

fn md_addresses(node: &markdown::mdast::Node, out: &mut HashMap<String, String>) {
    if let markdown::mdast::Node::Definition(d) = node {
        // (the first of a label counts)
        out.entry(d.identifier.clone()).or_insert_with(|| d.url.clone());
    }
    for c in node.children().into_iter().flatten() {
        md_addresses(c, out);
    }
}

fn md_blocks(nodes: &[markdown::mdast::Node], out: &mut Vec<Block>, cx: &mut MdCx) {
    if cx.depth >= MAX_DEPTH {
        cx.lost.other(&format!("nesting deeper than {MAX_DEPTH} levels was left out"));
        return;
    }
    cx.depth += 1;
    md_blocks_in(nodes, out, cx);
    cx.depth -= 1;
}

fn md_blocks_in(nodes: &[markdown::mdast::Node], out: &mut Vec<Block>, cx: &mut MdCx) {
    use markdown::mdast::Node;
    for node in nodes {
        match node {
            Node::Heading(h) => {
                let spans = md_inline(&h.children, &mut Style::default(), cx);
                out.push(Block::Heading(h.depth.clamp(1, 6), tidy_spans(spans)));
            }
            Node::Paragraph(p) => {
                // pictures are blocks of their own: the paragraph is cut at each
                let mut style = Style::default();
                let mut spans: Vec<Span> = Vec::new();
                for c in &p.children {
                    // (a picture that is a link, `[![logo](logo.png)](https://…)`, is a picture first)
                    let c = match c {
                        Node::Link(markdown::mdast::Link { children, .. }) | Node::LinkReference(markdown::mdast::LinkReference { children, .. })
                            if matches!(children[..], [Node::Image(_) | Node::ImageReference(_)]) && picture_is_here(&children[0], cx) =>
                        {
                            &children[0]
                        }
                        c => c,
                    };
                    let picture = match c {
                        Node::Image(i) => Some((i.url.clone(), &i.alt)),
                        Node::ImageReference(i) => cx.addresses.get(&i.identifier).map(|url| (url.clone(), &i.alt)),
                        _ => None,
                    };
                    // (a README writes a picture as `<img>` to give it a size, often several in one line; issue #8545)
                    let tag = if let Node::Html(h) = c { img_tag(&h.value) } else { None };
                    let picture = picture.or(tag.as_ref().map(|(url, alt)| (url.clone(), alt)));
                    if let Some((url, alt)) = picture {
                        let before = tidy_spans(std::mem::take(&mut spans));
                        if !spans_blank(&before) {
                            out.push(Block::Para(before));
                        }
                        match load_picture(&url, alt, cx.base, &mut cx.lost) {
                            Some(img) => out.push(Block::Image(img)),
                            None if !alt.is_empty() => spans.push(style.span(&format!("[{alt}]"))),
                            None => {}
                        }
                    } else {
                        spans.extend(md_inline(std::slice::from_ref(c), &mut style, cx));
                    }
                }
                let spans = tidy_spans(spans);
                if !spans_blank(&spans) {
                    out.push(Block::Para(spans));
                }
            }
            Node::Code(c) => out.push(Block::Code(c.value.clone())),
            Node::Blockquote(b) => {
                let mut inner = Vec::new();
                md_blocks(&b.children, &mut inner, cx);
                out.push(Block::Quote(inner));
            }
            Node::List(l) => {
                let mut items = Vec::new();
                for item in &l.children {
                    let Node::ListItem(li) = item else { continue };
                    let mut inner = Vec::new();
                    md_blocks(&li.children, &mut inner, cx);
                    if let Some(done) = li.checked {
                        let mark = Span::plain(if done { "[x] " } else { "[ ] " });
                        match inner.first_mut() {
                            Some(Block::Para(spans)) => spans.insert(0, mark),
                            _ => inner.insert(0, Block::Para(vec![mark])),
                        }
                    }
                    items.push(inner);
                }
                out.push(Block::List { ordered: l.ordered, start: l.start.unwrap_or(1), items });
            }
            Node::Table(t) => {
                let mut rows = Vec::new();
                for row in &t.children {
                    let Node::TableRow(r) = row else { continue };
                    let cells = r
                        .children
                        .iter()
                        .map(|c| tidy_spans(md_inline(c.children().map(|k| k.as_slice()).unwrap_or(&[]), &mut Style::default(), cx)))
                        .collect();
                    rows.push(cells);
                }
                out.push(Block::Table { rows, header: true });
            }
            Node::ThematicBreak(_) => out.push(Block::Rule),
            Node::Html(h) => {
                let doc = html_inner(&h.value, cx.base);
                cx.lost.other.extend(doc.notes);
                out.extend(doc.blocks);
            }
            Node::FootnoteDefinition(f) => {
                let mut inner = Vec::new();
                md_blocks(&f.children, &mut inner, cx);
                if let Some(Block::Para(spans)) = inner.first_mut() {
                    spans.insert(0, Span::plain(format!("[{}] ", f.identifier)));
                }
                out.extend(inner);
            }
            Node::Definition(_) | Node::Yaml(_) | Node::Toml(_) => {}
            other => {
                // (anything else holding blocks: read through)
                if let Some(kids) = other.children() {
                    md_blocks(kids, out, cx);
                }
            }
        }
    }
}

/// Whether a picture's address names a file or holds the picture itself: one on the web is not carried, and its link says more.
fn picture_is_here(node: &markdown::mdast::Node, cx: &MdCx) -> bool {
    use markdown::mdast::Node;
    let url = match node {
        Node::Image(i) => Some(&i.url),
        Node::ImageReference(i) => cx.addresses.get(&i.identifier),
        _ => None,
    };
    url.is_some_and(|u| u.starts_with("data:") || !(u.contains("://") || u.starts_with("//")))
}

/// The address and the description of a picture written as HTML's `<img>` tag. `None` for any other tag.
fn img_tag(html: &str) -> Option<(String, String)> {
    let tag = html.trim().strip_prefix('<')?.strip_suffix('>')?;
    let (name, rest) = tag.split_at(tag.find(|c: char| c.is_whitespace())?);
    if !name.eq_ignore_ascii_case("img") {
        return None;
    }
    let attrs = parse_attrs(rest);
    let value = |key: &str| attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    Some((value("src")?, value("alt").unwrap_or_default()))
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    level: Level,
    link: Option<String>,
}

impl Style {
    fn span(&self, text: &str) -> Span {
        Span { text: text.to_string(), bold: self.bold, italic: self.italic, code: self.code, strike: self.strike, level: self.level, link: self.link.clone() }
    }
}

fn md_inline(nodes: &[markdown::mdast::Node], style: &mut Style, cx: &mut MdCx) -> Vec<Span> {
    use markdown::mdast::Node;
    let mut out = Vec::new();
    for node in nodes {
        match node {
            Node::Text(t) => out.push(style.span(&collapse_ws(&t.value))),
            Node::InlineCode(c) => out.push(Style { code: true, ..style.clone() }.span(&c.value)),
            Node::InlineMath(m) => out.push(Style { code: true, ..style.clone() }.span(&m.value)),
            Node::Break(_) => out.push(Span::line_break()),
            Node::Emphasis(e) => out.extend(md_inline(&e.children, &mut Style { italic: true, ..style.clone() }, cx)),
            Node::Strong(s) => out.extend(md_inline(&s.children, &mut Style { bold: true, ..style.clone() }, cx)),
            Node::Delete(d) => out.extend(md_inline(&d.children, &mut Style { strike: true, ..style.clone() }, cx)),
            Node::Link(l) => {
                let link = (!l.url.is_empty()).then(|| l.url.clone());
                out.extend(md_inline(&l.children, &mut Style { link, ..style.clone() }, cx));
            }
            Node::LinkReference(l) => {
                let link = cx.addresses.get(&l.identifier).filter(|url| !url.is_empty()).cloned();
                out.extend(md_inline(&l.children, &mut Style { link, ..style.clone() }, cx));
            }
            Node::Image(i) => {
                if !i.alt.is_empty() {
                    out.push(style.span(&format!("[{}]", i.alt)));
                }
            }
            Node::ImageReference(i) => {
                if !i.alt.is_empty() {
                    out.push(style.span(&format!("[{}]", i.alt)));
                }
            }
            Node::FootnoteReference(f) => out.push(style.span(&format!("[{}]", f.identifier))),
            Node::Html(h) => {
                let v = h.value.trim().to_ascii_lowercase();
                let name: String = v.trim_start_matches('<').trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                let closing = v.starts_with("</");
                match name.as_str() {
                    "br" => out.push(Span::line_break()),
                    "b" | "strong" => style.bold = !closing,
                    "i" | "em" => style.italic = !closing,
                    "code" | "kbd" | "tt" => style.code = !closing,
                    "s" | "strike" | "del" => style.strike = !closing,
                    "sup" | "sub" if closing => style.level = Level::Line,
                    "sup" => style.level = Level::Above,
                    "sub" => style.level = Level::Below,
                    // (a README writes a link as `<a href="…">` too: issue #8637)
                    "a" => {
                        let attrs = h.value.trim().trim_end_matches('>').get(2..).map(parse_attrs).filter(|_| !closing).unwrap_or_default();
                        style.link = attrs.into_iter().find(|(key, _)| key == "href").map(|(_, href)| href).filter(|href| !href.is_empty() && !href.starts_with('#') && !starts_ci(href, "javascript:"));
                    }
                    // (in a heading or a table cell a picture is its description, as one written `![…](…)` is)
                    "img" => out.extend(img_tag(&h.value).filter(|(_, alt)| !alt.is_empty()).map(|(_, alt)| style.span(&format!("[{alt}]")))),
                    _ => {}
                }
            }
            other => {
                if let Some(kids) = other.children() {
                    out.extend(md_inline(kids, style, cx));
                }
            }
        }
    }
    out
}

/// A picture named by `src` (a file next to the document, or a `data:` address), or `None` with the loss counted.
fn load_picture(src: &str, alt: &str, base: Option<&Path>, lost: &mut Lost) -> Option<Image> {
    let src = src.trim();
    if starts_ci(src, "data:") {
        let rest = &src[5..];
        let comma = rest.find(',')?;
        let payload = &src[5 + comma + 1..];
        let bytes = if find_ci(&rest[..comma], "base64").is_some() { base64_decode(payload) } else { None };
        let img = bytes.and_then(|b| page_image_from_bytes(b, alt));
        if img.is_none() {
            lost.pictures += 1;
        }
        return img;
    }
    if starts_ci(src, "http:") || starts_ci(src, "https:") || src.starts_with("//") {
        lost.remote_pictures += 1;
        return None;
    }
    let Some(base) = base else {
        lost.pictures += 1;
        return None;
    };
    let rel = percent_decode(src.split(['#', '?']).next().unwrap_or(""));
    let rel = rel.trim_start_matches("file:///");
    // A document must not make this PC sign in to a server of its choosing: a `\\server\share` address is a picture elsewhere, as a
    // web address is (reported privately). One beside a document that is on a share is named by its relative path and still read.
    if rel.starts_with(['/', '\\']) && rel[1..].starts_with(['/', '\\']) {
        lost.remote_pictures += 1;
        return None;
    }
    let path: PathBuf = if Path::new(rel).is_absolute() { PathBuf::from(rel) } else { base.join(rel) };
    // (a picture is a file of a sane size)
    let ok = std::fs::metadata(&path).map(|m| m.is_file() && m.len() <= 64 * 1024 * 1024).unwrap_or(false);
    let img = if ok { std::fs::read(&path).ok().and_then(|b| page_image_from_bytes(b, alt)) } else { None };
    if img.is_none() {
        lost.pictures += 1;
    }
    img
}

// ---------------------------------------------------------------------------------------------------------------------------
// HTML
// ---------------------------------------------------------------------------------------------------------------------------

enum Node {
    Text(String),
    El(El),
}

struct El {
    name: String,
    attrs: Vec<(String, String)>,
    kids: Vec<Node>,
}

impl El {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

const VOID: &[&str] = &["br", "hr", "img", "meta", "link", "input", "col", "wbr", "source", "area", "base", "embed", "param", "track"];

/// HTML text into a tree. Lenient: a missing end tag is made up where the page's own rules end an element (a new `<li>` ends the last,
/// a new block ends an open `<p>`), a stray end tag is ignored.
fn parse_html(html: &str) -> Vec<Node> {
    let mut stack: Vec<El> = Vec::new();
    let mut root: Vec<Node> = Vec::new();
    fn push(stack: &mut [El], root: &mut Vec<Node>, n: Node) {
        match stack.last_mut() {
            Some(e) => e.kids.push(n),
            None => root.push(n),
        }
    }
    fn close_top(stack: &mut Vec<El>, root: &mut Vec<Node>) {
        if let Some(e) = stack.pop() {
            push(stack, root, Node::El(e));
        }
    }
    let mut rest = html;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push(&mut stack, &mut root, Node::Text(decode_entities(rest)));
            break;
        };
        if lt > 0 {
            push(&mut stack, &mut root, Node::Text(decode_entities(&rest[..lt])));
        }
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after.find("]]>").unwrap_or(after.len());
            push(&mut stack, &mut root, Node::Text(after[..end].to_string()));
            rest = after.get(end + 3..).unwrap_or("");
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
            continue;
        }
        // a "<" that begins no tag is text
        let next = rest[1..].chars().next();
        if !next.is_some_and(|c| c.is_ascii_alphabetic() || c == '/') {
            push(&mut stack, &mut root, Node::Text("<".to_string()));
            rest = &rest[1..];
            continue;
        }
        // the end of the tag, outside quotes, found as for plain text: a stray quote (`href=page.html">`) opens no value
        let i = crate::text::tag_end(rest).unwrap_or(rest.len());
        let tag = &rest[1..i];
        rest = rest.get(i + 1..).unwrap_or("");
        let closing = tag.starts_with('/');
        // (`<a href=http://a.com/>`: the slash is the end of a value without quotes, not of the element)
        let bare_value = tag.rsplit(|c: char| c.is_whitespace() || matches!(c, '"' | '\'')).next().is_some_and(|last| last.contains('='));
        let body = tag.trim_start_matches('/');
        let body = if bare_value { body } else { body.trim_end_matches('/') };
        let name_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
        let name = body[..name_end].to_ascii_lowercase();
        let name = name.rsplit(':').next().unwrap_or("").to_string();
        if closing {
            if let Some(pos) = stack.iter().rposition(|e| e.name == name) {
                while stack.len() > pos {
                    close_top(&mut stack, &mut root);
                }
            }
            continue;
        }
        let self_closing = tag.ends_with('/') && !bare_value;
        let attrs = parse_attrs(&body[name_end..]);
        // (a page may leave "</head>" out: the first tag that has no place in a head ends it)
        if stack.last().is_some_and(|e| e.name == "head") && !crate::text::HEAD.contains(&name.as_str()) {
            close_top(&mut stack, &mut root);
        }
        // implied ends
        match name.as_str() {
            "li" => {
                if let Some(pos) = stack.iter().rposition(|e| matches!(e.name.as_str(), "li" | "ul" | "ol")) {
                    if stack[pos].name == "li" {
                        while stack.len() > pos {
                            close_top(&mut stack, &mut root);
                        }
                    }
                }
            }
            "dt" | "dd" => {
                if let Some(pos) = stack.iter().rposition(|e| matches!(e.name.as_str(), "dt" | "dd" | "dl")) {
                    if stack[pos].name != "dl" {
                        while stack.len() > pos {
                            close_top(&mut stack, &mut root);
                        }
                    }
                }
            }
            "td" | "th" => {
                if let Some(pos) = stack.iter().rposition(|e| matches!(e.name.as_str(), "td" | "th" | "tr" | "table")) {
                    if matches!(stack[pos].name.as_str(), "td" | "th") {
                        while stack.len() > pos {
                            close_top(&mut stack, &mut root);
                        }
                    }
                }
            }
            "tr" => {
                if let Some(pos) = stack.iter().rposition(|e| matches!(e.name.as_str(), "tr" | "table")) {
                    if stack[pos].name == "tr" {
                        while stack.len() > pos {
                            close_top(&mut stack, &mut root);
                        }
                    }
                }
            }
            "rt" | "rp" => {
                if stack.last().is_some_and(|e| matches!(e.name.as_str(), "rt" | "rp")) {
                    close_top(&mut stack, &mut root);
                }
            }
            "p" | "div" | "ul" | "ol" | "table" | "pre" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "hr" | "dl" | "section" | "article" => {
                if stack.last().is_some_and(|e| e.name == "p") {
                    close_top(&mut stack, &mut root);
                }
            }
            _ => {}
        }
        let el = El { name: name.clone(), attrs, kids: Vec::new() };
        if VOID.contains(&name.as_str()) || self_closing {
            push(&mut stack, &mut root, Node::El(el));
            continue;
        }
        // raw text: the content up to the end tag is not markup
        if matches!(name.as_str(), "script" | "style") {
            let end = find_ci(rest, if name == "script" { "</script" } else { "</style" }).unwrap_or(rest.len());
            rest = rest[end..].find('>').map_or("", |e| &rest[end + e + 1..]);
            push(&mut stack, &mut root, Node::El(el));
            continue;
        }
        // (an element nested deeper than anything real is dropped, its content read as part of its parent: the tree must stay shallow
        // for the recursive walks after it)
        if stack.len() >= MAX_DEPTH * 4 {
            continue;
        }
        stack.push(el);
    }
    while !stack.is_empty() {
        close_top(&mut stack, &mut root);
    }
    root
}

pub(crate) fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if start == i {
            i += 1;
            continue;
        }
        let name = s[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = decode_entities(&s[vs..i]);
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = decode_entities(&s[vs..i]);
            }
        }
        out.push((name.rsplit(':').next().unwrap_or("").to_string(), value));
    }
    out
}

/// The mark of a page's `<input type="checkbox">` with these attributes, ticked or not. `None` for any other field.
pub(crate) fn tick_box(attrs: &[(String, String)]) -> Option<&'static str> {
    let is_box = attrs.iter().any(|(k, v)| k == "type" && v.trim().eq_ignore_ascii_case("checkbox"));
    is_box.then(|| if attrs.iter().any(|(k, _)| k == "checked") { "[x] " } else { "[ ] " })
}

/// Where a page's pictures come from: a folder, or the entries of a container (an EPUB).
enum Pictures<'a> {
    Folder(Option<&'a Path>),
    Zip { zip: &'a mut Zip, file: String },
}

struct HtmlCx<'a> {
    pictures: Pictures<'a>,
    lost: Lost,
}

impl HtmlCx<'_> {
    fn picture(&mut self, src: &str, alt: &str) -> Option<Image> {
        match &mut self.pictures {
            Pictures::Folder(base) => load_picture(src, alt, *base, &mut self.lost),
            Pictures::Zip { zip, file } => {
                let trimmed = src.trim();
                if starts_ci(trimmed, "data:") {
                    return load_picture(src, alt, None, &mut self.lost);
                }
                if starts_ci(trimmed, "http:") || starts_ci(trimmed, "https:") {
                    self.lost.remote_pictures += 1;
                    return None;
                }
                let path = resolve_in_zip(file, src);
                let img = zip_read(zip, &path).and_then(|b| page_image_from_bytes(b, alt));
                if img.is_none() {
                    self.lost.pictures += 1;
                }
                img
            }
        }
    }
}

/// An HTML page (or fragment) read into blocks. `base` is the folder relative picture paths are read from.
pub fn html(text: &str, base: Option<&Path>) -> Document {
    html_inner(text, base)
}

fn html_inner(text: &str, base: Option<&Path>) -> Document {
    let tree = parse_html(text);
    let mut cx = HtmlCx { pictures: Pictures::Folder(base), lost: Lost::default() };
    let mut blocks = Vec::new();
    html_blocks(&tree, &mut blocks, &Style::default(), false, &mut cx);
    let title = find_title(&tree).unwrap_or_default();
    Document { title, blocks, notes: cx.lost.into_notes(), ..Document::default() }
}

fn find_title(nodes: &[Node]) -> Option<String> {
    for n in nodes {
        if let Node::El(e) = n {
            if e.name == "title" {
                let mut t = String::new();
                html_text(&e.kids, &mut t);
                let t = collapse_ws(t.trim());
                return (!t.is_empty()).then_some(t);
            }
            if let Some(t) = find_title(&e.kids) {
                return Some(t);
            }
        }
    }
    None
}

fn html_text(nodes: &[Node], out: &mut String) {
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::El(e) => {
                if e.name == "br" {
                    out.push('\n');
                } else {
                    html_text(&e.kids, out);
                }
            }
        }
    }
}

const SKIP: &[&str] = &["script", "style", "head", "noscript", "template", "svg", "title", "meta", "link", "nav", "button", "select", "textarea", "iframe", "object", "canvas", "audio", "video"];
const INLINE: &[&str] = &[
    "a", "b", "strong", "i", "em", "u", "span", "code", "kbd", "samp", "tt", "small", "big", "font", "sub", "sup", "mark", "abbr", "cite", "q", "s", "strike", "del", "ins", "label", "time", "var", "bdi", "bdo", "data", "dfn",
];

/// Flushes the open paragraph's spans as a block.
fn flush(cur: &mut Vec<Span>, out: &mut Vec<Block>) {
    let spans = tidy_spans(std::mem::take(cur));
    if !spans_blank(&spans) {
        out.push(Block::Para(spans));
    }
}

/// The spans of blocks that must be one run of text (a heading, a table cell): paragraphs joined with a break. The pictures among
/// them have no place in a run of text: they go to `pictures`, for the caller to put beside it (issue #8552).
fn flatten(blocks: Vec<Block>, pictures: &mut Vec<Block>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for b in blocks {
        let spans = match b {
            Block::Para(s) | Block::Heading(_, s) => s,
            Block::Code(c) => vec![Span { text: c, code: true, ..Span::default() }],
            Block::Quote(inner) => flatten(inner, pictures),
            Block::List { ordered, start, items } => {
                let mut v = Vec::new();
                for (n, item) in items.into_iter().enumerate() {
                    if !v.is_empty() {
                        v.push(Span::line_break());
                    }
                    // (steps in a table keep their numbers: issue #8737)
                    v.push(Span::plain(if ordered { format!("{}. ", start as usize + n) } else { "- ".to_string() }));
                    v.extend(flatten(item, pictures));
                }
                v
            }
            Block::Table { rows, .. } => {
                let mut v = Vec::new();
                for row in rows {
                    if !v.is_empty() {
                        v.push(Span::line_break());
                    }
                    for (i, cell) in row.into_iter().enumerate() {
                        if i > 0 {
                            v.push(Span::plain(" | "));
                        }
                        v.extend(cell);
                    }
                }
                v
            }
            Block::Image(_) => {
                pictures.push(b);
                Vec::new()
            }
            Block::Rule => Vec::new(),
        };
        if spans.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(Span::line_break());
        }
        out.extend(spans);
    }
    out
}

/// The addresses of the pictures inside a drawing (`<svg><image xlink:href="cover.jpg"/></svg>`).
fn svg_pictures<'a>(nodes: &'a [Node], out: &mut Vec<&'a str>) {
    for n in nodes {
        if let Node::El(e) = n {
            if e.name == "image" {
                out.extend(e.attr("href").filter(|h| !h.is_empty()));
            }
            svg_pictures(&e.kids, out);
        }
    }
}

fn html_blocks(nodes: &[Node], out: &mut Vec<Block>, style: &Style, pre: bool, cx: &mut HtmlCx) {
    let mut cur: Vec<Span> = Vec::new();
    html_run(nodes, out, &mut cur, style, pre, cx);
    flush(&mut cur, out);
}

fn html_run(nodes: &[Node], out: &mut Vec<Block>, cur: &mut Vec<Span>, style: &Style, pre: bool, cx: &mut HtmlCx) {
    for node in nodes {
        let e = match node {
            Node::Text(t) => {
                if pre {
                    cur.push(style.span(t));
                } else {
                    cur.push(style.span(&collapse_ws(t)));
                }
                continue;
            }
            Node::El(e) => e,
        };
        let name = e.name.as_str();
        // (the cover of many books is a picture set inside a drawing)
        if name == "svg" {
            let mut found = Vec::new();
            svg_pictures(&e.kids, &mut found);
            for img in found.into_iter().filter_map(|src| cx.picture(src, "")).collect::<Vec<_>>() {
                flush(cur, out);
                out.push(Block::Image(img));
            }
            continue;
        }
        if SKIP.contains(&name) {
            continue;
        }
        if INLINE.contains(&name) {
            let mut s = style.clone();
            match name {
                "b" | "strong" => s.bold = true,
                "i" | "em" | "cite" | "var" | "dfn" => s.italic = true,
                "code" | "kbd" | "samp" | "tt" => s.code = true,
                "s" | "strike" | "del" => s.strike = true,
                "sup" => s.level = Level::Above,
                "sub" => s.level = Level::Below,
                "a" => {
                    // (a link to another chapter names a file inside the book, which the new file is not beside)
                    let inside = |h: &str| matches!(cx.pictures, Pictures::Zip { .. }) && !h.split(['/', '?', '#']).next().unwrap_or("").contains(':');
                    if let Some(h) = e.attr("href").filter(|h| !h.is_empty() && !h.starts_with('#') && !starts_ci(h, "javascript:") && !inside(h)) {
                        s.link = Some(h.to_string());
                    }
                }
                _ => {}
            }
            // (a browser puts the marks around a short quote: they are not in the page's text)
            if name == "q" {
                cur.push(s.span("\u{201c}"));
            }
            html_run(&e.kids, out, cur, &s, pre, cx);
            if name == "q" {
                cur.push(s.span("\u{201d}"));
            }
            continue;
        }
        match name {
            "br" => cur.push(Span::line_break()),
            // (the to-do list of a page, written as in one read from Markdown: issue #8638)
            "input" => cur.extend(tick_box(&e.attrs).map(|mark| style.span(mark))),
            "img" => {
                flush(cur, out);
                let alt = e.attr("alt").unwrap_or("");
                match e.attr("src").and_then(|src| cx.picture(src, alt)) {
                    Some(img) => out.push(Block::Image(img)),
                    None if !alt.is_empty() => cur.push(style.span(&format!("[{alt}]"))),
                    None => {}
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                flush(cur, out);
                let level = name[1..].parse::<u8>().unwrap_or(1);
                let mut inner = Vec::new();
                html_blocks(&e.kids, &mut inner, style, false, cx);
                // (a heading holds words only: its picture, a page's logo, stands above them)
                let (pictures, words): (Vec<Block>, Vec<Block>) = inner.into_iter().partition(|b| matches!(b, Block::Image(_)));
                out.extend(pictures);
                let spans = tidy_spans(flatten(words, out));
                if !spans_blank(&spans) {
                    out.push(Block::Heading(level, spans));
                }
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside" | "figure" | "figcaption" | "center" | "form" | "fieldset" | "details" | "summary" | "address" | "body" | "html" | "dd" | "dt" | "tbody" | "thead" | "tfoot" => {
                flush(cur, out);
                // (a term of a definition list is its own bold line)
                let s = if name == "dt" { Style { bold: true, ..style.clone() } } else { style.clone() };
                html_blocks(&e.kids, out, &s, pre, cx);
            }
            "dl" => {
                flush(cur, out);
                html_blocks(&e.kids, out, style, pre, cx);
            }
            "ul" | "ol" => {
                flush(cur, out);
                let ordered = name == "ol";
                // (a countdown begins at the number of its items: `<ol reversed>`)
                let back = ordered && e.attr("reversed").is_some();
                let count = || e.kids.iter().filter(|k| matches!(k, Node::El(li) if li.name == "li")).count() as u32;
                let number = |s: &str| s.trim().parse::<u32>().ok();
                let mut start = e.attr("start").and_then(number).unwrap_or_else(|| if back { count() } else { 1 });
                let mut next = start;
                let mut items = Vec::new();
                for k in &e.kids {
                    if let Node::El(li) = k {
                        if li.name == "li" {
                            // (a list of the model counts on by one. An item whose number is another one begins a new list: issue #8665)
                            next = li.attr("value").and_then(number).unwrap_or(next);
                            if ordered && next != start.saturating_add(items.len() as u32) {
                                if !items.is_empty() {
                                    out.push(Block::List { ordered, start, items: std::mem::take(&mut items) });
                                }
                                start = next;
                            }
                            next = if back { next.saturating_sub(1) } else { next.saturating_add(1) };
                            let mut inner = Vec::new();
                            html_blocks(&li.kids, &mut inner, style, pre, cx);
                            items.push(inner);
                        } else {
                            // (a list directly inside a list, as pages do it: a sub-list of the item before)
                            let mut inner = Vec::new();
                            html_blocks(std::slice::from_ref(k), &mut inner, style, pre, cx);
                            match items.last_mut() {
                                Some(last) => last.extend(inner),
                                None => items.push(inner),
                            }
                        }
                    }
                }
                if !items.is_empty() {
                    out.push(Block::List { ordered, start, items });
                }
            }
            "pre" => {
                flush(cur, out);
                let mut text = String::new();
                html_text(&e.kids, &mut text);
                let text = text.trim_matches('\n').trim_end().to_string();
                if !text.trim().is_empty() {
                    out.push(Block::Code(text));
                }
            }
            "blockquote" => {
                flush(cur, out);
                let mut inner = Vec::new();
                html_blocks(&e.kids, &mut inner, style, pre, cx);
                if !inner.is_empty() {
                    out.push(Block::Quote(inner));
                }
            }
            "hr" => {
                flush(cur, out);
                out.push(Block::Rule);
            }
            "table" => {
                flush(cur, out);
                for k in &e.kids {
                    if let Node::El(c) = k {
                        if c.name == "caption" {
                            html_blocks(&c.kids, out, style, pre, cx);
                        }
                    }
                }
                let mut pictures = Vec::new();
                out.extend(html_table(e, style, &mut pictures, cx));
                out.extend(pictures);
            }
            // a list item outside a list, or a table part outside a table: as a paragraph
            "li" | "tr" | "td" | "th" | "caption" => {
                flush(cur, out);
                html_blocks(&e.kids, out, style, pre, cx);
            }
            // (a page can bring the brackets around a reading itself, in `<rp>`)
            "rt" if !nodes.iter().any(|n| matches!(n, Node::El(e) if e.name == "rp")) => {
                let mut words = String::new();
                html_text(&e.kids, &mut words);
                cur.push(style.span(&reading(&words)));
            }
            _ => html_run(&e.kids, out, cur, style, pre, cx),
        }
    }
}

/// The most empty cells the merged ones of a web page's table are given: each may say it covers a thousand columns and rows, and a
/// small page full of such cells must not fill the memory.
const MAX_COVERED: usize = 200_000;

/// Puts an empty cell in each column from the end of `cells` on that a cell of a row above covers, while there is `room`.
fn skip_covered(covered: &mut [usize], cells: &mut Vec<Vec<Span>>, room: &mut usize) {
    while let Some(rows) = covered.get_mut(cells.len()).filter(|rows| **rows > 0 && *room > 0) {
        *rows -= 1;
        *room -= 1;
        cells.push(Vec::new());
    }
}

fn html_table(table: &El, style: &Style, pictures: &mut Vec<Block>, cx: &mut HtmlCx) -> Option<Block> {
    fn rows_of<'a>(el: &'a El, out: &mut Vec<&'a El>, in_head: &mut bool, head_rows: &mut usize) {
        for k in &el.kids {
            if let Node::El(c) = k {
                match c.name.as_str() {
                    "tr" => out.push(c),
                    "thead" => {
                        let before = out.len();
                        rows_of(c, out, in_head, head_rows);
                        *head_rows += out.len() - before;
                    }
                    // (and what a page wraps around rows: a `<form>`, a `<div>`; a browser shows the rows all the same)
                    name if name != "table" && !SKIP.contains(&name) => rows_of(c, out, in_head, head_rows),
                    _ => {}
                }
            }
        }
    }
    // the cells of a row, those inside such a wrapper too
    fn cells_of<'a>(el: &'a El, out: &mut Vec<&'a El>) {
        for k in &el.kids {
            if let Node::El(c) = k {
                match c.name.as_str() {
                    "td" | "th" => out.push(c),
                    name if name != "table" && !SKIP.contains(&name) => cells_of(c, out),
                    _ => {}
                }
            }
        }
    }
    let (mut rows_el, mut in_head, mut head_rows) = (Vec::new(), false, 0usize);
    rows_of(table, &mut rows_el, &mut in_head, &mut head_rows);
    let mut rows = Vec::new();
    // column → the rows below that a cell above still covers
    let mut covered: Vec<usize> = Vec::new();
    let mut room = MAX_COVERED;
    let mut first_all_th = false;
    for (i, tr) in rows_el.iter().enumerate() {
        let mut cells = Vec::new();
        let mut all_th = true;
        let mut cells_el = Vec::new();
        cells_of(tr, &mut cells_el);
        for c in cells_el {
            all_th &= c.name == "th";
            if c.attr("colspan").is_some_and(|v| v.trim() != "1") || c.attr("rowspan").is_some_and(|v| v.trim() != "1") {
                cx.lost.other("merged table cells are shown as single cells");
            }
            let mut inner = Vec::new();
            html_blocks(&c.kids, &mut inner, style, false, cx);
            // (the cells after a merged one stay in their column, in its row and in those it reaches down into)
            skip_covered(&mut covered, &mut cells, &mut room);
            let span = |name: &str| c.attr(name).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 1000);
            let (wide, down) = (span("colspan").min(room + 1), span("rowspan"));
            room -= wide - 1;
            let col = cells.len();
            cells.push(tidy_spans(flatten(inner, pictures)));
            cells.resize(col + wide, Vec::new());
            covered.resize(covered.len().max(col + wide), 0);
            covered[col..col + wide].fill(down - 1);
        }
        if i == 0 {
            first_all_th = all_th && !cells.is_empty();
        }
        if !cells.is_empty() {
            skip_covered(&mut covered, &mut cells, &mut room);
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return None;
    }
    Some(Block::Table { rows, header: head_rows > 0 || first_all_th })
}

// ---------------------------------------------------------------------------------------------------------------------------
// DOCX
// ---------------------------------------------------------------------------------------------------------------------------

struct DocxCx {
    zip: Zip,
    /// relationship id → (target, external); one that is not external is a file of the container
    rels: HashMap<String, (String, bool)>,
    /// style id → (name lower-case, outline level from its paragraph properties)
    styles: HashMap<String, String>,
    /// style id → the list its paragraphs belong to ("List Bullet": the numbering is in the style, not in the paragraph)
    style_nums: HashMap<String, (String, u32)>,
    /// character style id → how it makes words look ("Strong" is bold)
    word_styles: HashMap<String, Style>,
    /// numId → abstractNumId, and (abstractNumId, level) → (numFmt, start)
    nums: HashMap<String, String>,
    levels: HashMap<(String, u32), (String, u32)>,
    /// (numId, level) → the number that numbering begins with again, whatever the lists before it counted (`startOverride`)
    restarts: HashMap<(String, u32), u32>,
    /// The numberings met so far, and (abstractNumId, level) → the number the next item has
    begun: std::collections::HashSet<String>,
    next: HashMap<(String, u32), u32>,
    lost: Lost,
}

pub fn docx(bytes: &[u8]) -> anyhow::Result<Document> {
    let zip = open_zip(bytes)?;
    let mut cx = DocxCx { zip, rels: HashMap::new(), styles: HashMap::new(), style_nums: HashMap::new(), word_styles: HashMap::new(), nums: HashMap::new(), levels: HashMap::new(), restarts: HashMap::new(), begun: Default::default(), next: HashMap::new(), lost: Lost::default() };
    if zip_read(&mut cx.zip, "EncryptedPackage").is_some() || zip_read(&mut cx.zip, "\u{6}DataSpaces/DataSpaceMap").is_some() {
        bail!("the document is protected with a password");
    }
    // (the container says which file holds the text: Word on Office 365 can name it `word/document2.xml`, issue #8594)
    let named = zip_text(&mut cx.zip, "_rels/.rels").and_then(|r| {
        let d = xml(&r).ok()?;
        let main = d.descendants().find(|n| is_el(*n, "Relationship") && attr(*n, "Type").is_some_and(|t| t.ends_with("/officeDocument")))?;
        Some(resolve_in_zip("", attr(main, "Target")?))
    });
    let main_name = named.filter(|name| cx.zip.index_for_name(name).is_some()).unwrap_or_else(|| "word/document.xml".to_string());
    let main = zip_text(&mut cx.zip, &main_name).context("this is not a Word document (word/document.xml is missing)")?;
    // the files that go with the text (its styles, its lists) have a number in their names then too
    let mut parts: HashMap<String, String> = HashMap::new();
    let (folder, name) = main_name.rsplit_once('/').unwrap_or(("", &main_name));
    if let Some(r) = zip_text(&mut cx.zip, format!("{folder}/_rels/{name}.rels").trim_start_matches('/')) {
        if let Ok(d) = xml(&r) {
            for n in d.descendants().filter(|n| is_el(*n, "Relationship")) {
                if let (Some(id), Some(target)) = (attr(n, "Id"), attr(n, "Target")) {
                    let external = attr(n, "TargetMode") == Some("External");
                    let target = if external { target.to_string() } else { resolve_in_zip(&main_name, target) };
                    if let Some(kind) = attr(n, "Type").and_then(|t| t.rsplit('/').next()) {
                        parts.insert(kind.to_string(), target.clone());
                    }
                    cx.rels.insert(id.to_string(), (target, external));
                }
            }
        }
    }
    let part = |kind: &str| parts.get(kind).cloned().unwrap_or_else(|| format!("word/{kind}.xml"));
    if let Some(s) = zip_text(&mut cx.zip, &part("styles")) {
        if let Ok(d) = xml(&s) {
            // style id → (the style it is based on, its own outline level: 9 is body text)
            let mut bases: HashMap<String, (String, Option<u8>)> = HashMap::new();
            // style id → the list and the level its own paragraph properties name
            let mut own_nums: HashMap<String, (Option<String>, Option<u32>)> = HashMap::new();
            for st in d.descendants().filter(|n| is_el(*n, "style")) {
                let id = attr(st, "styleId").unwrap_or("");
                let name = st.children().find(|c| is_el(*c, "name")).and_then(|c| attr(c, "val")).unwrap_or("");
                cx.styles.insert(id.to_string(), name.to_ascii_lowercase());
                let base = st.children().find(|c| is_el(*c, "basedOn")).and_then(|c| attr(c, "val")).unwrap_or("");
                let level = st.children().find(|c| is_el(*c, "pPr")).and_then(|p| p.children().find(|c| is_el(*c, "outlineLvl"))).and_then(|c| attr(c, "val")).and_then(|v| v.parse().ok());
                bases.insert(id.to_string(), (base.to_string(), level));
                if let Some(np) = st.children().find(|c| is_el(*c, "pPr")).and_then(|p| p.children().find(|c| is_el(*c, "numPr"))) {
                    let num = np.children().find(|c| is_el(*c, "numId")).and_then(|c| attr(c, "val"));
                    let lvl = np.children().find(|c| is_el(*c, "ilvl")).and_then(|c| attr(c, "val")).and_then(|v| v.parse().ok());
                    own_nums.insert(id.to_string(), (num.map(String::from), lvl));
                }
            }
            // (a style based on a list style is a list too, unless it names another numbering or 0)
            for start in bases.keys() {
                let (mut at, mut num, mut lvl) = (start, None, None);
                // (a file may base two styles on each other)
                for _ in 0..16 {
                    if let Some((n, l)) = own_nums.get(at) {
                        num = num.or(n.as_ref());
                        lvl = lvl.or(*l);
                    }
                    let Some((base, _)) = bases.get(at) else { break };
                    at = base;
                }
                if let Some(num) = num {
                    cx.style_nums.insert(start.clone(), (num.clone(), lvl.unwrap_or(0)));
                }
            }
            // (the look of words is in their style alone when they were given one, with nothing beside it in the paragraph: issue #8593)
            for st in d.descendants().filter(|n| is_el(*n, "style") && attr(*n, "type") == Some("character")) {
                let mut looks = Vec::new();
                let mut at = Some(st);
                // (a file may base two styles on each other)
                while let Some(s) = at.filter(|_| looks.len() < 16) {
                    looks.push(s.children().find(|c| is_el(*c, "rPr")));
                    let base = s.children().find(|c| is_el(*c, "basedOn")).and_then(|c| attr(c, "val"));
                    at = base.and_then(|b| d.descendants().find(|n| is_el(*n, "style") && attr(*n, "styleId") == Some(b)));
                }
                let mut look = Style::default();
                looks.into_iter().rev().flatten().for_each(|rpr| docx_look(rpr, &mut look));
                cx.word_styles.insert(attr(st, "styleId").unwrap_or("").to_string(), look);
            }
            // (a style of the user's own that is a heading through its base or its outline level is read under a heading's name)
            let own: Vec<(String, u8)> = bases.keys().filter_map(|id| Some((id.clone(), inherited_heading(id, &bases, &cx.styles)?))).collect();
            for (id, level) in own {
                cx.styles.insert(id, format!("heading {level}"));
            }
        }
    }
    if let Some(s) = zip_text(&mut cx.zip, &part("numbering")) {
        if let Ok(d) = xml(&s) {
            for a in d.descendants().filter(|n| is_el(*n, "abstractNum")) {
                let aid = attr(a, "abstractNumId").unwrap_or("").to_string();
                for l in a.children().filter(|c| is_el(*c, "lvl")) {
                    let ilvl = attr(l, "ilvl").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let fmt = l.children().find(|c| is_el(*c, "numFmt")).and_then(|c| attr(c, "val")).unwrap_or("decimal");
                    // (one whose mark is empty shows none: `NO_MARK`. Without its text, a picture can be the mark)
                    let blank = l.children().find(|c| is_el(*c, "lvlText")).and_then(|c| attr(c, "val")).is_some_and(|v| v.trim().is_empty());
                    let blank = blank && matches!(fmt, "bullet" | "none") && !l.children().any(|c| is_el(c, "lvlPicBulletId"));
                    let fmt = if blank { NO_MARK } else { fmt }.to_string();
                    let start = l.children().find(|c| is_el(*c, "start")).and_then(|c| attr(c, "val")).and_then(|v| v.parse().ok()).unwrap_or(1);
                    cx.levels.insert((aid.clone(), ilvl), (fmt, start));
                }
            }
            // (a numbering made from a list style holds no levels: they are with the one that says it defines that style)
            let link = |a: roxmltree::Node<'_, '_>, name: &str| a.children().find(|c| is_el(*c, name)).and_then(|c| attr(c, "val")).map(String::from);
            let abstracts: Vec<_> = d.descendants().filter(|n| is_el(*n, "abstractNum")).map(|a| (attr(a, "abstractNumId").unwrap_or(""), link(a, "styleLink"), link(a, "numStyleLink"))).collect();
            for (aid, _, wanted) in abstracts.iter().filter(|(_, _, wanted)| wanted.is_some()) {
                let Some((from, _, _)) = abstracts.iter().find(|(_, defines, _)| defines == wanted) else { continue };
                let levels: Vec<_> = cx.levels.iter().filter(|((of, _), _)| of == from).map(|((_, ilvl), level)| (*ilvl, level.clone())).collect();
                for (ilvl, level) in levels {
                    cx.levels.insert((aid.to_string(), ilvl), level);
                }
            }
            for n in d.descendants().filter(|n| is_el(*n, "num")) {
                let id = attr(n, "numId").unwrap_or("").to_string();
                for o in n.children().filter(|c| is_el(*c, "lvlOverride")) {
                    let level = attr(o, "ilvl").and_then(|v| v.parse().ok()).unwrap_or(0);
                    if let Some(first) = o.children().find(|c| is_el(*c, "startOverride")).and_then(|c| attr(c, "val")).and_then(|v| v.parse().ok()) {
                        cx.restarts.insert((id.clone(), level), first);
                    }
                }
                if let Some(a) = n.children().find(|c| is_el(*c, "abstractNumId")).and_then(|c| attr(c, "val")) {
                    cx.nums.insert(id, a.to_string());
                }
            }
        }
    }
    let doc = xml(&main)?;
    let body = doc.descendants().find(|n| is_el(*n, "body")).context("the document has no body")?;
    let mut blocks = Vec::new();
    docx_body(body, &mut blocks, &mut cx);
    trim_code(&mut blocks);
    // what the model does not hold
    if let Some(f) = zip_text(&mut cx.zip, &part("footnotes")) {
        if let Ok(d) = xml(&f) {
            let real = d.descendants().any(|n| is_el(n, "footnote") && attr(n, "type").is_none() && n.descendants().any(|t| is_el(t, "t") && t.text().is_some_and(|x| !x.trim().is_empty())));
            cx.lost.footnotes |= real;
        }
    }
    if let Some(f) = zip_text(&mut cx.zip, &part("endnotes")) {
        if let Ok(d) = xml(&f) {
            let real = d.descendants().any(|n| is_el(n, "endnote") && attr(n, "type").is_none() && n.descendants().any(|t| is_el(t, "t") && t.text().is_some_and(|x| !x.trim().is_empty())));
            cx.lost.footnotes |= real;
        }
    }
    let names: Vec<String> = (0..cx.zip.len()).filter_map(|i| cx.zip.name_for_index(i).and_then(Result::ok).map(|c| c.into_owned())).collect();
    let mut hf = false;
    for n in names.iter().filter(|n| n.starts_with("word/header") || n.starts_with("word/footer")) {
        if let Some(t) = zip_text(&mut cx.zip, n) {
            if let Ok(d) = xml(&t) {
                hf |= d.descendants().any(|x| is_el(x, "t") && x.text().is_some_and(|v| !v.trim().is_empty()));
            }
        }
    }
    if hf {
        cx.lost.other("headers and footers are not carried");
    }
    if zip_text(&mut cx.zip, &part("comments")).is_some_and(|t| t.contains("<w:comment ")) {
        cx.lost.other("comments are not carried");
    }
    // the page the document was set on: the last section properties in the body carry its size, and Word
    // writes a landscape page wider than it is tall with the orientation named beside it (issue 4060)
    let landscape = doc.descendants().filter(|n| is_el(*n, "pgSz")).last().is_some_and(|pg| {
        let w = attr(pg, "w").and_then(|v| v.parse::<u64>().ok());
        let h = attr(pg, "h").and_then(|v| v.parse::<u64>().ok());
        attr(pg, "orient") == Some("landscape") || matches!((w, h), (Some(w), Some(h)) if w > h)
    });
    let title = zip_text(&mut cx.zip, "docProps/core.xml")
        .and_then(|t| xml(&t).ok().and_then(|d| d.descendants().find(|n| is_el(*n, "title")).and_then(|n| n.text().map(|s| s.trim().to_string()))))
        .unwrap_or_default();
    Ok(Document { title, blocks, landscape, notes: cx.lost.into_notes() })
}

/// The `numFmt` of a list level whose paragraphs have no dot and no number in front of them.
const NO_MARK: &str = "";

/// A list being built while paragraphs of a list go by.
struct ListBuild {
    level: u32,
    ordered: bool,
    start: u32,
    items: Vec<Vec<Block>>,
}

fn close_lists(stack: &mut Vec<ListBuild>, down_to: usize, out: &mut Vec<Block>) {
    while stack.len() > down_to {
        let l = stack.pop().unwrap();
        let block = Block::List { ordered: l.ordered, start: l.start, items: l.items };
        match stack.last_mut() {
            Some(parent) => match parent.items.last_mut() {
                Some(item) => item.push(block),
                None => parent.items.push(vec![block]),
            },
            None => out.push(block),
        }
    }
}

fn docx_body(body: roxmltree::Node<'_, '_>, out: &mut Vec<Block>, cx: &mut DocxCx) {
    let mut lists: Vec<ListBuild> = Vec::new();
    docx_children(body, out, &mut lists, cx);
    close_lists(&mut lists, 0, out);
}

fn docx_children(parent: roxmltree::Node<'_, '_>, out: &mut Vec<Block>, lists: &mut Vec<ListBuild>, cx: &mut DocxCx) {
    for n in parent.children().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "p" => docx_paragraph(n, out, lists, cx),
            "tbl" => {
                close_lists(lists, 0, out);
                let mut pictures = Vec::new();
                out.extend(docx_table(n, &mut pictures, cx));
                out.extend(pictures);
            }
            "sdt" => {
                if let Some(c) = n.children().find(|c| is_el(*c, "sdtContent")) {
                    docx_children(c, out, lists, cx);
                }
            }
            "customXml" | "ins" | "smartTag" => docx_children(n, out, lists, cx),
            _ => {}
        }
    }
}

fn docx_paragraph(p: roxmltree::Node<'_, '_>, out: &mut Vec<Block>, lists: &mut Vec<ListBuild>, cx: &mut DocxCx) {
    let ppr = p.children().find(|c| is_el(*c, "pPr"));
    let style_id = ppr.and_then(|x| x.children().find(|c| is_el(*c, "pStyle"))).and_then(|c| attr(c, "val")).unwrap_or("");
    let style_name = cx.styles.get(style_id).map_or("", String::as_str);
    let sid: std::borrow::Cow<'_, str> = if style_id.bytes().any(|b| b.is_ascii_uppercase()) { style_id.to_ascii_lowercase().into() } else { style_id.into() };
    let sid: &str = &sid;
    let outline = ppr.and_then(|x| x.children().find(|c| is_el(*c, "outlineLvl"))).and_then(|c| attr(c, "val")).and_then(|v| v.parse::<u8>().ok());
    let heading = heading_level(sid, style_name).or(outline.filter(|l| *l < 9).map(|l| l + 1));
    let code_style = ["code", "source", "preformatted", "html preformatted", "macro", "plain text"].iter().any(|k| style_name.contains(k)) && !style_name.contains("heading");
    let quote_style = style_name == "quote" || style_name == "intense quote" || sid == "quote" || sid == "blocktext";
    let num = ppr.and_then(|x| x.children().find(|c| is_el(*c, "numPr")));
    let style_num = cx.style_nums.get(style_id).cloned();
    // (what the paragraph does not say itself is its style's: Word writes the level alone beside a list style)
    let own = |name: &str| num.and_then(|np| np.children().find(|c| is_el(*c, name))).and_then(|c| attr(c, "val"));
    let num_id = own("numId").map(String::from).or_else(|| style_num.as_ref().map(|(id, _)| id.clone()));
    let ilvl = own("ilvl").and_then(|v| v.parse::<u32>().ok()).or(style_num.map(|(_, lvl)| lvl)).unwrap_or(0);
    let mut spans = Vec::new();
    let mut images = Vec::new();
    docx_runs(p, &Style::default(), &mut spans, &mut images, cx);
    // (a line of code keeps its indent, and an empty one between two others its place; only a code
    // paragraph pays for its text joined up)
    let code_line = if code_style { spans_code(&spans) } else { String::new() };
    let spans = tidy_spans(merge_spans(spans));
    // the paragraph's text, then its pictures
    let list_info = num_id.filter(|id| id != "0").map(|id| {
        let aid = cx.nums.get(&id).cloned().unwrap_or_default();
        let (fmt, start) = cx.levels.get(&(aid.clone(), ilvl)).cloned().unwrap_or(("bullet".to_string(), 1));
        (fmt, start, id, aid)
    });
    // (Pandoc writes the second paragraph of a list item as one of a list without marks: it goes on in the item above, issue #8664)
    let goes_on = heading.is_none() && list_info.as_ref().is_some_and(|(fmt, ..)| fmt == NO_MARK);
    if let (Some((fmt, start, id, aid)), None, false) = (list_info, heading, goes_on) {
        let ordered = !matches!(fmt.as_str(), "bullet" | "none");
        // (a number stands on the page without words too: the "No." column of a table, issue #8737)
        if spans_blank(&spans) && images.is_empty() && !ordered {
            return;
        }
        // the number Word shows: a list goes on counting after the paragraphs between its items, and a deeper level begins anew
        if cx.begun.insert(id.clone()) {
            for ((_, level), first) in cx.restarts.iter().filter(|((of, _), _)| *of == id) {
                cx.next.insert((aid.clone(), *level), *first);
            }
        }
        cx.next.retain(|(of, level), _| *of != aid || *level <= ilvl);
        let next = cx.next.entry((aid, ilvl)).or_insert(start);
        let number = *next;
        *next = next.saturating_add(1);
        // adjust the stack to this level
        while lists.last().is_some_and(|l| l.level > ilvl) {
            let n = lists.len() - 1;
            close_lists(lists, n, out);
        }
        if lists.last().is_some_and(|l| l.level == ilvl && (l.ordered != ordered || ordered && l.start.saturating_add(l.items.len() as u32) != number)) {
            let n = lists.len() - 1;
            close_lists(lists, n, out);
        }
        if lists.last().is_none_or(|l| l.level < ilvl) {
            lists.push(ListBuild { level: ilvl, ordered, start: number, items: Vec::new() });
        }
        let mut item = Vec::new();
        if !spans_blank(&spans) {
            item.push(Block::Para(spans));
        }
        item.extend(images.into_iter().map(Block::Image));
        lists.last_mut().unwrap().items.push(item);
        return;
    }
    let stay = if goes_on { lists.iter().take_while(|l| l.level <= ilvl).count() } else { 0 };
    close_lists(lists, stay, out);
    let out = lists.last_mut().and_then(|l| l.items.last_mut()).unwrap_or(out);
    if spans_blank(&spans) {
        if let (true, true, Some(Block::Code(prev))) = (code_style, images.is_empty(), out.last_mut()) {
            prev.push('\n');
        }
        if images.is_empty() && docx_rule(p) {
            out.push(Block::Rule);
        }
        out.extend(images.into_iter().map(Block::Image));
        return;
    }
    if let Some(level) = heading {
        out.push(Block::Heading(level.clamp(1, 6), spans));
    } else if code_style {
        // (consecutive code paragraphs are one block)
        match out.last_mut() {
            Some(Block::Code(prev)) => {
                prev.push('\n');
                prev.push_str(&code_line);
            }
            _ => out.push(Block::Code(code_line)),
        }
    } else if quote_style {
        out.push(Block::Quote(vec![Block::Para(spans)]));
    } else {
        out.push(Block::Para(spans));
    }
    out.extend(images.into_iter().map(Block::Image));
}

/// Whether the paragraph `p`, which has no words, is a horizontal line (issue #8668). Word's "Horizontal Line", Google Docs and Pandoc
/// write one as a flat shape with `o:hr`, our own writer as an empty paragraph with a border.
fn docx_rule(p: roxmltree::Node<'_, '_>) -> bool {
    let shape = p.descendants().filter(|n| is_el(*n, "rect") || is_el(*n, "shape")).any(|n| matches!(attr(n, "hr"), Some("t" | "true" | "1")));
    let borders = p.children().find(|c| is_el(*c, "pPr")).and_then(|x| x.children().find(|c| is_el(*c, "pBdr")));
    let side = |names: &[&str]| borders.is_some_and(|b| b.children().any(|c| names.contains(&c.tag_name().name()) && !matches!(attr(c, "val"), None | Some("nil" | "none"))));
    // (a border on every side is a box)
    shape || side(&["top", "bottom"]) && !side(&["left", "right"])
}

/// The heading level of a style: its name's, its outline level, or that of the style it is based on ("Chapter", based on "Heading 1").
fn inherited_heading(style_id: &str, bases: &HashMap<String, (String, Option<u8>)>, names: &HashMap<String, String>) -> Option<u8> {
    let mut id = style_id;
    // (a file may base two styles on each other)
    for _ in 0..16 {
        if let Some(level) = heading_level(&id.to_ascii_lowercase(), names.get(id).map_or("", String::as_str)) {
            return Some(level);
        }
        let (base, level) = bases.get(id)?;
        if let Some(l) = level {
            return (*l < 9).then(|| (*l + 1).min(6));
        }
        id = base;
    }
    None
}

fn heading_level(style_id_lower: &str, name_lower: &str) -> Option<u8> {
    for s in [name_lower, style_id_lower] {
        if s == "title" {
            return Some(1);
        }
        let digits = s.strip_prefix("heading").map(|r| r.trim());
        if let Some(d) = digits.and_then(|d| d.parse::<u8>().ok()) {
            return Some(d.clamp(1, 6));
        }
    }
    None
}

/// The whole address of a link of a Word file. Word keeps what stands after the `#`, the place on the page, apart from the rest
/// (issue #8666).
fn link_to(address: String, place: Option<&str>) -> String {
    match place {
        Some(place) if !place.is_empty() && !address.contains('#') => format!("{address}#{place}"),
        _ => address,
    }
}

/// Changes `s` by the properties of a run or of a character style.
fn docx_look(rpr: roxmltree::Node<'_, '_>, s: &mut Style) {
    let on = |name: &str| rpr.children().find(|c| is_el(*c, name)).map(|c| !matches!(attr(c, "val"), Some("0" | "false" | "off")));
    s.bold = on("b").unwrap_or(s.bold);
    s.italic = on("i").unwrap_or(s.italic);
    s.strike = on("strike").into_iter().chain(on("dstrike")).reduce(|a, b| a || b).unwrap_or(s.strike);
    match rpr.children().find(|c| is_el(*c, "vertAlign")).and_then(|c| attr(c, "val")) {
        Some("superscript") => s.level = Level::Above,
        Some("subscript") => s.level = Level::Below,
        Some("baseline") => s.level = Level::Line,
        _ => {}
    }
    if let Some(f) = rpr.children().find(|c| is_el(*c, "rFonts")) {
        let font = attr(f, "ascii").unwrap_or("").to_ascii_lowercase();
        if font.contains("consolas") || font.contains("courier") || font.contains("mono") {
            s.code = true;
        }
    }
}

fn docx_runs(parent: roxmltree::Node<'_, '_>, style: &Style, spans: &mut Vec<Span>, images: &mut Vec<Image>, cx: &mut DocxCx) {
    // a field's instruction, read as the runs go by (a HYPERLINK field carries a link too)
    let mut instr = String::new();
    let mut in_instr = false;
    let mut field_link: Option<String> = None;
    for n in parent.children().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "r" => {
                let mut s = style.clone();
                let mut hidden = false;
                if field_link.is_some() {
                    s.link = field_link.clone();
                }
                if let Some(rpr) = n.children().find(|c| is_el(*c, "rPr")) {
                    let on = |name: &str| rpr.children().find(|c| is_el(*c, name)).is_some_and(|c| !matches!(attr(c, "val"), Some("0" | "false" | "off")));
                    hidden = on("vanish");
                    let named = rpr.children().find(|c| is_el(*c, "rStyle")).and_then(|c| attr(c, "val")).and_then(|id| cx.word_styles.get(id));
                    if let Some(look) = named {
                        s = Style { link: s.link, ..look.clone() };
                    }
                    docx_look(rpr, &mut s);
                }
                for c in n.children().filter(|c| c.is_element()) {
                    match c.tag_name().name() {
                        // (text the writer hid: Word neither shows nor prints it)
                        "t" | "tab" | "br" | "cr" | "noBreakHyphen" | "sym" | "ruby" | "drawing" | "pict" | "object" if hidden => {}
                        "sym" => match attr(c, "char").and_then(|v| u32::from_str_radix(v, 16).ok()).and_then(|code| symbol_char(attr(c, "font").unwrap_or(""), code)) {
                            Some(sign) => spans.push(s.span(&sign.to_string())),
                            None => cx.lost.other("some characters of a symbol font are not carried"),
                        },
                        "t" => {
                            if let Some(t) = c.text() {
                                spans.push(s.span(t));
                            }
                        }
                        "tab" => spans.push(s.span("    ")),
                        "br" | "cr" => {
                            // (words may stand on both sides of a page break. One before the first of them says nothing: issue #8669)
                            if attr(c, "type") != Some("page") || !spans_blank(spans) {
                                spans.push(Span::line_break());
                            }
                        }
                        "noBreakHyphen" => spans.push(s.span("-")),
                        // (a word with its reading above it: Word keeps both in here, the word as runs of its own)
                        "ruby" => {
                            let part = |name: &str| c.children().find(|x| is_el(*x, name));
                            if let Some(word) = part("rubyBase") {
                                docx_runs(word, &s, spans, images, cx);
                            }
                            let words: String = part("rt").into_iter().flat_map(|x| x.descendants()).filter(|x| is_el(*x, "t")).filter_map(|x| x.text()).collect();
                            spans.push(s.span(&reading(&words)));
                        }
                        "instrText" => {
                            if let Some(t) = c.text() {
                                instr.push_str(t);
                            }
                        }
                        "fldChar" => match attr(c, "fldCharType") {
                            Some("begin") => {
                                if let Some(choice) = form_choice(c).filter(|_| !hidden) {
                                    spans.push(s.span(&choice));
                                }
                                instr.clear();
                                in_instr = true;
                            }
                            Some("separate") => {
                                in_instr = false;
                                let t = instr.trim();
                                if t.get(..9).is_some_and(|f| f.eq_ignore_ascii_case("HYPERLINK")) {
                                    let url = t[9..].trim().trim_matches('"').trim().to_string();
                                    let url = url.split('"').next().unwrap_or("").to_string();
                                    let place = t.split_once("\\l ").and_then(|(_, p)| p.trim_start().trim_start_matches('"').split('"').next());
                                    // (a link to a place in the document itself names no address: its switch comes first)
                                    if !url.is_empty() && !url.starts_with('\\') {
                                        field_link = Some(link_to(url, place));
                                    }
                                }
                            }
                            Some("end") => {
                                in_instr = false;
                                field_link = None;
                            }
                            _ => {}
                        },
                        "drawing" | "pict" | "object" => docx_picture(c, images, cx),
                        // (Word writes a group of pictures or a text box twice, for itself and for older programs: one is read)
                        "AlternateContent" => {
                            let one = c.children().find(|x| is_el(*x, "Choice")).or_else(|| c.children().find(|x| is_el(*x, "Fallback")));
                            for d in one.into_iter().flat_map(|x| x.children()) {
                                match d.tag_name().name() {
                                    "drawing" | "pict" | "object" => docx_picture(d, images, cx),
                                    // (an emoji is named by its number)
                                    "symEx" if !hidden => {
                                        if let Some(emoji) = attr(d, "char").and_then(|v| u32::from_str_radix(v, 16).ok()).and_then(char::from_u32) {
                                            spans.push(s.span(&emoji.to_string()));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let _ = in_instr;
            }
            "hyperlink" => {
                let mut s = style.clone();
                if let Some((target, true)) = attr(n, "id").and_then(|id| cx.rels.get(id)).cloned() {
                    s.link = Some(link_to(target, attr(n, "anchor")));
                }
                docx_runs(n, &s, spans, images, cx);
            }
            // (text moved while changes were tracked stands where it is now, `moveTo`; `moveFrom` is where it was)
            "ins" | "moveTo" | "smartTag" | "sdt" | "fldSimple" | "customXml" | "dir" | "bdo" => {
                let mut target = n;
                if n.tag_name().name() == "sdt" {
                    if let Some(c) = n.children().find(|c| is_el(*c, "sdtContent")) {
                        target = c;
                    }
                }
                docx_runs(target, style, spans, images, cx);
            }
            // (one that stands on a line of its own on the page does here too)
            "oMath" | "oMathPara" => {
                let own_line = n.tag_name().name() == "oMathPara";
                // (Word has the break beside such an equation in the file already)
                let end_line = |spans: &mut Vec<Span>| {
                    if own_line && spans.last().is_some_and(|s| s.text != "\n") {
                        spans.push(Span::line_break());
                    }
                };
                end_line(spans);
                spans.extend(crate::equation::equation_spans(n, &style.span("")));
                end_line(spans);
            }
            _ => {}
        }
    }
}

/// What a box to tick or a list to pick from shows in a form made with Word's older fields. Word draws it from the field's own data,
/// there is no text of it in the document (issue #8636).
fn form_choice(field: roxmltree::Node<'_, '_>) -> Option<String> {
    let data = field.children().find(|c| is_el(*c, "ffData"))?;
    let part = |of: roxmltree::Node<'_, '_>, name: &str| of.children().find(|c| is_el(*c, name)).map(|c| attr(c, "val").unwrap_or("1").to_string());
    for of in data.children() {
        // (what was picked, or what the form begins with)
        let picked = |name: &str| part(of, name).or_else(|| part(of, "default"));
        if is_el(of, "checkBox") {
            let ticked = picked("checked").is_some_and(|v| !matches!(v.as_str(), "0" | "false" | "off"));
            return Some(if ticked { "\u{2612}" } else { "\u{2610}" }.to_string());
        }
        if is_el(of, "ddList") {
            let at = picked("result").and_then(|v| v.parse().ok()).unwrap_or(0);
            return of.children().filter(|c| is_el(*c, "listEntry")).nth(at).and_then(|c| attr(c, "val")).map(String::from);
        }
    }
    None
}

/// The character `w:sym` stands for. A symbol font's numbers are its own (Word writes them from F000 up), so only the signs known
/// for Symbol and Wingdings are given; another font's number is the character's own.
fn symbol_char(font: &str, code: u32) -> Option<char> {
    let byte = if (0xF000..=0xF0FF).contains(&code) { code - 0xF000 } else { code };
    let pick = |from: &str, to: &str| from.chars().position(|f| u32::from(f) == byte).and_then(|i| to.chars().nth(i));
    match font {
        "Symbol" => pick("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", "ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖαβχδεφγηιϕκλμνοπθρστυϖωξψζ")
            .or_else(|| pick("\u{a2}\u{a3}\u{a5}\u{ab}\u{ac}\u{ad}\u{ae}\u{af}\u{b0}\u{b1}\u{b2}\u{b3}\u{b4}\u{b5}\u{b6}\u{b7}\u{b8}\u{b9}\u{ba}\u{bb}", "′≤∞↔←↑→↓°±″≥×∝∂•÷≠≡≈"))
            .or_else(|| pick("\"$'*-@\u{ce}\u{d1}\u{d5}\u{d6}\u{d7}\u{de}\u{db}\u{e5}\u{f2}", "∀∃∋∗−≅∈∇∏√⋅⇒⇔∑∫"))
            .or_else(|| char::from_u32(byte).filter(|c| " !#%&()+,./0123456789:;<=>?[]_{|}".contains(*c))),
        "Wingdings" => pick("JKLlnoqruv\u{a7}\u{a8}\u{d8}\u{df}\u{e0}\u{e1}\u{e2}\u{e7}\u{e8}\u{f3}\u{fb}\u{fc}\u{fd}\u{fe}", "☺😐☹●■□❑❒◆❖▪◻➢←→↑↓⬅➔⇔✗✓☒☑"),
        "Wingdings 2" | "Wingdings 3" | "Webdings" => None,
        // (a number in the private area means nothing without its font)
        _ => char::from_u32(code).filter(|c| !('\u{e000}'..='\u{f8ff}').contains(c)),
    }
}

fn docx_picture(drawing: roxmltree::Node<'_, '_>, images: &mut Vec<Image>, cx: &mut DocxCx) {
    let mut found = false;
    for d in drawing.descendants().filter(|d| d.is_element()) {
        let name = d.tag_name().name();
        let rid = match name {
            "blip" => attr(d, "embed"),
            "imagedata" => attr(d, "id"),
            _ => None,
        };
        if let Some(rid) = rid {
            found = true;
            let alt = drawing.descendants().find(|x| is_el(*x, "docPr")).and_then(|x| attr(x, "descr")).unwrap_or("");
            let Some((target, external)) = cx.rels.get(rid).cloned() else {
                cx.lost.pictures += 1;
                continue;
            };
            if external {
                cx.lost.remote_pictures += 1;
                continue;
            }
            match zip_read(&mut cx.zip, &target).and_then(|b| image_from_bytes(b, alt)) {
                Some(img) => images.push(img),
                None => cx.lost.pictures += 1,
            }
        }
        if name == "txbxContent" {
            cx.lost.other("the text of text boxes is not carried");
        }
    }
    if !found && drawing.descendants().any(|d| is_el(d, "sp") || is_el(d, "wsp") || is_el(d, "chart") || is_el(d, "shape")) {
        cx.lost.other("drawings, shapes and charts that are not pictures are not carried");
    }
}

/// The most columns one cell is taken to cover (Word's own limit; the number comes from the file).
const MAX_SPAN: usize = 63;

/// The rows of a table or the cells of a row, those inside a content control (a form's field: `sdt`) too, in their order.
fn docx_parts<'a, 'i>(parent: roxmltree::Node<'a, 'i>, name: &str, out: &mut Vec<roxmltree::Node<'a, 'i>>) {
    for c in parent.children().filter(|c| c.is_element()) {
        match c.tag_name().name() {
            n if n == name => out.push(c),
            "sdt" | "sdtContent" | "customXml" => docx_parts(c, name, out),
            _ => {}
        }
    }
}

fn docx_table(tbl: roxmltree::Node<'_, '_>, pictures: &mut Vec<Block>, cx: &mut DocxCx) -> Option<Block> {
    let mut rows = Vec::new();
    let mut header = false;
    let mut trs = Vec::new();
    docx_parts(tbl, "tr", &mut trs);
    for (i, tr) in trs.into_iter().enumerate() {
        if i == 0 {
            header = tr.children().find(|c| is_el(*c, "trPr")).is_some_and(|p| p.children().any(|c| is_el(c, "tblHeader")));
        }
        let mut cells = Vec::new();
        let mut tcs = Vec::new();
        docx_parts(tr, "tc", &mut tcs);
        for tc in tcs {
            if tc.children().find(|c| is_el(*c, "tcPr")).is_some_and(|p| p.children().any(|c| is_el(c, "vMerge") || (is_el(c, "gridSpan") && attr(c, "val") != Some("1")))) {
                cx.lost.other("merged table cells are shown as single cells");
            }
            let mut blocks = Vec::new();
            let mut lists = Vec::new();
            docx_children(tc, &mut blocks, &mut lists, cx);
            close_lists(&mut lists, 0, &mut blocks);
            cells.push(tidy_spans(flatten(blocks, pictures)));
            // (a cell over several columns: the ones after it stay in theirs)
            let span = tc.children().find(|c| is_el(*c, "tcPr")).and_then(|p| p.children().find(|c| is_el(*c, "gridSpan"))).and_then(|c| attr(c, "val"));
            let more = span.and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).clamp(1, MAX_SPAN) - 1;
            cells.resize(cells.len() + more, Vec::new());
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    (!rows.is_empty()).then_some(Block::Table { rows, header })
}

// ---------------------------------------------------------------------------------------------------------------------------
// EPUB
// ---------------------------------------------------------------------------------------------------------------------------

pub fn epub(bytes: &[u8]) -> anyhow::Result<Document> {
    let mut zip = open_zip(bytes)?;
    if let Some(enc) = zip_text(&mut zip, "META-INF/encryption.xml") {
        // (only fonts are scrambled by a book that is not protected)
        let d = xml(&enc)?;
        let protected = d.descendants().filter(|n| is_el(*n, "EncryptionMethod")).any(|n| {
            let a = attr(n, "Algorithm").unwrap_or("");
            !(a.contains("idpf.org/2008/embedding") || a.contains("ns.adobe.com/pdf/enc#RC"))
        });
        if protected {
            bail!("the book is protected (DRM) and cannot be read");
        }
    }
    let container = zip_text(&mut zip, "META-INF/container.xml").context("this is not an EPUB book (META-INF/container.xml is missing)")?;
    let opf_path = {
        let d = xml(&container)?;
        d.descendants().find(|n| is_el(*n, "rootfile")).and_then(|n| attr(n, "full-path")).map(String::from).context("the book names no package file")?
    };
    let opf = zip_text(&mut zip, &opf_path).context("the book's package file is missing")?;
    let d = xml(&opf)?;
    let title = d.descendants().find(|n| is_el(*n, "title")).and_then(|n| n.text()).map(|s| s.trim().to_string()).unwrap_or_default();
    let mut manifest: HashMap<String, (String, String)> = HashMap::new();
    for it in d.descendants().filter(|n| is_el(*n, "item")) {
        if let (Some(id), Some(href)) = (attr(it, "id"), attr(it, "href")) {
            manifest.insert(id.to_string(), (href.to_string(), attr(it, "media-type").unwrap_or("").to_string()));
        }
    }
    let mut chapters: Vec<String> = Vec::new();
    for r in d.descendants().filter(|n| is_el(*n, "itemref")) {
        if attr(r, "linear") == Some("no") {
            continue;
        }
        if let Some((href, mt)) = attr(r, "idref").and_then(|id| manifest.get(id)) {
            if mt.contains("html") || mt.contains("xml") {
                chapters.push(resolve_in_zip(&opf_path, href));
            }
        }
    }
    if chapters.is_empty() {
        bail!("the book has no chapters");
    }
    let mut blocks = Vec::new();
    let mut lost = Lost::default();
    for ch in &chapters {
        let Some(bytes) = zip_read(&mut zip, ch) else { continue };
        let text = crate::text::decode_text(&bytes);
        let tree = parse_html(&text);
        let mut cx = HtmlCx { pictures: Pictures::Zip { zip: &mut zip, file: ch.clone() }, lost: Lost::default() };
        let mut chunk = Vec::new();
        html_blocks(&tree, &mut chunk, &Style::default(), false, &mut cx);
        let l = cx.lost;
        lost.pictures += l.pictures;
        lost.remote_pictures += l.remote_pictures;
        lost.footnotes |= l.footnotes;
        lost.other.extend(l.other);
        blocks.extend(chunk);
    }
    Ok(Document { title, blocks, notes: lost.into_notes(), ..Document::default() })
}

// ---------------------------------------------------------------------------------------------------------------------------
// ODT
// ---------------------------------------------------------------------------------------------------------------------------

struct OdtCx {
    zip: Zip,
    /// text style name → (bold, italic, code, crossed out, level); `None` for what the style does not say
    text_styles: HashMap<String, (Option<bool>, Option<bool>, bool, Option<bool>, Level)>,
    /// The paragraph styles that stand for what was set by hand on a whole paragraph
    own_styles: std::collections::HashSet<String>,
    /// paragraph style names that are code
    code_styles: std::collections::HashSet<String>,
    /// paragraph style name → the style it is based on
    bases: HashMap<String, String>,
    /// (list style name, level from 1) → ordered
    list_styles: HashMap<(String, usize), bool>,
    /// (list style name, level from 1) → the number its lists begin at, and the one a list that goes on begins at
    list_starts: HashMap<(String, usize), u32>,
    list_next: HashMap<(String, usize), u32>,
    lost: Lost,
}

pub fn odt(bytes: &[u8]) -> anyhow::Result<Document> {
    let zip = open_zip(bytes)?;
    let mut cx = OdtCx { zip, text_styles: HashMap::new(), own_styles: Default::default(), code_styles: std::collections::HashSet::new(), bases: HashMap::new(), list_styles: HashMap::new(), list_starts: HashMap::new(), list_next: HashMap::new(), lost: Lost::default() };
    let content = zip_text(&mut cx.zip, "content.xml").context("this is not an OpenDocument text (content.xml is missing)")?;
    if zip_text(&mut cx.zip, "META-INF/manifest.xml").is_some_and(|m| m.contains("manifest:encryption-data")) {
        bail!("the document is protected with a password");
    }
    let doc = xml(&content)?;
    // styles of both files: the document's own, then the styles part
    let styles = zip_text(&mut cx.zip, "styles.xml");
    let style_docs: Vec<&str> = std::iter::once(content.as_str()).chain(styles.as_deref()).collect();
    let mut landscape = false;
    for (part, text) in style_docs.iter().enumerate() {
        let Ok(d) = xml(text) else { continue };
        for st in d.descendants().filter(|n| is_el(*n, "style")) {
            let name = attr(st, "name").unwrap_or("").to_string();
            let props = st.children().find(|c| is_el(*c, "text-properties"));
            let bold = props.and_then(|p| attr(p, "font-weight")).map(|v| v == "bold" || v.parse::<u32>().is_ok_and(|w| w >= 600));
            let italic = props.and_then(|p| attr(p, "font-style")).map(|v| v == "italic" || v == "oblique");
            let strike = props.and_then(|p| attr(p, "text-line-through-style")).map(|v| v != "none");
            let level = props.and_then(|p| attr(p, "text-position")).map_or(Level::Line, Level::of_text_position);
            let font = props.and_then(|p| attr(p, "font-name")).unwrap_or("").to_ascii_lowercase();
            let code = font.contains("mono") || font.contains("courier") || font.contains("consolas");
            let lname = name.to_ascii_lowercase();
            // (a line of code whose size or alignment was set by hand has a style of its own, and only that style's parent is
            // "Preformatted Text". It keeps the font of that one when it names none itself: issue #8639)
            let parent = attr(st, "parent-style-name").filter(|_| font.is_empty()).unwrap_or("").to_ascii_lowercase();
            if attr(st, "family") == Some("paragraph") && (code || [lname, parent].iter().any(|n| n.contains("preformatted") || n.contains("source"))) {
                cx.code_styles.insert(name.clone());
            }
            if let (Some("paragraph"), Some(base)) = (attr(st, "family"), attr(st, "parent-style-name")) {
                cx.bases.insert(name.clone(), base.to_string());
            }
            // (those of content.xml are made by hand, the named ones are in styles.xml)
            if part == 0 && attr(st, "family") == Some("paragraph") {
                cx.own_styles.insert(name.clone());
            }
            cx.text_styles.insert(name, (bold, italic, code, strike, level));
        }
        for ls in d.descendants().filter(|n| is_el(*n, "list-style")) {
            let name = attr(ls, "name").unwrap_or("").to_string();
            for (i, l) in ls.children().filter(|c| c.is_element()).enumerate() {
                let level = attr(l, "level").and_then(|v| v.parse().ok()).unwrap_or(i + 1);
                cx.list_styles.insert((name.clone(), level), is_el(l, "list-level-style-number"));
                if let Some(start) = attr(l, "start-value").and_then(|v| v.parse().ok()) {
                    cx.list_starts.insert((name.clone(), level), start);
                }
            }
        }
        // the page layout says whether the page is landscape, in words or in its width and height (issue 4060)
        landscape |= d.descendants().filter(|n| is_el(*n, "page-layout-properties")).any(|p| {
            let side = |name: &str| attr(p, name).and_then(|v| v.trim().trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse::<f64>().ok());
            attr(p, "print-orientation") == Some("landscape") || matches!((side("page-width"), side("page-height")), (Some(w), Some(h)) if w > h)
        });
    }
    let body = doc.descendants().find(|n| is_el(*n, "text")).context("the document has no text")?;
    let mut blocks = Vec::new();
    odt_blocks(body, &mut blocks, None, &mut cx);
    trim_code(&mut blocks);
    let title = zip_text(&mut cx.zip, "meta.xml").and_then(|t| xml(&t).ok().and_then(|d| d.descendants().find(|n| is_el(*n, "title")).and_then(|n| n.text().map(|s| s.trim().to_string())))).unwrap_or_default();
    Ok(Document { title, blocks, landscape, notes: cx.lost.into_notes() })
}

fn odt_blocks(parent: roxmltree::Node<'_, '_>, out: &mut Vec<Block>, list_style: Option<&str>, cx: &mut OdtCx) {
    for n in parent.children().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            // (an index keeps its entries in an `index-body`, and its heading there in an `index-title`)
            "index-title" | "alphabetical-index" | "bibliography" | "illustration-index" | "table-index" | "object-index" | "user-index" => odt_blocks(n, out, list_style, cx),
            "h" => {
                let level = attr(n, "outline-level").and_then(|v| v.parse::<u8>().ok()).unwrap_or(1).clamp(1, 6);
                let mut spans = Vec::new();
                let mut images = Vec::new();
                odt_inline(n, &Style::default(), &mut spans, &mut images, cx);
                let spans = tidy_spans(spans);
                // (a heading holds words only: its picture stands above them)
                out.extend(images.into_iter().map(Block::Image));
                if !spans_blank(&spans) {
                    out.push(Block::Heading(level, spans));
                }
            }
            "p" => {
                let mut spans = Vec::new();
                let mut images = Vec::new();
                // (LibreOffice writes a paragraph that is bold from end to end as a bold paragraph, with no span in it: issue #8592)
                let own = attr(n, "style-name").filter(|s| cx.own_styles.contains(*s));
                odt_inline(n, &odt_style(&Style::default(), own, cx), &mut spans, &mut images, cx);
                let code = attr(n, "style-name").is_some_and(|s| cx.code_styles.contains(s));
                let code_line = if code { spans_code(&spans) } else { String::new() };
                let spans = tidy_spans(spans);
                // (the title, a quotation and a horizontal line are paragraphs that only their style tells apart: issue #8663)
                let kind = odt_kind(attr(n, "style-name").unwrap_or(""), cx);
                if kind == Some("Title") && !spans_blank(&spans) {
                    out.extend(images.into_iter().map(Block::Image));
                    out.push(Block::Heading(1, spans));
                    continue;
                }
                if kind == Some("Quotations") && !spans_blank(&spans) {
                    out.push(Block::Quote(vec![Block::Para(spans)]));
                } else if kind == Some("Horizontal_20_Line") && spans_blank(&spans) {
                    out.push(Block::Rule);
                } else if !spans_blank(&spans) {
                    if code {
                        match out.last_mut() {
                            Some(Block::Code(prev)) => {
                                prev.push('\n');
                                prev.push_str(&code_line);
                            }
                            _ => out.push(Block::Code(code_line)),
                        }
                    } else {
                        out.push(Block::Para(spans));
                    }
                } else if let (true, true, Some(Block::Code(prev))) = (code, images.is_empty(), out.last_mut()) {
                    prev.push('\n');
                }
                out.extend(images.into_iter().map(Block::Image));
            }
            "list" => {
                let style = attr(n, "style-name").or(list_style);
                // (each level of a list style says on its own whether it counts: dots under numbers are common)
                let level = n.ancestors().filter(|a| is_el(*a, "list")).count();
                let ordered = style.and_then(|s| cx.list_styles.get(&(s.to_string(), level))).copied().unwrap_or(false);
                // its first number: the item's own, the one after the list it goes on from, or the style's
                let key = (style.unwrap_or("").to_string(), level);
                let own = n.children().find(|c| is_el(*c, "list-item")).and_then(|li| attr(li, "start-value")).and_then(|v| v.parse::<u32>().ok());
                let goes_on = attr(n, "continue-numbering") == Some("true") || attr(n, "continue-list").is_some();
                let next = cx.list_next.get(&key).copied().filter(|_| goes_on);
                let start = own.or(next).or(cx.list_starts.get(&key).copied()).unwrap_or(1);
                let mut items = Vec::new();
                for li in n.children().filter(|c| is_el(*c, "list-item") || is_el(*c, "list-header")) {
                    let mut inner = Vec::new();
                    odt_blocks(li, &mut inner, style, cx);
                    items.push(inner);
                }
                if !items.is_empty() {
                    cx.list_next.insert(key, start.saturating_add(items.len() as u32));
                    out.push(Block::List { ordered, start, items });
                }
            }
            "table" => {
                let mut pictures = Vec::new();
                let mut rows = Vec::new();
                for tr in n.descendants().filter(|c| is_el(*c, "table-row")) {
                    // (rows of a table inside a cell are read with that cell, not twice: a row belongs to its nearest table)
                    if tr.ancestors().find(|a| is_el(*a, "table")) != Some(n) {
                        continue;
                    }
                    let mut cells = Vec::new();
                    for tc in tr.children().filter(|c| c.is_element()) {
                        // (the cells a merged one covers are in the file as covered ones: they keep the next cell in its column)
                        if is_el(tc, "covered-table-cell") {
                            cells.push(Vec::new());
                        }
                        if !is_el(tc, "table-cell") {
                            continue;
                        }
                        let mut inner = Vec::new();
                        odt_blocks(tc, &mut inner, None, cx);
                        cells.push(tidy_spans(flatten(inner, &mut pictures)));
                    }
                    if !cells.is_empty() {
                        rows.push(cells);
                    }
                }
                let header = n.children().any(|c| is_el(c, "table-header-rows"));
                if !rows.is_empty() {
                    out.push(Block::Table { rows, header });
                }
                out.extend(pictures);
            }
            // (a picture or a text box anchored to the page stands here, in no paragraph)
            "frame" if n.children().any(|c| is_el(c, "image")) => {
                let mut images = Vec::new();
                odt_inline(n, &Style::default(), &mut Vec::new(), &mut images, cx);
                out.extend(images.into_iter().map(Block::Image));
            }
            "section" | "table-of-content" | "index-body" | "table-header-rows" | "table-rows" | "frame" | "text-box" | "custom-shape" | "g" => odt_blocks(n, out, list_style, cx),
            _ => {}
        }
    }
}

/// Which of the styles that say what a paragraph is `style` is or is based on (one set by hand on such a paragraph is).
fn odt_kind(style: &str, cx: &OdtCx) -> Option<&'static str> {
    let mut at = style;
    // (a file may base two styles on each other)
    for _ in 0..16 {
        if let Some(kind) = ["Title", "Quotations", "Horizontal_20_Line"].into_iter().find(|k| *k == at) {
            return Some(kind);
        }
        at = cx.bases.get(at)?;
    }
    None
}

/// `style` with what the text style `name` changes in it.
fn odt_style(style: &Style, name: Option<&str>, cx: &OdtCx) -> Style {
    let mut s = style.clone();
    if let Some(&(b, i, c, x, level)) = name.and_then(|name| cx.text_styles.get(name)) {
        // (a word in a bold paragraph can be one that is not bold)
        s.bold = b.unwrap_or(s.bold);
        s.italic = i.unwrap_or(s.italic);
        s.code |= c;
        s.strike = x.unwrap_or(s.strike);
        if level != Level::Line {
            s.level = level;
        }
    }
    s
}

fn odt_inline(parent: roxmltree::Node<'_, '_>, style: &Style, spans: &mut Vec<Span>, images: &mut Vec<Image>, cx: &mut OdtCx) {
    for n in parent.children() {
        if n.is_text() {
            if let Some(t) = n.text() {
                spans.push(style.span(&collapse_ws(t)));
            }
            continue;
        }
        if !n.is_element() {
            continue;
        }
        match n.tag_name().name() {
            "span" => {
                let s = odt_style(style, attr(n, "style-name"), cx);
                odt_inline(n, &s, spans, images, cx);
            }
            "a" => {
                let mut s = style.clone();
                s.link = attr(n, "href").filter(|h| !h.starts_with('#')).map(String::from);
                odt_inline(n, &s, spans, images, cx);
            }
            // (at most 1000 at a time: the file says how many, and one that said trillions ended the program; reported privately)
            "s" => spans.push(style.span(&" ".repeat(attr(n, "c").and_then(|c| c.parse().ok()).unwrap_or(1).min(1000)))),
            "tab" => spans.push(style.span("    ")),
            "line-break" => spans.push(Span::line_break()),
            "note" => cx.lost.footnotes = true,
            "ruby-text" => spans.push(style.span(&reading(&n.descendants().filter(|x| x.is_text()).filter_map(|x| x.text()).collect::<String>()))),
            // (a picture's or a shape's own title and description; `text:title`, a field, is words of the page)
            "desc" | "title" if n.tag_name().namespace().is_some_and(|ns| ns.contains("svg")) => {}
            "image" => {
                if let Some(href) = attr(n, "href") {
                    let words = |name: &str| parent.children().find(|c| is_el(*c, name)).and_then(|d| d.text());
                    let alt = words("desc").or_else(|| words("title")).unwrap_or("");
                    match zip_read(&mut cx.zip, href.trim_start_matches("./")).and_then(|b| image_from_bytes(b, alt)) {
                        Some(img) => images.push(img),
                        None => cx.lost.pictures += 1,
                    }
                }
            }
            "frame" | "custom-shape" | "text-box" => {
                if n.tag_name().name() == "text-box" || n.tag_name().name() == "custom-shape" {
                    cx.lost.other("the text of text boxes and shapes is not carried");
                }
                odt_inline(n, style, spans, images, cx);
            }
            "bookmark" | "bookmark-start" | "bookmark-end" | "annotation" | "annotation-end" | "soft-page-break" | "tracked-changes" => {}
            _ => odt_inline(n, style, spans, images, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::spans_text;

    #[test]
    fn the_indexes_of_an_odt_file_and_their_titles_are_kept() {
        use std::io::Write as _;
        let kinds = ["table-of-content", "alphabetical-index", "bibliography", "illustration-index", "table-index", "object-index", "user-index"];
        // (the source holds the templates an index is built from: not text of the page)
        let index = |k: &str| format!("<t:{k}><t:{k}-source><t:index-title-template>template</t:index-title-template></t:{k}-source><t:index-body><t:index-title><t:p>{k}</t:p></t:index-title><t:p>entry of {k}</t:p></t:index-body></t:{k}>");
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("content.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<o:c xmlns:o=\"o\" xmlns:t=\"t\"><o:text>{}</o:text></o:c>", kinds.map(index).concat()).unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        let text: Vec<String> = d.blocks.iter().map(|b| if let Block::Para(s) = b { spans_text(s) } else { panic!("{b:?}") }).collect();
        assert_eq!(text, kinds.map(|k| [k.to_string(), format!("entry of {k}")]).concat());
    }

    /// The Word and the ODT text are as LibreOffice writes them, the pages with and without brackets and end tags.
    #[test]
    fn a_word_with_its_reading_above_it_keeps_both() {
        use std::io::Write as _;
        let file = |name: &str, text: &str| {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(text.as_bytes()).unwrap();
            z.finish().unwrap().into_inner()
        };
        let run = |t: &str| format!("<w:r><w:t>{t}</w:t></w:r>");
        let ruby = format!("<w:r><w:ruby><w:rubyPr/><w:rt>{}</w:rt><w:rubyBase>{}</w:rubyBase></w:ruby></w:r>", run("かんじ"), run("漢字"));
        let word = format!("<w:document xmlns:w=\"w\"><w:body><w:p>{}{ruby}{}</w:p></w:body></w:document>", run("これは"), run("です。"));
        let odt_ruby = "<t:ruby><t:ruby-base>漢字</t:ruby-base><t:ruby-text>かんじ</t:ruby-text></t:ruby>";
        let odt_text = format!("<o:c xmlns:o=\"o\" xmlns:t=\"t\"><o:text><t:p>これは{odt_ruby}です。</t:p></o:text></o:c>");
        let page = |ruby: &str| html(&format!("<p>これは<ruby>{ruby}</ruby>です。</p>"), None);
        let all = [
            docx(&file("word/document.xml", &word)).unwrap(),
            odt(&file("content.xml", &odt_text)).unwrap(),
            page("漢字<rt>かんじ</rt>"),
            page("漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp>"),
            page("漢字<rp>(<rt>かんじ<rp>)"),
        ];
        for d in all {
            assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "これは漢字(かんじ)です。"), "{:?}", d.blocks);
        }
        assert!(matches!(&page("漢<rt>かん<rt></rt>").blocks[..], [Block::Para(s)] if spans_text(s) == "これは漢(かん)です。"));
    }

    /// Issue #8737: every item had a dash.
    #[test]
    fn a_numbered_list_in_a_table_cell_keeps_its_numbers() {
        let d = html("<table><tr><td><ol><li>Open<li>Wait<ul><li>a minute</ul><li>Close</ol><td><ol start=4><li>Four<li>Five</ol><td><ul><li>dot</ul></table>", None);
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        let text: Vec<String> = rows[0].iter().map(|c| spans_text(c)).collect();
        assert_eq!(text, ["1. Open\n2. Wait\n- a minute\n3. Close", "4. Four\n5. Five", "- dot"]);
    }

    /// Issue #8737: Word counts the rows of a table in cells that hold a number and no words.
    #[test]
    fn the_number_column_of_a_word_table_is_kept() {
        use std::io::Write as _;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/numbering.xml", o).unwrap();
        let kind = |id: u8, fmt: &str| format!("<w:abstractNum w:abstractNumId=\"{id}\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"{fmt}\"/></w:lvl></w:abstractNum><w:num w:numId=\"{id}\"><w:abstractNumId w:val=\"{id}\"/></w:num>");
        write!(z, "<w:numbering {w}>{}{}</w:numbering>", kind(1, "decimal"), kind(2, "bullet")).unwrap();
        z.start_file("word/document.xml", o).unwrap();
        let p = |list: u8, t: &str| format!("<w:p><w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{list}\"/></w:numPr></w:pPr><w:r><w:t>{t}</w:t></w:r></w:p>");
        let row = |t: &str| format!("<w:tr><w:tc>{}</w:tc><w:tc><w:p><w:r><w:t>{t}</w:t></w:r></w:p></w:tc></w:tr>", p(1, ""));
        // (a dot without words says nothing)
        write!(z, "<w:document {w}><w:body><w:tbl>{}{}</w:tbl>{}{}</w:body></w:document>", row("Tea"), row("Bread"), p(2, ""), p(2, "dot")).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let [Block::Table { rows, .. }, Block::List { items, .. }] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        let text: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| spans_text(c)).collect()).collect();
        assert_eq!(text, [["1.", "Tea"], ["2.", "Bread"]]);
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn a_word_file_whose_text_has_another_file_name_is_read_with_its_styles_and_pictures() {
        use std::io::Write as _;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let kinds = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let rel = |id: &str, kind: &str, target: &str| format!("<Relationship Id=\"{id}\" Type=\"{kinds}/{kind}\" Target=\"{target}\"/>");
        let rels = |all: String| format!("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{all}</Relationships>");
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let picture = "<w:p><w:r><w:drawing><a:blip xmlns:a=\"a\" xmlns:r=\"r\" r:embed=\"rId2\"/></w:drawing></w:r></w:p>";
        for (main, styles) in [("word/document2.xml", "styles2.xml"), ("word/document.xml", "styles.xml")] {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let mut put = |name: &str, bytes: &[u8]| {
                z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(bytes).unwrap();
            };
            put("_rels/.rels", rels(rel("rId1", "officeDocument", &format!("/{main}"))).as_bytes());
            put(&main.replace("word/", "word/_rels/").replace(".xml", ".xml.rels"), rels(rel("rId1", "styles", styles) + &rel("rId2", "image", "media/a.png")).as_bytes());
            put(&format!("word/{styles}"), format!("<w:styles {w}><w:style w:type=\"paragraph\" w:styleId=\"a1\"><w:name w:val=\"heading 2\"/></w:style></w:styles>").as_bytes());
            put("word/media/a.png", png.get_ref());
            put(main, format!("<w:document {w}><w:body><w:p><w:pPr><w:pStyle w:val=\"a1\"/></w:pPr><w:r><w:t>Plan</w:t></w:r></w:p>{picture}</w:body></w:document>").as_bytes());
            let d = docx(&z.finish().unwrap().into_inner()).unwrap();
            assert!(matches!(&d.blocks[..], [Block::Heading(2, s), Block::Image(i)] if spans_text(s) == "Plan" && i.width == 3), "{main}: {:?}", d.blocks);
        }
    }

    #[test]
    fn hidden_text_of_a_word_file_stays_hidden() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{}</w:body></w:document>", "<w:p><w:r><w:t>shown</w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t> secret</w:t><w:tab/></w:r><w:r><w:rPr><w:vanish w:val=\"0\"/></w:rPr><w:t> too</w:t></w:r></w:p>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "shown too"), "{:?}", d.blocks);
    }

    /// A picture or a text box anchored to the page stands in the text's own list of elements, in no paragraph.
    #[test]
    fn what_is_anchored_to_the_page_of_an_odt_file_is_kept() {
        use std::io::Write as _;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("Pictures/a.png", o).unwrap();
        z.write_all(png.get_ref()).unwrap();
        z.start_file("content.xml", o).unwrap();
        let picture = "<d:frame t:anchor-type=\"page\"><d:image x:href=\"Pictures/a.png\"/></d:frame>";
        let boxed = "<d:frame t:anchor-type=\"page\"><d:text-box><t:p>first line</t:p><t:p>second line</t:p></d:text-box></d:frame>";
        let shapes = "<d:g><d:custom-shape t:anchor-type=\"page\"><t:p>in a shape</t:p></d:custom-shape></d:g>";
        write!(z, "<o:c xmlns:o=\"o\" xmlns:t=\"t\" xmlns:d=\"d\" xmlns:x=\"x\"><o:text>{picture}{boxed}{shapes}<t:p>body</t:p></o:text></o:c>").unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        let [Block::Image(i), rest @ ..] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        let text: Vec<String> = rest.iter().map(|b| if let Block::Para(s) = b { spans_text(s) } else { panic!("{b:?}") }).collect();
        assert_eq!((i.width, text), (3, ["first line", "second line", "in a shape", "body"].map(String::from).to_vec()));
    }

    #[test]
    fn words_given_the_strong_or_emphasis_style_in_word_stay_bold_or_italic() {
        use std::io::Write as _;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let style = |id: &str, base: &str, look: &str| format!("<w:style w:type=\"character\" w:styleId=\"{id}\"><w:basedOn w:val=\"{base}\"/><w:rPr>{look}</w:rPr></w:style>");
        let styles = [
            style("Strong", "DefaultParagraphFont", "<w:b/><w:bCs/>"),
            style("Emphasis", "DefaultParagraphFont", "<w:i/>"),
            style("Loud", "Strong", "<w:i/>"),
            style("Code", "DefaultParagraphFont", "<w:rFonts w:ascii=\"Consolas\"/>"),
        ]
        .concat();
        let run = |id: &str, more: &str, text: &str| format!("<w:r><w:rPr><w:rStyle w:val=\"{id}\"/>{more}</w:rPr><w:t>{text}</w:t></w:r><w:r><w:t xml:space=\"preserve\"> </w:t></w:r>");
        let runs = [run("Strong", "", "strong"), run("Emphasis", "", "slanted"), run("Loud", "", "both"), run("Code", "", "code"), run("Strong", "<w:b w:val=\"0\"/>", "plain")].concat();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/styles.xml", o).unwrap();
        write!(z, "<w:styles {w}>{styles}</w:styles>").unwrap();
        z.start_file("word/document.xml", o).unwrap();
        write!(z, "<w:document {w}><w:body><w:p>{runs}</w:p></w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "**strong** *slanted* ***both*** `code` plain\n");
    }

    #[test]
    fn the_equations_of_a_word_file_are_read_where_they_stand() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        let run = |t: &str| format!("<w:r><w:t xml:space=\"preserve\">{t}</w:t></w:r>");
        let math = "<m:oMath><m:r><m:t>E=m</m:t></m:r><m:sSup><m:e><m:r><m:t>c</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>";
        let body = format!(
            "<w:p>{}{math}{}</w:p><w:p><m:oMathPara>{math}{math}</m:oMathPara></w:p><w:p>{}<m:oMathPara>{math}</m:oMathPara>{}</w:p><w:p>{}<w:r><w:br/></w:r><m:oMathPara>{}</m:oMathPara>{}</w:p><w:tbl><w:tr><w:tc><w:p>{math}</w:p></w:tc></w:tr></w:tbl>",
            run("so "),
            run(" holds"),
            run("over"),
            run("under"),
            run("a"),
            math.replace("</m:oMath>", "<m:r><w:br/></m:r></m:oMath>"),
            run("b")
        );
        write!(z, "<w:document xmlns:w=\"w\" xmlns:m=\"m\"><w:body>{body}</w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let text = crate::doc_write::txt(&d, &mut Vec::new());
        assert_eq!(text, "so E=mc² holds\n\nE=mc²\nE=mc²\n\nover\nE=mc²\nunder\n\na\nE=mc²\nb\n\nE=mc²\n");
        assert!(matches!(&d.blocks[0], Block::Para(s) if s[1].text == "2" && s[1].level == Level::Above), "{:?}", d.blocks);
    }

    /// The styles and paragraphs are as LibreOffice writes them.
    #[test]
    fn a_paragraph_of_an_odt_file_that_is_bold_from_end_to_end_stays_bold() {
        use std::io::Write as _;
        let ns = "xmlns:o=\"o\" xmlns:s=\"s\" xmlns:t=\"t\" xmlns:f=\"f\"";
        let style = |family: &str, name: &str, props: &str| format!("<s:style s:name=\"{name}\" s:family=\"{family}\"><s:text-properties {props}/></s:style>");
        let own = [
            style("paragraph", "P1", "f:font-weight=\"bold\""),
            style("paragraph", "P2", "f:font-style=\"italic\""),
            style("paragraph", "P3", "s:text-line-through-style=\"solid\""),
            style("text", "T1", "f:font-weight=\"normal\""),
        ]
        .concat();
        let text = "<t:p t:style-name=\"P1\">all <t:span t:style-name=\"T1\">but this</t:span></t:p><t:p t:style-name=\"P2\">slanted</t:p><t:p t:style-name=\"P3\">struck</t:p><t:p t:style-name=\"Named\">plain</t:p>";
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("content.xml", o).unwrap();
        write!(z, "<o:c {ns}><o:automatic-styles>{own}</o:automatic-styles><o:body><o:text>{text}</o:text></o:body></o:c>").unwrap();
        z.start_file("styles.xml", o).unwrap();
        write!(z, "<o:s {ns}><o:styles>{}</o:styles></o:s>", style("paragraph", "Named", "f:font-weight=\"bold\"")).unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "**all** but this\n\n*slanted*\n\n~~struck~~\n\nplain\n");
    }

    /// A picture's title and description describe it: they are not words of the paragraph. A title field is.
    #[test]
    fn the_description_of_an_odt_picture_stays_with_the_picture() {
        use std::io::Write as _;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("Pictures/a.png", o).unwrap();
        z.write_all(png.get_ref()).unwrap();
        z.start_file("content.xml", o).unwrap();
        let frame = |words: &str| format!("<d:frame><d:image x:href=\"Pictures/a.png\"/>{words}</d:frame>");
        let both = frame("<s:title>Logo</s:title><s:desc>The logo of the company</s:desc>");
        let title_only = frame("<s:title>Map</s:title>");
        write!(z, "<o:c xmlns:o=\"o\" xmlns:t=\"t\" xmlns:d=\"d\" xmlns:x=\"x\" xmlns:s=\"urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0\"><o:text><t:p><t:title>Annual report</t:title>: {both}{title_only}done</t:p></o:text></o:c>").unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        let [Block::Para(s), Block::Image(a), Block::Image(b)] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        assert_eq!((spans_text(s).as_str(), a.alt.as_str(), b.alt.as_str()), ("Annual report: done", "The logo of the company", "Map"));
    }

    /// The fields of the older forms ("Legacy Forms" on the Developer tab of Word).
    #[test]
    fn what_was_ticked_and_picked_in_a_word_form_is_kept() {
        use std::io::Write as _;
        let part = |kind: &str| format!("<w:r><w:fldChar w:fldCharType=\"{kind}\"/></w:r>");
        let field = |data: &str, code: &str| format!("<w:r><w:fldChar w:fldCharType=\"begin\"><w:ffData><w:name w:val=\"f\"/><w:enabled/>{data}</w:ffData></w:fldChar></w:r><w:r><w:instrText> {code} </w:instrText></w:r>{}{}", part("separate"), part("end"));
        let tick = |state: &str| field(&format!("<w:checkBox><w:sizeAuto/>{state}</w:checkBox>"), "FORMCHECKBOX");
        let list = |picked: &str| field(&format!("<w:ddList>{picked}<w:listEntry w:val=\"Rome\"/><w:listEntry w:val=\"Paris\"/></w:ddList>"), "FORMDROPDOWN");
        let lines = [
            tick("<w:default w:val=\"0\"/><w:checked/>") + "<w:r><w:t> yes</w:t></w:r>",
            tick("<w:default w:val=\"1\"/><w:checked w:val=\"0\"/>") + "<w:r><w:t> no</w:t></w:r>",
            tick("<w:default w:val=\"1\"/>"),
            tick(""),
            list("<w:result w:val=\"1\"/>"),
            list(""),
        ];
        let body = lines.map(|l| format!("<w:p>{l}</w:p>")).concat();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\"><w:body>{body}</w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::txt(&d, &mut Vec::new()), "☒ yes\n\n☐ no\n\n☒\n\n☐\n\nParis\n\nRome\n");
    }

    #[test]
    fn a_word_table_keeps_the_cells_and_rows_of_a_form() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        let cell = |t: &str| format!("<w:tc><w:p><w:r><w:t>{t}</w:t></w:r></w:p></w:tc>");
        let field = |x: String| format!("<w:sdt><w:sdtPr/><w:sdtContent>{x}</w:sdtContent></w:sdt>");
        let rows = format!("<w:tr>{}{}</w:tr>{}", cell("Name"), field(cell("Ada")), field(format!("<w:tr>{}{}</w:tr>", cell("City"), cell("Rome"))));
        write!(z, "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:tbl>{rows}</w:tbl></w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        let text: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| spans_text(c)).collect()).collect();
        assert_eq!(text, [["Name", "Ada"], ["City", "Rome"]]);
    }

    /// The styles and paragraphs are as LibreOffice writes them.
    #[test]
    fn a_line_of_code_of_an_odt_file_with_a_size_of_its_own_stays_code() {
        use std::io::Write as _;
        let style = |name: &str, props: &str| format!("<s:style s:name=\"{name}\" s:family=\"paragraph\" s:parent-style-name=\"Preformatted_20_Text\"><s:text-properties {props}/></s:style>");
        let styles = style("P1", "f:font-size=\"8pt\"") + &style("P2", "s:font-name=\"Arial\"");
        let line = |style: &str, words: &str| format!("<t:p t:style-name=\"{style}\">{words}</t:p>");
        let lines = [("Preformatted_20_Text", "if x:"), ("P1", "<t:s t:c=\"4\"/>small"), ("P2", "words"), ("Standard", "more")].map(|(s, w)| line(s, w)).concat();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut put = |name: &str, text: String| {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        };
        put("content.xml", format!("<o:c xmlns:o=\"o\" xmlns:s=\"s\" xmlns:t=\"t\" xmlns:f=\"f\"><s:auto>{styles}</s:auto><o:text>{lines}</o:text></o:c>"));
        put("styles.xml", "<o:c xmlns:o=\"o\" xmlns:s=\"s\"><s:style s:name=\"Preformatted_20_Text\" s:family=\"paragraph\"><s:text-properties s:font-name=\"Liberation Mono\"/></s:style></o:c>".into());
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Code(c), Block::Para(a), Block::Para(b)] if c == "if x:\n    small" && spans_text(a) == "words" && spans_text(b) == "more"), "{:?}", d.blocks);
    }

    #[test]
    fn a_table_inside_a_cell_of_an_odt_table_keeps_its_words() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("content.xml", zip::write::SimpleFileOptions::default()).unwrap();
        let cell = |x: &str| format!("<table:table-cell>{x}</table:table-cell>");
        let table = |cells: String| format!("<table:table><table:table-row>{cells}</table:table-row></table:table>");
        let inner = table(cell("<text:p>Monday</text:p>") + &cell("<text:p>nine to five</text:p>"));
        let outer = table(cell("<text:p>Hours</text:p>") + &cell(&inner));
        let ns = "urn:oasis:names:tc:opendocument:xmlns";
        write!(z, "<office:document-content xmlns:office=\"{ns}:office:1.0\" xmlns:table=\"{ns}:table:1.0\" xmlns:text=\"{ns}:text:1.0\"><office:body><office:text>{outer}</office:text></office:body></office:document-content>").unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        assert_eq!(rows.len(), 1, "the inner table's rows are not rows of the outer one");
        let inside = spans_text(&rows[0][1]);
        assert!(inside.contains("Monday") && inside.contains("nine to five"), "the inner table reads {inside:?}");
    }

    /// Issue #8545: only a picture alone in its line was kept.
    #[test]
    fn pictures_a_markdown_file_writes_as_img_tags_in_a_line_are_kept() {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let src = format!("data:image/png;base64,{}", base64_encode(png.get_ref()));
        let text = format!("See <img src=\"{src}\" alt=\"one\" width=\"9\"> here.\n\n<a href=\"a.html\"><img src='{src}' alt='two'/></a> <IMG alt=\"three\" src=\"{src}\">\n\n<img src=\"https://example.com/b.svg\" alt=\"four\"> <img src=\"https://example.com/c.svg\">\n\n| a |\n|---|\n| <img src=\"{src}\" alt=\"five\"> |\n");
        let d = markdown(&text, None);
        let seen: Vec<String> = d.blocks.iter().map(|b| match b {
            Block::Image(i) => format!("picture {}", i.alt),
            Block::Para(s) => spans_text(s),
            Block::Table { rows, .. } => spans_text(&rows[1][0]),
            other => format!("{other:?}"),
        }).collect();
        assert_eq!(seen, ["See", "picture one", "here.", "picture two", "picture three", "[four]", "[five]"]);
        assert_eq!(d.notes, ["2 picture(s) that live on the web were not downloaded"]);
    }

    /// The styles and paragraphs are as LibreOffice writes them; `P1` is a title that was set to the middle by hand.
    #[test]
    fn the_title_quotations_and_lines_of_an_odt_file_are_kept() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("content.xml", zip::write::SimpleFileOptions::default()).unwrap();
        let based = |name: &str, on: &str| format!("<s:style s:name=\"{name}\" s:family=\"paragraph\" s:parent-style-name=\"{on}\"/>");
        let styles = [("P1", "Title"), ("P2", "Quotations"), ("P3", "Standard"), ("Subtitle", "Heading"), ("A", "B"), ("B", "A")].map(|(name, on)| based(name, on)).concat();
        let lines = [("P1", "Plan"), ("Subtitle", "for spring"), ("Quotations", "one"), ("P2", "two"), ("Horizontal_20_Line", ""), ("Title", ""), ("P3", "words"), ("A", "end")];
        let text = lines.map(|(style, words)| format!("<t:p t:style-name=\"{style}\">{words}</t:p>")).concat();
        write!(z, "<o:c xmlns:o=\"o\" xmlns:t=\"t\" xmlns:s=\"s\"><s:auto>{styles}</s:auto><o:text>{text}</o:text></o:c>").unwrap();
        let d = odt(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "# Plan\n\nfor spring\n\n> one\n\n> two\n\n---\n\nwords\n\nend\n");
    }

    #[test]
    fn a_short_quote_of_a_web_page_has_its_marks() {
        let d = html("<p>He said <q>come <b>in</b></q>.", None);
        assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "He said \u{201c}come in\u{201d}."), "{:?}", d.blocks);
    }

    #[test]
    fn a_stray_quote_in_a_tag_does_not_swallow_the_rest_of_the_page() {
        let d = html("<p><a href=page.html\">Home</a></p><p>second</p><p>third</p>", None);
        let text: Vec<String> = d.blocks.iter().map(|b| match b { Block::Para(s) => spans_text(s), other => format!("{other:?}") }).collect();
        assert_eq!(text, ["Home", "second", "third"]);
    }

    /// Issue #8552: a cell holds words only, so the pictures of a table stand below it, in their order.
    #[test]
    fn pictures_in_the_cells_of_a_table_are_kept() {
        use std::io::Write as _;
        let png = |width: u32| {
            let mut png = Cursor::new(Vec::new());
            image::RgbaImage::new(width, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
            png.into_inner()
        };
        let zipped = |parts: &[(&str, &[u8])]| {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for (name, data) in parts {
                z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap().into_inner()
        };
        let img = |width: u32| format!("<img src=\"data:image/png;base64,{}\">", base64_encode(&png(width)));
        // (one alone, one in a list, one in a table inside the cell)
        let page = html(&format!("<table><tr><td>{}</td><td>front</td></tr><tr><td><ul><li>{} side</ul></td><td><table><tr><td>{}</td></tr></table></td></tr></table><p>end", img(3), img(4), img(5)), None);
        let word_cell = |x: &str| format!("<w:tc><w:p>{x}</w:p></w:tc>");
        let drawing = |id: &str| format!("<w:r><w:drawing><a:blip r:embed=\"{id}\"/></w:drawing></w:r>");
        let word = format!("<w:document xmlns:w=\"w\" xmlns:a=\"a\" xmlns:r=\"r\"><w:body><w:tbl><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr></w:tbl><w:p><w:r><w:t>end</w:t></w:r></w:p></w:body></w:document>", word_cell(&drawing("i3")), word_cell("<w:r><w:t>front</w:t></w:r>"), word_cell(&drawing("i4")), word_cell(&drawing("i5")));
        let rels = "<Relationships><Relationship Id=\"i3\" Target=\"3.png\"/><Relationship Id=\"i4\" Target=\"4.png\"/><Relationship Id=\"i5\" Target=\"5.png\"/></Relationships>";
        let docx = docx(&zipped(&[("word/document.xml", word.as_bytes()), ("word/_rels/document.xml.rels", rels.as_bytes()), ("word/3.png", &png(3)), ("word/4.png", &png(4)), ("word/5.png", &png(5))])).unwrap();
        let odt_cell = |x: &str| format!("<b:table-cell><t:p>{x}</t:p></b:table-cell>");
        let frame = |n: u32| format!("<d:frame><d:image x:href=\"{n}.png\"/></d:frame>");
        let text = format!("<o:c xmlns:o=\"o\" xmlns:t=\"t\" xmlns:b=\"b\" xmlns:d=\"d\" xmlns:x=\"x\"><o:text><b:table><b:table-row>{}{}</b:table-row><b:table-row>{}{}</b:table-row></b:table><t:p>end</t:p></o:text></o:c>", odt_cell(&frame(3)), odt_cell("front"), odt_cell(&frame(4)), odt_cell(&frame(5)));
        let odt = odt(&zipped(&[("content.xml", text.as_bytes()), ("3.png", &png(3)), ("4.png", &png(4)), ("5.png", &png(5))])).unwrap();
        for d in [page, docx, odt] {
            let [Block::Table { rows, .. }, Block::Image(a), Block::Image(b), Block::Image(c), Block::Para(end)] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
            assert_eq!((a.width, b.width, c.width, spans_text(&rows[0][1]).as_str(), spans_text(end).as_str()), (3, 4, 5, "front", "end"));
        }
    }

    #[test]
    fn a_picture_on_a_server_is_not_fetched() {
        for src in ["\\\\server\\share\\a.png", "file:///\\\\server\\share\\a.png", "/\\server/share/a.png", "%5C%5Cserver%5Cshare%5Ca.png", "file://///server/share/a.png"] {
            let mut lost = Lost::default();
            assert!(load_picture(src, "", Some(Path::new("C:/none")), &mut lost).is_none());
            assert_eq!((lost.remote_pictures, lost.pictures), (1, 0), "{src}");
        }
    }

    #[test]
    fn the_cells_after_a_merged_one_stay_in_their_column_in_word() {
        let cell = |t: &str, pr: &str| format!("<w:tc><w:tcPr>{pr}</w:tcPr><w:p><w:r><w:t>{t}</w:t></w:r></w:p></w:tc>");
        let body = format!("<w:tbl><w:tr>{}{}</w:tr><w:tr>{}{}{}</w:tr></w:tbl>", cell("wide", "<w:gridSpan w:val=\"2\"/>"), cell("c", ""), cell("1", ""), cell("2", ""), cell("3", ""));
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{}</w:body></w:document>", body).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        let text: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| spans_text(c)).collect()).collect();
        assert_eq!(text, [["wide", "", "c"], ["1", "2", "3"]]);
    }

    /// Word writes only the level beside a list style's paragraph that was moved in or out: the numbering stays the style's.
    #[test]
    fn a_word_list_item_that_names_only_its_level_keeps_its_number() {
        use std::io::Write as _;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let p = |num: &str, t: &str| format!("<w:p><w:pPr><w:pStyle w:val=\"ListNumber\"/>{num}</w:pPr><w:r><w:t>{t}</w:t></w:r></w:p>");
        let level = |n: u32| format!("<w:lvl w:ilvl=\"{n}\"><w:numFmt w:val=\"decimal\"/></w:lvl>");
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/styles.xml", o).unwrap();
        write!(z, "<w:styles {w}><w:style w:styleId=\"ListNumber\"><w:name w:val=\"List Number\"/><w:pPr><w:numPr><w:numId w:val=\"1\"/></w:numPr></w:pPr></w:style></w:styles>").unwrap();
        z.start_file("word/numbering.xml", o).unwrap();
        write!(z, "<w:numbering {w}><w:abstractNum w:abstractNumId=\"0\">{}{}</w:abstractNum><w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num></w:numbering>", level(0), level(1)).unwrap();
        z.start_file("word/document.xml", o).unwrap();
        write!(z, "<w:document {w}><w:body>{}{}{}</w:body></w:document>", p("", "one"), p("<w:numPr><w:ilvl w:val=\"1\"/></w:numPr>", "under it"), p("<w:numPr><w:ilvl w:val=\"0\"/></w:numPr>", "two")).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "1. one\n   1. under it\n2. two\n");
    }

    #[test]
    fn text_moved_with_tracked_changes_is_read_where_it_is_now() {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:moveFrom><w:r><w:t>moved</w:t></w:r></w:moveFrom><w:r><w:t>first</w:t></w:r></w:p><w:p><w:moveTo><w:r><w:t>moved</w:t></w:r></w:moveTo></w:p></w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let text: Vec<String> = d.blocks.iter().map(|b| if let Block::Para(s) = b { spans_text(s) } else { panic!("{b:?}") }).collect();
        assert_eq!(text, ["first", "moved"]);
    }

    /// The lists are as Pandoc writes them: the marks of list 1, and list 2 with a blank one.
    #[test]
    fn a_second_paragraph_of_a_word_list_item_stays_in_the_item() {
        use std::io::Write as _;
        let w = "xmlns:w=\"w\"";
        let level = |n: u32, fmt: &str, more: &str| format!("<w:lvl w:ilvl=\"{n}\"><w:numFmt w:val=\"{fmt}\"/>{more}</w:lvl>");
        let text = |t: &str| format!("<w:lvlText w:val=\"{t}\"/>");
        let lists = [
            level(0, "decimal", &text("%1.")) + &level(1, "bullet", &text("•")),
            level(0, "bullet", &text(" ")) + &level(1, "bullet", &text(" ")),
            level(0, "bullet", &(text("") + "<w:lvlPicBulletId w:val=\"0\"/>")),
        ];
        let of = |tag: &str, inside: &dyn Fn(usize) -> String| (1..=3).map(|n| format!("<w:{tag} w:{tag}Id=\"{n}\">{}</w:{tag}>", inside(n))).collect::<String>();
        let numbering = of("abstractNum", &|n| lists[n - 1].clone()) + &of("num", &|n| format!("<w:abstractNumId w:val=\"{n}\"/>"));
        let p = |list: u32, level: u32, style: &str, words: &str| format!("<w:p><w:pPr><w:pStyle w:val=\"{style}\"/><w:numPr><w:ilvl w:val=\"{level}\"/><w:numId w:val=\"{list}\"/></w:numPr></w:pPr><w:r><w:t>{words}</w:t></w:r></w:p>");
        let body = [
            p(2, 0, "", "no item yet"),
            p(1, 0, "", "one"),
            p(2, 0, "", "more of one"),
            p(1, 1, "", "dot"),
            p(2, 1, "", "more of dot"),
            p(2, 0, "Code", "x = 1"),
            p(1, 0, "", "two"),
            p(2, 0, "Quote", "said"),
            p(3, 0, "", "picture"),
        ];
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut put = |name: &str, text: String| {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        };
        put("word/numbering.xml", format!("<w:numbering {w}>{numbering}</w:numbering>"));
        put("word/styles.xml", format!("<w:styles {w}><w:style w:styleId=\"Code\"><w:name w:val=\"Source Code\"/></w:style></w:styles>"));
        put("word/document.xml", format!("<w:document {w}><w:body>{}</w:body></w:document>", body.concat()));
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let want = "no item yet\n\n1. one\n\n   more of one\n   - dot\n\n     more of dot\n\n   ```\n   x = 1\n   ```\n2. two\n\n   > said\n\n- picture\n";
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), want);
    }

    #[test]
    fn a_word_style_based_on_a_list_style_is_a_list() {
        use std::io::Write as _;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let style = |id: &str, on: &str, num: &str| format!("<w:style w:styleId=\"{id}\"><w:name w:val=\"{id}\"/><w:basedOn w:val=\"{on}\"/><w:pPr>{num}</w:pPr></w:style>");
        let styles = [
            style("Step", "Normal", "<w:numPr><w:numId w:val=\"1\"/></w:numPr>"),
            style("MyStep", "Step", ""),
            style("SubStep", "MyStep", "<w:numPr><w:ilvl w:val=\"1\"/></w:numPr>"),
            // (a numbering of 0 takes the list away again)
            style("Note", "Step", "<w:numPr><w:numId w:val=\"0\"/></w:numPr>"),
            style("A", "B", ""),
            style("B", "A", ""),
        ];
        let p = |s: &str| format!("<w:p><w:pPr><w:pStyle w:val=\"{s}\"/></w:pPr><w:r><w:t>{s}</w:t></w:r></w:p>");
        let level = |n: u32| format!("<w:lvl w:ilvl=\"{n}\"><w:numFmt w:val=\"decimal\"/></w:lvl>");
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/styles.xml", o).unwrap();
        write!(z, "<w:styles {w}>{}</w:styles>", styles.concat()).unwrap();
        z.start_file("word/numbering.xml", o).unwrap();
        write!(z, "<w:numbering {w}><w:abstractNum w:abstractNumId=\"0\">{}{}</w:abstractNum><w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num></w:numbering>", level(0), level(1)).unwrap();
        z.start_file("word/document.xml", o).unwrap();
        write!(z, "<w:document {w}><w:body>{}</w:body></w:document>", ["MyStep", "SubStep", "Note", "A"].map(p).concat()).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "1. MyStep\n   1. SubStep\n\nNote\n\nA\n");
    }

    #[test]
    fn plain_text_keeps_lines_and_paragraphs() {
        let d = plain("one\ntwo\n\n\nthree\t4\r\n");
        assert_eq!(d.blocks.len(), 2);
        let Block::Para(p) = &d.blocks[0] else { panic!() };
        assert_eq!(spans_text(p), "one\n\ntwo".replace("\n\n", "\n"));
        let Block::Para(p) = &d.blocks[1] else { panic!() };
        assert_eq!(spans_text(p), "three    4");
    }

    /// A numbering made from a list style has no levels of its own: it names the style, and the levels are with the one that defines it.
    #[test]
    fn a_word_list_made_from_a_list_style_keeps_its_numbers() {
        use std::io::Write as _;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let p = |t: &str| format!("<w:p><w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"2\"/></w:numPr></w:pPr><w:r><w:t>{t}</w:t></w:r></w:p>");
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/numbering.xml", o).unwrap();
        write!(z, "<w:numbering {w}><w:abstractNum w:abstractNumId=\"0\"><w:numStyleLink w:val=\"Clauses\"/></w:abstractNum><w:abstractNum w:abstractNumId=\"1\"><w:styleLink w:val=\"Clauses\"/><w:lvl w:ilvl=\"0\"><w:start w:val=\"3\"/><w:numFmt w:val=\"decimal\"/></w:lvl></w:abstractNum><w:num w:numId=\"2\"><w:abstractNumId w:val=\"0\"/></w:num></w:numbering>").unwrap();
        z.start_file("word/document.xml", o).unwrap();
        write!(z, "<w:document {w}><w:body>{}{}</w:body></w:document>", p("rent"), p("term")).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::markdown(&d, &mut Vec::new()), "3. rent\n4. term\n");
    }

    #[test]
    fn the_pictures_of_a_group_in_a_word_file_are_read_once() {
        use std::io::Write as _;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/media/a.png", o).unwrap();
        z.write_all(png.get_ref()).unwrap();
        z.start_file("word/_rels/document.xml.rels", o).unwrap();
        z.write_all(b"<Relationships><Relationship Id=\"r1\" Target=\"media/a.png\"/></Relationships>").unwrap();
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(b"<w:document xmlns:w=\"w\" xmlns:mc=\"mc\" xmlns:a=\"a\" xmlns:r=\"r\" xmlns:v=\"v\"><w:body><w:p><w:r><mc:AlternateContent><mc:Choice><w:drawing><a:blip r:embed=\"r1\"/></w:drawing></mc:Choice><mc:Fallback><w:pict><v:imagedata r:id=\"r1\"/></w:pict></mc:Fallback></mc:AlternateContent></w:r></w:p></w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Image(i)] if i.width == 3), "{:?}", d.blocks);
    }

    /// Word 365 writes an emoji twice: as a symbol of its own for itself, and as text for older programs.
    #[test]
    fn an_emoji_of_a_word_file_is_kept() {
        use std::io::Write as _;
        let emoji = |code: &str, text: &str, pr: &str| format!("<w:r>{pr}<mc:AlternateContent><mc:Choice Requires=\"w16se\"><w16se:symEx w16se:font=\"Segoe UI Emoji\" w16se:char=\"{code}\"/></mc:Choice><mc:Fallback><w:t>{text}</w:t></mc:Fallback></mc:AlternateContent></w:r>");
        let body = format!("<w:p><w:r><w:t xml:space=\"preserve\">Done </w:t></w:r>{}{}<w:r><w:t>!</w:t></w:r></w:p>", emoji("1F60A", "\u{1F60A}", ""), emoji("1F600", "\u{1F600}", "<w:rPr><w:vanish/></w:rPr>"));
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\" xmlns:mc=\"mc\" xmlns:w16se=\"w16se\"><w:body>{body}</w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "Done \u{1F60A}!"), "{:?}", d.blocks);
    }

    #[test]
    fn markdown_is_read_into_blocks() {
        let d = markdown("# Title\n\nSome **bold** and *it* and `code` [link](http://x.y).\n\n- a\n- b\n  1. deep\n\n```\nfn x() {}\n```\n\n> quote\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n", None);
        assert!(matches!(&d.blocks[0], Block::Heading(1, s) if spans_text(s) == "Title"));
        let Block::Para(p) = &d.blocks[1] else { panic!("{:?}", d.blocks) };
        assert!(p.iter().any(|s| s.bold && s.text == "bold"));
        assert!(p.iter().any(|s| s.italic && s.text == "it"));
        assert!(p.iter().any(|s| s.code && s.text == "code"));
        assert!(p.iter().any(|s| s.link.as_deref() == Some("http://x.y") && s.text == "link"));
        let Block::List { ordered: false, items, .. } = &d.blocks[2] else { panic!() };
        assert_eq!(items.len(), 2);
        assert!(matches!(items[1].last(), Some(Block::List { ordered: true, .. })), "a nested list");
        assert!(matches!(&d.blocks[3], Block::Code(c) if c == "fn x() {}"));
        assert!(matches!(&d.blocks[4], Block::Quote(_)));
        assert!(matches!(&d.blocks[5], Block::Table { rows, header: true } if rows.len() == 2 && rows[1].len() == 2));
        assert!(matches!(&d.blocks[6], Block::Rule));
    }

    #[test]
    fn a_markdown_picture_that_is_a_link_is_kept() {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let d = markdown(&format!("[![dot](data:image/png;base64,{})](https://a.com) [![badge](https://b.com/x.svg)](https://b.com)", base64_encode(png.get_ref())), None);
        let [Block::Image(i), Block::Para(p)] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        assert_eq!((i.width, i.alt.as_str(), spans_text(p).as_str(), p[0].link.as_deref()), (3, "dot", "[badge]", Some("https://b.com")));
    }

    #[test]
    fn a_link_written_as_html_in_a_markdown_file_keeps_its_address() {
        let badge = "<a href=\"https://ci.example/run\"><img src=\"https://ci.example/run.svg\" alt=\"build\"></a>";
        let text = format!("See the <a class=\"x\" href=\"https://a.example/?a=1&amp;b=2\">**guide**</a> or <a href='#top'>top</a>, **<A HREF='https://b.example/'>b</A>** <a name=\"here\"></a>end\n\n{badge} ok\n\n| <a href=\"docs/c.md\">c</a> |\n|---|\n");
        let d = markdown(&text, None);
        let [Block::Para(words), Block::Para(picture), Block::Table { rows, .. }] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        let links: Vec<(&str, &str)> = words.iter().chain(picture).chain(&rows[0][0]).filter_map(|s| Some((s.text.as_str(), s.link.as_deref()?))).collect();
        assert_eq!(links, [("guide", "https://a.example/?a=1&b=2"), ("b", "https://b.example/"), ("[build]", "https://ci.example/run"), ("c", "docs/c.md")]);
        assert_eq!((spans_text(words).as_str(), spans_text(picture).as_str()), ("See the guide or top, b end", "[build] ok"));
    }

    #[test]
    fn markdown_links_and_pictures_by_label_find_their_address() {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let text = format!("See [the docs][1] and [Home].\n\n![a dot][dot]\n\n[1]: https://a.com\n[home]: https://b.com\n[dot]: data:image/png;base64,{}\n", base64_encode(png.get_ref()));
        let d = markdown(&text, None);
        let Block::Para(p) = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        let links: Vec<_> = p.iter().filter_map(|s| s.link.as_deref().map(|l| (s.text.as_str(), l))).collect();
        assert_eq!(links, [("the docs", "https://a.com"), ("Home", "https://b.com")]);
        assert!(matches!(&d.blocks[1], Block::Image(i) if i.width == 3 && i.alt == "a dot"), "{:?}", d.blocks);
    }

    #[test]
    fn the_cells_after_a_merged_one_stay_in_their_column_in_a_web_page() {
        let d = html("<table><tr><td colspan=2>wide<td rowspan=3>tall<tr><td rowspan=2>a<td>b<tr><td>c</table>", None);
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        let text: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| spans_text(c)).collect()).collect();
        assert_eq!(text, [["wide", "", "tall"], ["a", "b", ""], ["", "c", ""]]);
    }

    #[test]
    fn a_page_full_of_huge_merged_cells_stays_small() {
        let d = html(&format!("<table>{}</table>", "<tr><td colspan=1000 rowspan=1000>x".repeat(2000)), None);
        let Block::Table { rows, .. } = &d.blocks[0] else { panic!("no table") };
        assert_eq!(rows.len(), 2000);
        assert!(rows.iter().map(Vec::len).sum::<usize>() <= 2000 + super::MAX_COVERED);
    }

    #[test]
    fn html_is_read_leniently() {
        let d = html("<html><head><title>T</title><style>p{}</style></head><body><h2>Head &amp; Co</h2><p>one <b>two</b><br>three<p>next<ul><li>a<li>b<ul><li>c</ul></ul><pre>x  y\n z</pre><table><tr><th>h<th>i<tr><td>1<td>2</table><script>alert(1)</script></body></html>", None);
        assert!(matches!(&d.blocks[0], Block::Heading(2, s) if spans_text(s) == "Head & Co"));
        let Block::Para(p) = &d.blocks[1] else { panic!("{:?}", d.blocks) };
        assert_eq!(spans_text(p), "one two\nthree");
        assert!(matches!(&d.blocks[2], Block::Para(s) if spans_text(s) == "next"));
        let Block::List { items, .. } = &d.blocks[3] else { panic!("{:?}", d.blocks) };
        assert_eq!(items.len(), 2, "li without end tags");
        assert!(matches!(items[1].last(), Some(Block::List { .. })));
        assert!(matches!(&d.blocks[4], Block::Code(c) if c == "x  y\n z"));
        assert!(matches!(&d.blocks[5], Block::Table { rows, header: true } if rows.len() == 2));
        assert_eq!(d.blocks.len(), 6, "no script text");
    }

    #[test]
    fn the_numbers_a_page_gives_its_list_items_are_kept() {
        let md = |page: &str| crate::doc_write::markdown(&html(page, None), &mut Vec::new());
        assert_eq!(md("<ol><li>a<li value=\"5\">b<li>c<li value=6>d</ol>"), "1. a\n\n5) b\n6) c\n\n6. d\n");
        assert_eq!(md("<ol reversed><li>a<ol><li>x<li>y</ol><li>b</ol>"), "2. a\n   1. x\n   2. y\n\n1) b\n");
        assert_eq!(md("<ol reversed start=10><li>a<li>b<li value=3>c<li>d</ol>"), "10. a\n\n9) b\n\n3. c\n\n2) d\n");
        assert_eq!(md("<ul reversed><li value=4>a<li>b</ul><ol start=2><li value=2>a<li value=x>b</ol>"), "- a\n- b\n\n2. a\n3. b\n", "dots have no number");
    }

    /// Old pages put a form around a table's rows or a row's cells: a browser shows them all the same.
    #[test]
    fn table_rows_and_cells_inside_a_form_or_a_div_are_kept() {
        let d = html("<table><thead><tr><th>Item<th>Price</tr></thead><form action=x><tr><td>Milk<td>2</tr></form><tbody><div class=row><tr><td>Bread<td>3</tr></div></tbody><tr><form><td>Eggs</td><td>4</td></form></tr><template><tr><td>model<td>0</tr></template></table>", None);
        let [Block::Table { rows, header: true }] = &d.blocks[..] else { panic!("{:?}", d.blocks) };
        let text: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| spans_text(c)).collect()).collect();
        assert_eq!(text, [["Item", "Price"], ["Milk", "2"], ["Bread", "3"], ["Eggs", "4"]]);
    }

    #[test]
    fn a_page_without_the_end_of_its_head_keeps_its_words() {
        let words = |page: &str| {
            let d = html(page, None);
            let text: Vec<String> = d.blocks.iter().map(|b| if let Block::Heading(_, s) | Block::Para(s) = b { spans_text(s) } else { panic!("{b:?}") }).collect();
            (d.title, text.join("|"))
        };
        let all = ("T".to_string(), "Hi|there".to_string());
        assert_eq!(words("<html><head><meta charset=utf-8><title>T</title><body><h1>Hi</h1><p>there</p></body></html>"), all);
        assert_eq!(words("<head>\n<title>T</title><style>p{}</style><script>1<2</script><link href=a.css>\n<h1>Hi</h1><p>there"), all);
        // what does stand in a head does not end it, and neither does what is inside it
        assert_eq!(words("<head><noscript><p>no</p><p>no</p></noscript><noframes>no</noframes><base href=/><title>T</title></head><h1>Hi</h1><p>there"), all);
        assert_eq!(words("<head>\n<title>T</title>\n<meta name=a>\n</head><b>Hi</b>|there"), all);
    }

    #[test]
    fn words_before_and_after_a_page_break_in_a_word_paragraph_stay_apart() {
        use std::io::Write as _;
        let run = |t: &str| format!("<w:r><w:t>{t}</w:t></w:r>");
        let page = "<w:r><w:br w:type=\"page\"/></w:r>";
        let code = "<w:pPr><w:pStyle w:val=\"Code\"/></w:pPr>";
        let lines = [run("end of one") + page + &run("start of two"), page.to_string() + &run("next page"), run("last") + page, page.to_string(), format!("{code}{page}{}", run("x = 1"))];
        let body = lines.map(|l| format!("<w:p>{l}</w:p>")).concat();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/styles.xml", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"<w:styles xmlns:w=\"w\"><w:style w:styleId=\"Code\"><w:name w:val=\"Code\"/></w:style></w:styles>").unwrap();
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\"><w:body>{body}</w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert_eq!(crate::doc_write::txt(&d, &mut Vec::new()), "end of one\nstart of two\n\nnext page\n\nlast\n\n    x = 1\n");
    }

    /// Word wraps runs written in another direction (Arabic or Hebrew, and text pasted with direction marks) in `w:dir` or `w:bdo`.
    #[test]
    fn words_of_a_word_file_with_their_own_direction_are_kept() {
        use std::io::Write as _;
        let run = |t: &str| format!("<w:r><w:t xml:space=\"preserve\">{t}</w:t></w:r>");
        let body = format!("<w:p>{}<w:dir w:val=\"rtl\">{}</w:dir><w:bdo w:val=\"ltr\">{}</w:bdo></w:p>", run("one "), run("two "), run("three"));
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\"><w:body>{body}</w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "one two three"), "{:?}", d.blocks);
    }

    #[test]
    fn the_ticks_of_a_pages_to_do_list_are_kept() {
        // (the page the converter itself makes of a Markdown file)
        let page = crate::text::convert_text("- [ ] milk\n- [x] bread\n", crate::text::TextFormat::Md, crate::text::TextFormat::Html, "list").unwrap();
        let d = html(&page, None);
        assert_eq!(crate::doc_write::txt(&d, &mut Vec::new()), "- [ ] milk\n- [x] bread\n");
        let form = html("<p><label><input value=a TYPE=CheckBox CHECKED>One</label> <input type=text value=b> <input type=\"checkbox\">two</p>", None);
        assert!(matches!(&form.blocks[..], [Block::Para(s)] if spans_text(s) == "[x] One [ ] two"), "{:?}", form.blocks);
    }

    #[test]
    fn a_term_without_an_end_tag_ends_at_its_meaning() {
        let d = html("<dl><dt>CPU<dd>a chip<dt>RAM<dd>memory<dl><dt>DDR<dd>a kind</dl></dl>", None);
        let text: Vec<(String, bool)> = d.blocks.iter().map(|b| if let Block::Para(s) = b { (spans_text(s), s[0].bold) } else { panic!("{b:?}") }).collect();
        let text: Vec<(&str, bool)> = text.iter().map(|(t, b)| (t.as_str(), *b)).collect();
        assert_eq!(text, [("CPU", true), ("a chip", false), ("RAM", true), ("memory", false), ("DDR", true), ("a kind", false)]);
    }

    #[test]
    fn a_link_of_a_word_file_leads_to_its_place_on_the_page() {
        use std::io::Write as _;
        let run = |t: &str| format!("<w:r><w:t>{t}</w:t></w:r>");
        let mark = |kind: &str| format!("<w:r><w:fldChar w:fldCharType=\"{kind}\"/></w:r>");
        let field = |code: &str| format!("<w:p>{}<w:r><w:instrText> {code} </w:instrText></w:r>{}{}{}</w:p>", mark("begin"), mark("separate"), run("x"), mark("end"));
        let link = |id: &str, more: &str| format!("<w:p><w:hyperlink r:id=\"{id}\"{more}>{}</w:hyperlink></w:p>", run("x"));
        let body = [
            link("a", " w:anchor=\"use\""),
            link("a", ""),
            link("b", " w:anchor=\"use\""),
            field("HYPERLINK \"https://a.example/page\" \\l \"use\""),
            field("HYPERLINK \"https://a.example/page\" \\o \"a tip\""),
            field("HYPERLINK \\l \"use\""),
            format!("<w:p><w:hyperlink w:anchor=\"use\">{}</w:hyperlink></w:p>", run("x")),
        ];
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/_rels/document.xml.rels", zip::write::SimpleFileOptions::default()).unwrap();
        let rel = |id: &str, to: &str| format!("<Relationship Id=\"{id}\" Type=\"x/hyperlink\" Target=\"{to}\" TargetMode=\"External\"/>");
        write!(z, "<Relationships>{}{}</Relationships>", rel("a", "https://a.example/page"), rel("b", "https://a.example/page#top")).unwrap();
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\" xmlns:r=\"r\"><w:body>{}</w:body></w:document>", body.concat()).unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        let links: Vec<Option<&str>> = d.blocks.iter().map(|b| if let Block::Para(s) = b { s[0].link.as_deref() } else { panic!("{b:?}") }).collect();
        let (whole, page) = (Some("https://a.example/page#use"), Some("https://a.example/page"));
        assert_eq!(links, [whole, page, Some("https://a.example/page#top"), whole, page, None, None]);
    }

    #[test]
    fn a_link_without_quotes_may_end_in_a_slash() {
        let d = html("<p>go <a href=http://a.com/>home</a> now <a id=\"x\"/>end <img src=no/>", None);
        let Block::Para(p) = &d.blocks[0] else { panic!("{:?}", d.blocks) };
        assert!(p.iter().any(|s| s.text == "home" && s.link.as_deref() == Some("http://a.com/")), "{p:?}");
        assert_eq!(spans_text(p), "go home now end");
    }

    /// The shape is as Google Docs and Pandoc write it.
    #[test]
    fn horizontal_lines_of_a_word_file_are_kept() {
        use std::io::Write as _;
        let shape = |more: &str| format!("<w:p><w:r><w:pict><v:rect style=\"width:0;height:1.5pt\" o:hralign=\"center\" o:hrstd=\"t\"{more}/></w:pict></w:r></w:p>");
        let border = |sides: &[(&str, &str)]| format!("<w:p><w:pPr><w:pBdr>{}</w:pBdr></w:pPr></w:p>", sides.iter().map(|(side, look)| format!("<w:{side} w:val=\"{look}\"/>")).collect::<String>());
        let cases = [
            (shape(" o:hr=\"t\""), true),
            (shape(""), false),
            (border(&[("top", "nil"), ("bottom", "single")]), true),
            (border(&[("bottom", "none")]), false),
            (border(&[("top", "single"), ("left", "single"), ("bottom", "single"), ("right", "single")]), false),
        ];
        for (line, kept) in cases {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            write!(z, "<w:document xmlns:w=\"w\" xmlns:v=\"v\" xmlns:o=\"o\"><w:body><w:p><w:r><w:t>a</w:t></w:r></w:p>{line}<w:p/></w:body></w:document>").unwrap();
            let d = docx(&z.finish().unwrap().into_inner()).unwrap();
            assert_eq!(d.blocks.get(1) == Some(&Block::Rule), kept, "{line}: {:?}", d.blocks);
        }
        let d = Document { blocks: vec![Block::Para(vec![Span::plain("a")]), Block::Rule, Block::Para(vec![Span::plain("b")])], ..Document::default() };
        let written = crate::doc_write::docx(&d, &mut Vec::new()).unwrap();
        assert_eq!(docx(&written).unwrap().blocks, d.blocks);
    }

    /// Insert Symbol, and the arrow Word makes of `-->`, name a font and a number instead of a character.
    #[test]
    fn the_symbols_of_a_word_file_are_kept() {
        use std::io::Write as _;
        let run = |t: &str| format!("<w:r><w:t xml:space=\"preserve\">{t}</w:t></w:r>");
        let sym = |font: &str, code: &str| format!("<w:r><w:sym w:font=\"{font}\" w:char=\"{code}\"/></w:r>");
        let body = [run("5 "), sym("Symbol", "F0B0"), run("C "), sym("Wingdings", "F0E0"), run(" "), sym("Symbol", "F061"), sym("Symbol", "0057"), run(" "), sym("Wingdings", "F0FE"), sym("Wingdings", "F0A8"), run(" "), sym("Segoe UI Symbol", "2713"), sym("Webdings", "F04E")].concat();
        let hidden = "<w:r><w:rPr><w:vanish/></w:rPr><w:sym w:font=\"Symbol\" w:char=\"F062\"/></w:r>";
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "<w:document xmlns:w=\"w\"><w:body><w:p>{body}{hidden}</w:p></w:body></w:document>").unwrap();
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[..], [Block::Para(s)] if spans_text(s) == "5 \u{b0}C \u{2192} \u{3b1}\u{3a9} \u{2611}\u{25fb} \u{2713}"), "{:?}", d.blocks);
        assert_eq!(d.notes, ["some characters of a symbol font are not carried"]);
    }

    const RED: [u8; 3] = [220, 20, 20];
    const GREEN: [u8; 3] = [20, 180, 20];
    const BLUE: [u8; 3] = [20, 20, 220];
    const GREY: [u8; 3] = [128, 128, 128];

    /// 32 x 16 pixels with a colour in each corner (red and green above, blue and grey below), and a note (EXIF) that says how to turn it.
    fn picture_with_turn(orientation: u8, mut encoder: impl image::ImageEncoder) {
        let img = image::RgbImage::from_fn(32, 16, |x, y| {
            image::Rgb(match (x < 16, y < 8) {
                (true, true) => RED,
                (false, true) => GREEN,
                (true, false) => BLUE,
                (false, false) => GREY,
            })
        });
        let note = [b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".as_slice(), &[orientation, 0, 0, 0], &[0; 4]].concat();
        encoder.set_exif_metadata(note).unwrap();
        encoder.set_icc_profile(b"a colour profile".to_vec()).unwrap();
        encoder.write_image(&img, 32, 16, image::ExtendedColorType::Rgb8).unwrap();
    }

    fn jpeg_with_turn(orientation: u8) -> Vec<u8> {
        let mut out = Vec::new();
        picture_with_turn(orientation, image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95));
        out
    }

    /// The colours in the corners: above left, above right, below left, below right.
    fn corners(img: &Image) -> [[u8; 3]; 4] {
        let pixels = image::load_from_memory(&img.data).unwrap().to_rgb8();
        assert_eq!((img.width, img.height), pixels.dimensions());
        let (w, h) = (img.width, img.height);
        let nearest = |x: u32, y: u32| {
            let p = pixels.get_pixel(x, y).0;
            let far = |c: &[u8; 3]| c.iter().zip(p).map(|(a, b)| u32::from(a.abs_diff(b))).sum::<u32>();
            [RED, GREEN, BLUE, GREY].into_iter().min_by_key(far).unwrap()
        };
        [nearest(2, 2), nearest(w - 3, 2), nearest(2, h - 3), nearest(w - 3, h - 3)]
    }

    fn only_image(d: &Document) -> &Image {
        match &d.blocks[..] {
            [Block::Image(i)] => i,
            other => panic!("one picture was expected: {other:?}"),
        }
    }

    #[test]
    fn a_phone_photo_in_a_page_is_upright_in_the_converted_file() {
        let cases = [
            (2, (32, 16), [GREEN, RED, GREY, BLUE]),
            (3, (32, 16), [GREY, BLUE, GREEN, RED]),
            (4, (32, 16), [BLUE, GREY, RED, GREEN]),
            (5, (16, 32), [RED, BLUE, GREEN, GREY]),
            (6, (16, 32), [BLUE, RED, GREY, GREEN]),
            (7, (16, 32), [GREY, GREEN, BLUE, RED]),
            (8, (16, 32), [GREEN, GREY, RED, BLUE]),
        ];
        for (orientation, size, colours) in cases {
            let src = format!("data:image/jpeg;base64,{}", base64_encode(&jpeg_with_turn(orientation)));
            for doc in [markdown(&format!("![photo]({src})"), None), html(&format!("<img src=\"{src}\" alt=\"photo\">"), None)] {
                let img = only_image(&doc);
                assert_eq!((img.ext, (img.width, img.height), corners(img)), ("jpg", size, colours), "orientation {orientation}");
                assert_eq!(turned_upright(&img.data), None, "orientation {orientation}: nothing turns it a second time");
                assert!(img.data.windows(16).any(|b| b == b"a colour profile"), "orientation {orientation}: the colour profile stays");
            }
        }
    }

    #[test]
    fn a_photo_beside_a_markdown_file_is_upright_in_the_converted_file() {
        let dir = std::env::temp_dir().join(format!("rf-convert-turned-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = Vec::new();
        picture_with_turn(6, image::codecs::png::PngEncoder::new(&mut png));
        std::fs::write(dir.join("photo.jpg"), jpeg_with_turn(6)).unwrap();
        std::fs::write(dir.join("photo.png"), png).unwrap();
        let docs = ["photo.jpg", "photo.png"].map(|name| markdown(&format!("![photo]({name})"), Some(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
        for (doc, ext) in docs.iter().zip(["jpg", "png"]) {
            let img = only_image(doc);
            assert_eq!((img.ext, corners(img)), (ext, [BLUE, RED, GREY, GREEN]));
            let mut decoder = image::ImageReader::new(Cursor::new(&img.data)).with_guessed_format().unwrap().into_decoder().unwrap();
            let profile = image::ImageDecoder::icc_profile(&mut decoder).unwrap();
            assert_eq!(profile.as_deref(), Some(b"a colour profile".as_slice()), "the colour profile of the {ext} stays");
        }
    }

    #[test]
    fn a_photo_that_is_upright_already_is_not_written_anew() {
        for orientation in [0, 1, 9] {
            let jpeg = jpeg_with_turn(orientation);
            let doc = markdown(&format!("![photo](data:image/jpeg;base64,{})", base64_encode(&jpeg)), None);
            assert!(only_image(&doc).data == jpeg, "orientation {orientation}: the same bytes");
        }
    }

    #[test]
    fn a_phone_photo_in_a_book_is_upright_in_the_converted_file() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut put = |name: &str, data: &[u8]| {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, data).unwrap();
        };
        put("META-INF/container.xml", b"<container><rootfiles><rootfile full-path=\"book.opf\"/></rootfiles></container>");
        put("book.opf", b"<package><manifest><item id=\"c\" href=\"c.xhtml\" media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"c\"/></spine></package>");
        put("c.xhtml", b"<html><body><img src=\"photo.jpg\" alt=\"photo\"/></body></html>");
        put("photo.jpg", &jpeg_with_turn(6));
        let back = epub(&z.finish().unwrap().into_inner()).unwrap();
        let photo = back.blocks.iter().find_map(|b| if let Block::Image(i) = b { Some(i) } else { None }).unwrap();
        assert_eq!(corners(photo), [BLUE, RED, GREY, GREEN]);
    }

    #[test]
    fn base64_round_trips_and_resolves_paths() {
        for s in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0, 255, 128, 7]] {
            assert_eq!(base64_decode(&base64_encode(s)).unwrap(), s);
        }
        assert_eq!(resolve_in_zip("OEBPS/text/c1.xhtml", "../img/a%20b.png#x"), "OEBPS/img/a b.png");
        assert_eq!(resolve_in_zip("content.opf", "x/y.html"), "x/y.html");
    }

    /// A Word file as Word writes it: the list is in the paragraph style, a footnote and a header have text, a bold run follows a field.
    #[test]
    fn a_docx_with_styled_lists_footnotes_and_headers_says_what_it_leaves_out() {
        use std::io::Write;
        let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        let mut put = |n: &str, d: String| {
            z.start_file(n, o).unwrap();
            z.write_all(d.as_bytes()).unwrap();
        };
        put("word/document.xml", format!("<w:document {w}><w:body><w:p><w:pPr><w:pStyle w:val=\"ListBullet\"/></w:pPr><w:r><w:t>one</w:t></w:r></w:p><w:p><w:pPr><w:pStyle w:val=\"ListBullet\"/></w:pPr><w:r><w:t>two</w:t></w:r></w:p><w:p><w:r><w:t>plain</w:t></w:r></w:p></w:body></w:document>"));
        put("word/styles.xml", format!("<w:styles {w}><w:style w:type=\"paragraph\" w:styleId=\"ListBullet\"><w:name w:val=\"List Bullet\"/><w:pPr><w:numPr><w:numId w:val=\"3\"/></w:numPr></w:pPr></w:style></w:styles>"));
        put("word/numbering.xml", format!("<w:numbering {w}><w:abstractNum w:abstractNumId=\"7\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"bullet\"/></w:lvl></w:abstractNum><w:num w:numId=\"3\"><w:abstractNumId w:val=\"7\"/></w:num></w:numbering>"));
        put("word/footnotes.xml", format!("<w:footnotes {w}><w:footnote w:type=\"separator\" w:id=\"-1\"><w:p/></w:footnote><w:footnote w:id=\"1\"><w:p><w:r><w:t>a note</w:t></w:r></w:p></w:footnote></w:footnotes>"));
        put("word/header1.xml", format!("<w:hdr {w}><w:p><w:r><w:t>Company</w:t></w:r></w:p></w:hdr>"));
        let d = docx(&z.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(&d.blocks[0], Block::List { ordered: false, items, .. } if items.len() == 2));
        assert!(matches!(&d.blocks[1], Block::Para(_)));
        assert_eq!(d.notes, ["footnotes and endnotes are not carried", "headers and footers are not carried"]);
    }

    #[test]
    fn a_picture_inside_a_drawing_is_kept() {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let src = base64_encode(png.get_ref());
        let d = html(&format!("<body><svg viewBox=\"0 0 3 2\"><title>c</title><g><image xlink:href=\"data:image/png;base64,{src}\"/></g><text>no</text></svg><p>one</p>"), None);
        assert!(matches!(&d.blocks[..], [Block::Image(i), Block::Para(_)] if i.width == 3), "{:?}", d.blocks);
    }
}
