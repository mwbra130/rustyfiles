//! Text files into one another: plain text, Markdown and HTML (the converter's next easy step after pictures; asked for on Discord,
//! 2026-12-05: "txt to .md"). Everything here is pure Rust and works on the text alone:
//!
//! * text → Markdown: the same text, with Markdown's own signs escaped and each line break kept, so that it reads back as it was;
//! * text → HTML, Markdown → HTML: a whole page (UTF-8, the file's name as its title); Markdown as GitHub writes it (tables, task
//!   lists, strikethrough). HTML written inside the Markdown is kept, as GitHub shows it (a README's centred logo), but the page
//!   says that no script of it may run (a Content-Security-Policy), and `javascript:` links are not made;
//! * Markdown → text, HTML → text: the words, with the paragraphs, headings, list items and table rows on lines of their own.
//!
//! HTML → Markdown is not offered: a page's layout rarely comes back as Markdown, and a rough one would be called a conversion.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::doc::Level;

/// A text format the converter reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFormat {
    Txt,
    Md,
    Html,
}

/// A text file larger than this is not converted (it is read whole).
pub const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;

impl TextFormat {
    pub const ALL: [TextFormat; 3] = [TextFormat::Txt, TextFormat::Md, TextFormat::Html];

    /// The format of an extension (lower case, no dot).
    pub fn of_ext(ext: &str) -> Option<TextFormat> {
        match ext {
            "txt" | "text" => Some(TextFormat::Txt),
            "md" | "markdown" => Some(TextFormat::Md),
            "html" | "htm" => Some(TextFormat::Html),
            _ => None,
        }
    }

    /// The extension a new file of this format gets.
    pub fn ext(self) -> &'static str {
        match self {
            TextFormat::Txt => "txt",
            TextFormat::Md => "md",
            TextFormat::Html => "html",
        }
    }

    /// The name shown in the menu.
    pub fn label(self) -> &'static str {
        match self {
            TextFormat::Txt => "TXT",
            TextFormat::Md => "Markdown",
            TextFormat::Html => "HTML",
        }
    }

    /// What a file of this format can be turned into.
    fn targets(self) -> &'static [TextFormat] {
        match self {
            TextFormat::Txt => &[TextFormat::Md, TextFormat::Html],
            TextFormat::Md => &[TextFormat::Html, TextFormat::Txt],
            TextFormat::Html => &[TextFormat::Txt],
        }
    }
}

/// The targets to offer for a selection of files with these extensions (lower case, no dot): the ones every file can be turned into.
/// Nothing when the selection is empty or one of the files is no text file of these formats.
pub fn text_targets<'a>(exts: impl IntoIterator<Item = &'a str>) -> Vec<TextFormat> {
    let mut common: Option<Vec<TextFormat>> = None;
    for ext in exts {
        let Some(f) = TextFormat::of_ext(ext) else { return Vec::new() };
        common = Some(match common {
            None => f.targets().to_vec(),
            Some(so_far) => so_far.into_iter().filter(|t| f.targets().contains(t)).collect(),
        });
    }
    common.unwrap_or_default()
}

/// The characters of the codes 0x80-0x9F in Windows-1254.
const HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}',
    '\u{2039}', '\u{0152}', '\u{8D}', '\u{8E}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}',
    '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{9D}', '\u{9E}', '\u{0178}',
];

/// A text file's bytes as text: UTF-8 (with or without its mark), or UTF-16 with its mark. A file whose first byte that is no UTF-8
/// comes before any UTF-8 letter is read as Windows-1254, the Turkish ANSI page Notepad and Excel used to write.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    let bad = match std::str::from_utf8(bytes) {
        Ok(text) => return text.to_string(),
        Err(bad) => bad,
    };
    // UTF-8 with a fault in it stays UTF-8: a file cut off inside its last character, or a stray byte after letters that were UTF-8
    if bad.error_len().is_none() || !bytes[..bad.valid_up_to()].is_ascii() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    // not UTF-8: the Turkish ANSI page (Windows-1254). Besides the Turkish letters it differs from Latin-1 in 0x80-0x9F: the euro
    // sign, curly quotes and dashes there, not control characters; the seven codes it leaves free stay as they are
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => HIGH[usize::from(b - 0x80)],
            0xD0 => 'Ğ',
            0xDD => 'İ',
            0xDE => 'Ş',
            0xF0 => 'ğ',
            0xFD => 'ı',
            0xFE => 'ş',
            b => b as char,
        })
        .collect()
}

/// `text` (of format `from`) as format `to`. `title` names an HTML page. An error for a pair that is not offered.
pub fn convert_text(text: &str, from: TextFormat, to: TextFormat, title: &str) -> anyhow::Result<String> {
    let text = text.replace("\r\n", "\n");
    Ok(match (from, to) {
        (TextFormat::Txt, TextFormat::Md) => plain_to_markdown(&text),
        (TextFormat::Txt, TextFormat::Html) => page(title, &plain_to_html_body(&text)),
        (TextFormat::Md, TextFormat::Html) => {
            let mut options = markdown::Options::gfm();
            // (the properties a notes program or a site writer keeps above the text are no part of it)
            options.parse.constructs.frontmatter = true;
            // (the page itself forbids scripts: see `page`)
            options.compile.allow_dangerous_html = true;
            let body = markdown::to_html_with_options(&heading_signs(&text), &options).map_err(|m| anyhow::anyhow!("{m}"))?;
            page(title, &body)
        }
        (TextFormat::Md, TextFormat::Txt) => {
            let mut options = markdown::ParseOptions::gfm();
            options.constructs.frontmatter = true;
            let mut tree = markdown::to_mdast(&heading_signs(&text), &options).map_err(|m| anyhow::anyhow!("{m}"))?;
            let mut addresses = std::collections::HashMap::new();
            link_addresses(&tree, &mut addresses);
            resolve_links(&mut tree, &addresses);
            let mut out = String::new();
            md_plain(&tree, &mut out, 0);
            tidy_lines(&out)
        }
        (TextFormat::Html, TextFormat::Txt) => html_to_plain(&text),
        (a, b) => anyhow::bail!("{} cannot be turned into {}", a.label(), b.label()),
    })
}

/// Markdown whose headings keep a `#` at the start of their text (`## #1 rule`).
///
/// WHY: the parser drops it, so the heading reads "1 rule" (markdown-rs #276). With a backslash before it, it stays.
pub fn heading_signs(md: &str) -> std::borrow::Cow<'_, str> {
    // (`#`, a space and another `#`: hardly any file has that, and the others are not parsed twice)
    let signs = md.match_indices('#').any(|(i, _)| {
        let rest = md[i + 1..].trim_start_matches([' ', '\t']);
        rest.starts_with('#') && rest.len() < md.len() - i - 1
    });
    if !signs {
        return md.into();
    }
    // (the parser can panic on a file, markdown-rs #275: who reads the text deals with that)
    let tree = std::panic::catch_unwind(|| {
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.frontmatter = true;
        markdown::to_mdast(md, &options)
    });
    let Ok(Ok(tree)) = tree else { return md.into() };
    let mut at = Vec::new();
    signs_in_headings(&tree, md, &mut at);
    let mut out = String::with_capacity(md.len() + at.len());
    let mut from = 0;
    for i in at {
        out.push_str(&md[from..i]);
        out.push('\\');
        from = i;
    }
    out.push_str(&md[from..]);
    out.into()
}

/// Where the text of each heading begins that starts with a `#`, in the order of the text.
fn signs_in_headings(node: &markdown::mdast::Node, md: &str, out: &mut Vec<usize>) {
    if let markdown::mdast::Node::Heading(h) = node {
        let Some(line) = h.position.as_ref().and_then(|p| md.get(p.start.offset..p.end.offset)) else { return };
        let marked = line.trim_start_matches('#');
        let text = marked.trim_start_matches([' ', '\t']);
        // (`# #` is an empty heading with its end marked)
        let only_end = text.trim_start_matches('#').trim().is_empty();
        if marked.len() < line.len() && text.len() < marked.len() && text.starts_with('#') && !only_end {
            out.extend(h.position.as_ref().map(|p| p.end.offset - text.len()));
        }
        return;
    }
    for c in node.children().into_iter().flatten() {
        signs_in_headings(c, md, out);
    }
}

/// One text file converted: `source` read, turned into `to`, written next to it under a free name. Gives the new file.
pub fn convert_text_file(source: &Path, to: TextFormat) -> anyhow::Result<PathBuf> {
    let from = TextFormat::of_ext(&crate::ext_of(source)).ok_or_else(|| anyhow::anyhow!("{} is no text file the converter takes", source.display()))?;
    let size = std::fs::metadata(source)?.len();
    anyhow::ensure!(size <= MAX_TEXT_BYTES, "the file is larger than {} MB", MAX_TEXT_BYTES / 1024 / 1024);
    let text = decode_text(&std::fs::read(source)?);
    let title = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let out = convert_text(&text, from, to, &title)?;
    let dir = source.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", source.display()))?;
    Ok(crate::write_new(dir, &crate::target_name(source, to.ext()), out.as_bytes())?)
}

/// Whether a web address that Markdown makes a link by itself begins at `rest`; `before` is the character in front of it. `https://`
/// can follow anything but a Latin letter (Chinese has no space there), `www.` only a space or one of a few signs.
fn begins_address(rest: &str, before: Option<char>) -> bool {
    let starts = |with: &str| rest.get(..with.len()).is_some_and(|s| s.eq_ignore_ascii_case(with));
    // (`https://*.example.com` is none)
    let site = |with: &str| starts(with) && rest[with.len()..].starts_with(char::is_alphanumeric);
    if site("http://") || site("https://") {
        return !before.is_some_and(|c| c.is_ascii_alphabetic());
    }
    starts("www.") && before.is_none_or(|c| c.is_whitespace() || "(*_~[]".contains(c))
}

/// The web address at the start of `text`. It ends before a space, a sign that no address has, or a bracket that was opened in front of
/// the address. Punctuation at its end is no part of it, nor of Markdown's link.
fn address(text: &str) -> &str {
    let (mut round, mut square) = (0, 0);
    let end = text.find(|c: char| {
        round += i32::from(c == '(') - i32::from(c == ')');
        square += i32::from(c == '[') - i32::from(c == ']');
        round < 0 || square < 0 || c.is_whitespace() || "\\`<>|\"".contains(c)
    });
    let mut address = &text[..end.unwrap_or(text.len())];
    loop {
        let shorter = address.trim_end_matches(|c| "?!.,:*_~'".contains(c));
        let shorter = match shorter.strip_suffix(';') {
            // (`&copy;` at the end is the sign, not a part of the link)
            Some(s) => s.trim_end_matches(|c: char| c.is_ascii_alphabetic()).strip_suffix('&').unwrap_or(s),
            None => shorter,
        };
        if shorter.len() == address.len() {
            return address;
        }
        address = shorter;
    }
}

/// Whether the last word of `text` holds a web address.
pub(crate) fn ends_in_address(text: &str) -> bool {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or("");
    let mut before = None;
    word.char_indices().any(|(i, c)| begins_address(&word[i..], before.replace(c)))
}

/// The signs Markdown acts on, wherever they are in a line.
const SIGNS: [char; 11] = ['\\', '`', '*', '_', '[', ']', '<', '>', '|', '~', '&'];

/// `text` with each of these signs escaped, in a web address too. For the words of a link: an address in them is no link of its own.
pub(crate) fn escape_signs(text: &str) -> String {
    text.chars().flat_map(|c| SIGNS.contains(&c).then_some('\\').into_iter().chain([c])).collect()
}

/// `text` with the signs Markdown acts on escaped. Not those inside a web address: Markdown makes it a link by itself, and there a
/// backslash is a part of the address, so the link led nowhere (issue #8591). So is a backslash right after it, as for the bracket in
/// `[https://example.com]`. There the address is written as `<https://example.com>`, which ends the link in the right place.
pub(crate) fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let (mut rest, mut before) = (text, None);
    while let Some(c) = rest.chars().next() {
        if !begins_address(rest, before) {
            if SIGNS.contains(&c) {
                out.push('\\');
            }
            out.push(c);
            (rest, before) = (&rest[c.len_utf8()..], Some(c));
            continue;
        }
        let address = address(rest);
        (rest, before) = (&rest[address.len()..], address.chars().last());
        // (Markdown's link goes on to the next space, without the punctuation before that)
        let ends_there = rest.chars().take_while(|c| !c.is_ascii_whitespace()).all(|c| "?!.,:;'\")".contains(c));
        let reference = |part: &str| part.split_once(';').is_some_and(|(name, _)| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '#'));
        if ends_there {
            out.push_str(address);
        } else if c.eq_ignore_ascii_case(&'h') && !address.split('&').skip(1).any(reference) {
            let _ = write!(out, "<{address}>");
        } else {
            // `www.` can't be written that way, nor can an address with `&amp;` in it. A backslash near its start keeps it a plain text
            out.push_str(&escape_signs(address).replace("://", "\\://").replacen('.', "\\.", 1));
        }
    }
    out
}

/// Plain text that reads back the same as Markdown: the signs Markdown acts on are escaped, a line that would start a heading, a
/// quote or a list is escaped at its start, and every line break inside a paragraph is kept (a backslash at its end, or two spaces
/// after a web address, which would take the backslash in).
fn plain_to_markdown(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (i, line) in lines.iter().enumerate() {
        let esc = escape_markdown(line);
        // a line's start that would make it a heading, a list item or a rule
        let lead = esc.len() - esc.trim_start().len();
        let (pad, rest) = esc.split_at(lead);
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let rest = if rest.starts_with(['#', '-', '+', '=']) {
            format!("\\{rest}")
        } else if digits > 0 && rest[digits..].starts_with(['.', ')']) {
            format!("{}\\{}", &rest[..digits], &rest[digits..])
        } else {
            rest.to_string()
        };
        // (four columns of indent, or a tab, would make a code block: written as references they keep the indent as it was; a line of
        // spaces alone stays an empty line, which is what parts two paragraphs)
        let pad = if rest.is_empty() {
            String::new()
        } else if lead >= 4 || pad.contains('\t') {
            pad.replace(' ', "&#32;").replace('\t', "&#9;")
        } else {
            pad.to_string()
        };
        out.push_str(&pad);
        out.push_str(&rest);
        let next_blank = lines.get(i + 1).is_none_or(|l| l.trim().is_empty());
        if i + 1 < lines.len() {
            // a line inside a paragraph: a hard break keeps it a line of its own
            if !line.trim().is_empty() && !next_blank {
                out.push_str(if ends_in_address(line) { "  " } else { "\\" });
            }
            out.push('\n');
        }
    }
    out
}

/// Plain text as an HTML page's body: the paragraphs (between empty lines) as `<p>`, their lines kept with `<br>`.
fn plain_to_html_body(text: &str) -> String {
    let mut out = String::new();
    for para in text.split("\n\n").map(|p| p.trim_matches('\n')).filter(|p| !p.trim().is_empty()) {
        out.push_str("<p>");
        out.push_str(&escape_html(para).replace('\n', "<br>\n"));
        out.push_str("</p>\n");
    }
    out
}

pub(crate) fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// A whole HTML page around `body`, readable on its own (a narrow column, the system's font). No script, plug-in or frame runs in
/// it, whatever the body holds.
pub(crate) fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>\nbody {{ font-family: system-ui, sans-serif; max-width: 46em; margin: 2em auto; padding: 0 1em; line-height: 1.55; }}\npre, code {{ font-family: ui-monospace, Consolas, monospace; }}\npre {{ overflow-x: auto; padding: .8em; background: #f4f4f4; }}\ntable {{ border-collapse: collapse; }}\nth, td {{ border: 1px solid #ccc; padding: .3em .6em; }}\nimg {{ max-width: 100%; }}\n</style>\n</head>\n<body>\n{}</body>\n</html>\n",
        escape_html(title),
        body
    )
}

/// The addresses a Markdown file gives apart from its links (`[1]: https://…`), by their label; the first of a label counts.
fn link_addresses(node: &markdown::mdast::Node, out: &mut std::collections::HashMap<String, String>) {
    if let markdown::mdast::Node::Definition(d) = node {
        out.entry(d.identifier.clone()).or_insert_with(|| d.url.clone());
    }
    for c in node.children().into_iter().flatten() {
        link_addresses(c, out);
    }
}

/// Links by label (`[the docs][1]`) made links with their address, so that they are written like the others.
fn resolve_links(node: &mut markdown::mdast::Node, addresses: &std::collections::HashMap<String, String>) {
    use markdown::mdast::{Link, Node};
    if let Node::LinkReference(l) = node {
        if let Some(url) = addresses.get(&l.identifier) {
            *node = Node::Link(Link { children: std::mem::take(&mut l.children), position: l.position.take(), url: url.clone(), title: None });
        }
    }
    for c in node.children_mut().into_iter().flatten() {
        resolve_links(c, addresses);
    }
}

/// How many levels of lists are indented in plain text. Deeper ones stay at the last: a damaged page can open a list a hundred thousand
/// times, and with every level indented further its text would be gigabytes.
const MAX_INDENT: usize = 32;

/// Reads the tag `name` when it is `<sup>` or `<sub>`: what stands between it and its end becomes raised or lowered signs in `out`.
/// `open` is the level and the place of the one that is open.
pub fn level_tag(name: &str, closing: bool, out: &mut String, open: &mut Option<(Level, usize)>) {
    let level = match name {
        "sup" => Level::Above,
        "sub" => Level::Below,
        _ => return,
    };
    if !closing {
        *open = Some((level, out.len()));
    } else if let Some((level, start)) = open.take() {
        if let Some(signs) = out.get(start..).map(|text| level.signs(text)) {
            out.truncate(start);
            out.push_str(&signs);
        }
    }
}

/// [`md_plain`] for a node that stands on its own, not inside a line. HTML there is a paragraph too, also when it is a single line
/// (`<h1 align="center">Name</h1>`): the next paragraph does not go on in its line (issue #8546).
fn md_plain_block(node: &markdown::mdast::Node, out: &mut String, depth: usize) {
    let at = out.len();
    md_plain(node, out, depth);
    if matches!(node, markdown::mdast::Node::Html(_)) && !out[at..].trim().is_empty() {
        out.push_str("\n\n");
    }
}

/// The words of a Markdown tree as plain text: block things on lines of their own, list items with a dash or their number, a link's
/// address after its words when they differ, a picture as its description.
fn md_plain(node: &markdown::mdast::Node, out: &mut String, depth: usize) {
    use markdown::mdast::Node;
    let kids = |out: &mut String, depth: usize| {
        let mut level = None;
        for c in node.children().into_iter().flatten() {
            if let Node::Html(h) = c {
                let tag = h.value.trim_start_matches('<').trim_end_matches('>').trim().to_ascii_lowercase();
                level_tag(tag.trim_start_matches('/'), tag.starts_with('/'), out, &mut level);
            }
            if matches!(node, Node::Root(_) | Node::Blockquote(_) | Node::FootnoteDefinition(_)) {
                md_plain_block(c, out, depth);
            } else {
                md_plain(c, out, depth);
            }
        }
    };
    let block_end = |out: &mut String| {
        if !out.ends_with("\n\n") {
            out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
        }
    };
    match node {
        Node::Text(t) => out.push_str(&t.value),
        Node::InlineCode(c) => out.push_str(&c.value),
        Node::InlineMath(m) => out.push_str(&m.value),
        Node::Break(_) => out.push('\n'),
        Node::Code(c) => {
            out.push_str(&c.value);
            block_end(out);
        }
        Node::Math(m) => {
            out.push_str(&m.value);
            block_end(out);
        }
        // HTML written in the Markdown: its words (`md_plain_block` ends the line of a README's centred heading)
        Node::Html(h) => {
            let v = h.value.trim();
            if v.eq_ignore_ascii_case("<br>") || v.eq_ignore_ascii_case("<br/>") || v.eq_ignore_ascii_case("<br />") {
                out.push('\n');
            } else {
                out.push_str(html_to_plain(v).trim_end());
            }
        }
        Node::Yaml(_) | Node::Toml(_) | Node::Definition(_) => {}
        Node::Image(i) => out.push_str(&i.alt),
        Node::ImageReference(i) => out.push_str(&i.alt),
        Node::Link(l) => {
            let at = out.len();
            kids(out, depth);
            let words = out[at..].to_string();
            let bare = l.url.trim_start_matches("mailto:");
            if !l.url.is_empty() && words.trim() != bare && !l.url.starts_with('#') {
                let _ = write!(out, " ({})", l.url);
            }
        }
        // (a note and its mark in the text find each other by the number)
        Node::FootnoteReference(f) => {
            let _ = write!(out, "[{}]", f.label.as_ref().unwrap_or(&f.identifier));
        }
        Node::FootnoteDefinition(f) => {
            let _ = write!(out, "[{}] ", f.label.as_ref().unwrap_or(&f.identifier));
            kids(out, depth);
            block_end(out);
        }
        Node::ThematicBreak(_) => {
            out.push_str("----------");
            block_end(out);
        }
        Node::List(list) => {
            let mut n = list.start.unwrap_or(1);
            for item in &list.children {
                if list.ordered {
                    let _ = write!(out, "{n}. ");
                    n += 1;
                } else {
                    out.push_str("- ");
                }
                if let Node::ListItem(li) = item {
                    if let Some(done) = li.checked {
                        out.push_str(if done { "[x] " } else { "[ ] " });
                    }
                    let mut inner = String::new();
                    for c in &li.children {
                        md_plain_block(c, &mut inner, depth + 1);
                    }
                    // (a list item's paragraphs are not apart; its other lines and its own list are indented under the first line)
                    let inner = inner.replace("\n\n", "\n");
                    out.push_str(&inner.trim_end_matches('\n').replace('\n', if depth < MAX_INDENT { "\n  " } else { "\n" }));
                    out.push('\n');
                } else {
                    md_plain(item, out, depth + 1);
                }
            }
            if depth == 0 {
                block_end(out);
            }
        }
        Node::TableRow(_) => {
            let cells: Vec<String> = node
                .children()
                .into_iter()
                .flatten()
                .map(|c| {
                    let mut s = String::new();
                    md_plain(c, &mut s, depth);
                    s.trim().to_string()
                })
                .collect();
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
        Node::Table(_) => {
            kids(out, depth);
            block_end(out);
        }
        Node::Paragraph(_) | Node::Heading(_) | Node::Blockquote(_) => {
            kids(out, depth);
            block_end(out);
        }
        _ => kids(out, depth),
    }
}

/// Lines with their trailing spaces taken off, never more than one empty line between two, and one line end at the close.
fn tidy_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.split('\n') {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 || out.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// Where the tag `s` begins with ends: its first `>` that is not inside a quoted value (`<a title="a > b">`). A quote opens a value
/// only after a `=`; one that is never closed is not looked at.
pub(crate) fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    let mut before = ' ';
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => continue,
            None if c == '>' => return Some(i),
            None if matches!(c, '"' | '\'') && before == '=' => quote = Some(c),
            None => {}
        }
        if !c.is_whitespace() {
            before = c;
        }
    }
    s.find('>')
}

/// The number of items of the list whose content `html` begins with, those of the lists inside it left out.
fn count_items(html: &str) -> u32 {
    let (mut depth, mut items) = (0, 0);
    for tag in html.split('<').skip(1) {
        let name = tag.split(|c: char| !c.is_ascii_alphanumeric() && c != '/').next().unwrap_or("").to_ascii_lowercase();
        match name.as_str() {
            "ul" | "ol" => depth += 1,
            "/ul" | "/ol" if depth == 0 => break,
            "/ul" | "/ol" => depth -= 1,
            "li" if depth == 0 => items += 1,
            _ => {}
        }
    }
    items
}

/// The elements that have a place in a page's `<head>`.
pub(crate) const HEAD: &[&str] = &["title", "meta", "link", "base", "style", "script", "noscript", "noframes", "template"];

/// The words of an HTML page as plain text: what is in `<script>`, `<style>`, `<head>` and comments is left out, block elements
/// (paragraphs, headings, list items, table rows, `<br>`) end their line, table cells are apart by a tab, a picture is its
/// description, the usual character references are read. Spaces and line ends inside the text count as one space, except inside `<pre>`.
fn html_to_plain(html: &str) -> String {
    const BLOCKS: &[&str] = &[
        "p", "div", "br", "hr", "h1", "h2", "h3", "h4", "h5", "h6", "li", "ul", "ol", "tr", "table", "blockquote", "pre", "section", "article",
        "header", "footer", "nav", "aside", "main", "figure", "figcaption", "dl", "dt", "dd", "address", "form", "fieldset", "details", "summary",
    ];
    const SKIP: &[&str] = &["script", "style", "head", "noscript", "template", "svg", "title"];
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    let mut pre = 0usize;
    // where the table cell the reader is in began
    let mut cell: Option<usize> = None;
    let mut skip: Option<String> = None;
    // the lists the reader is in, a numbered one with its next number and whether it counts down, and where the last item's mark ended
    let mut lists: Vec<Option<(u32, bool)>> = Vec::new();
    let mut mark_end = 0usize;
    let mut level = None;
    // where the open reading above a word (`<rt>`) began, and whether the page brings its brackets itself, in `<rp>`
    let mut reading: Option<usize> = None;
    let mut own_brackets = false;
    // (`depth` is the number of lists around the text: a line it begins stands under the words of its item, not under the dash)
    let push_text = |out: &mut String, text: &str, pre: bool, depth: usize| {
        let text = decode_entities(text);
        let indent = "  ".repeat(depth.min(MAX_INDENT));
        if pre {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                if !line.is_empty() && out.ends_with('\n') {
                    out.push_str(&indent);
                }
                out.push_str(line);
            }
            return;
        }
        for (i, word) in text.split_whitespace().enumerate() {
            let starts_space = i > 0 || text.starts_with(char::is_whitespace);
            if starts_space && !out.is_empty() && !out.ends_with([' ', '\n', '\t']) {
                out.push(' ');
            }
            if out.ends_with('\n') {
                out.push_str(&indent);
            }
            out.push_str(word);
        }
        // (a space alone between two tags parts their words as well: `<b>one</b> <i>two</i>`)
        if text.ends_with(char::is_whitespace) && !out.is_empty() && !out.ends_with([' ', '\n', '\t']) {
            out.push(' ');
        }
    };
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if skip.is_none() {
                push_text(&mut out, rest, pre > 0, lists.len());
            }
            break;
        };
        if skip.is_none() {
            push_text(&mut out, &rest[..lt], pre > 0, lists.len());
        }
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        // (a "<" that no name follows is a sign of the text: "1 < 2")
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?')) {
            if skip.is_none() {
                push_text(&mut out, "<", pre > 0, lists.len());
            }
            rest = &rest[1..];
            continue;
        }
        let Some(gt) = tag_end(rest) else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        // (what a script or a style holds is no HTML: the "<" of "i<n" is no tag, and only its own end tag ends it)
        if !closing && !tag.ends_with('/') && matches!(name.as_str(), "script" | "style") {
            let end = format!("</{name}");
            rest = rest.as_bytes().windows(end.len()).position(|w| w.eq_ignore_ascii_case(end.as_bytes())).map_or("", |at| &rest[at..]);
            continue;
        }
        if let Some(s) = &skip {
            // (a page may leave "</head>" out: the first tag that has no place in a head ends it)
            let past_head = s == "head" && !closing && !name.is_empty() && !HEAD.contains(&name.as_str());
            if past_head || (closing && name == *s) {
                skip = None;
            }
            if !past_head {
                continue;
            }
        }
        if !closing && SKIP.contains(&name.as_str()) && !tag.ends_with('/') {
            skip = Some(name);
            continue;
        }
        // (a browser puts the marks around a short quote: they are not in the page's text)
        if name == "q" {
            push_text(&mut out, if closing { "\u{201d}" } else { "\u{201c}" }, pre > 0, lists.len());
            continue;
        }
        // (the reading above a Japanese or Chinese word stands in brackets after it: issue #8634)
        if matches!(name.as_str(), "ruby" | "rt" | "rp") {
            // (its end tag may be left out: whatever comes next in the word ends it)
            if let Some((start, words)) = reading.take().and_then(|start| Some((start, crate::doc_read::reading(out.get(start..)?)))) {
                out.truncate(start);
                out.push_str(&words);
            }
            if closing {
                continue;
            }
            if name == "rt" && !own_brackets {
                reading = Some(out.len());
            }
            own_brackets = name == "rp" || (name == "rt" && own_brackets);
            continue;
        }
        // (a picture is its description, as in the text of a Markdown file)
        if name == "img" {
            if let Some((_, alt)) = crate::doc_read::parse_attrs(&tag[name.len()..]).into_iter().find(|(key, _)| key == "alt") {
                // (its references are read already: the next reading gives the same text back)
                push_text(&mut out, &alt.replace('&', "&amp;"), pre > 0, lists.len());
            }
            continue;
        }
        // (the to-do list of a page, written as in the text of a Markdown file; what follows a box still stands beside the dash)
        if name == "input" {
            if let Some(mark) = crate::doc_read::tick_box(&crate::doc_read::parse_attrs(&tag[name.len()..])) {
                let at_start = mark_end > 0 && out.len() == mark_end;
                push_text(&mut out, mark, pre > 0, lists.len());
                if at_start {
                    mark_end = out.len();
                }
            }
            continue;
        }
        level_tag(&name, closing, &mut out, &mut level);
        if name == "pre" {
            pre = if closing { pre.saturating_sub(1) } else { pre + 1 };
        }
        if name == "td" || name == "th" {
            // (a page may leave "</td>" out: the next cell ends the one before it, issue #8640)
            let ended = cell.take();
            // (a cell of one paragraph is a cell of its row, as one of bare words; one of more lines keeps them)
            if let Some(words) = ended.and_then(|start| out.get(start..)) {
                let line = if closing { words.trim_end_matches('\n') } else { words.trim_end() };
                if !line.contains('\n') {
                    out.truncate(out.len() - (words.len() - line.len()));
                }
            }
            if (closing || ended.is_some()) && !out.ends_with("\n\n") {
                out.push('\t');
            }
            if !closing {
                cell = Some(out.len());
            }
            continue;
        }
        if name == "tr" || name == "table" {
            cell = None;
        } else if cell == Some(out.len()) && BLOCKS.contains(&name.as_str()) && !matches!(name.as_str(), "ul" | "ol" | "li") {
            continue;
        }
        if name == "li" && !closing {
            if !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            // (a list inside an item is indented, as in the text of a Markdown file)
            out.push_str(&"  ".repeat(lists.len().saturating_sub(1).min(MAX_INDENT)));
            match lists.last_mut() {
                Some(Some((n, back))) => {
                    // (an item can have a number of its own: issue #8665)
                    let own = crate::doc_read::parse_attrs(&tag[name.len()..]).into_iter().find(|(key, _)| key == "value");
                    *n = own.and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(*n);
                    out.push_str(&format!("{n}. "));
                    *n = if *back { n.saturating_sub(1) } else { n.saturating_add(1) };
                }
                _ => out.push_str("- "),
            }
            mark_end = out.len();
            continue;
        }
        if name == "ul" || name == "ol" {
            if closing {
                lists.pop();
            } else {
                let start = tag.split_once("start").and_then(|(_, v)| v.trim_start().strip_prefix('=')).map(|v| v.trim_start().trim_start_matches(['"', '\'']));
                let start = start.and_then(|v| v.split(|c: char| !c.is_ascii_digit()).next()).and_then(|v| v.parse().ok());
                let back = name == "ol" && crate::doc_read::parse_attrs(&tag[name.len()..]).iter().any(|(key, _)| key == "reversed");
                // (lists inside lists are counted once a level: only so deep)
                let first = if back && start.is_none() && lists.len() < MAX_INDENT { count_items(rest) } else { 1 };
                lists.push((name == "ol").then_some((start.unwrap_or(first), back)));
            }
        }
        // (a list item's first paragraph stands beside its dash, not under it)
        if !closing && mark_end > 0 && out.len() == mark_end {
            continue;
        }
        if BLOCKS.contains(&name.as_str()) {
            while out.ends_with([' ', '\t']) {
                out.pop();
            }
            // (a second <br> in a row is the empty line it shows)
            if !out.is_empty() && (name == "br" || !out.ends_with('\n')) {
                out.push('\n');
            }
            // (a paragraph, heading or table ends with an empty line after it; a list inside another one does not)
            let inner_list = matches!(name.as_str(), "ul" | "ol") && !lists.is_empty();
            if closing && !inner_list && matches!(name.as_str(), "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "blockquote" | "pre" | "ul" | "ol") {
                out.push('\n');
            }
        }
    }
    tidy_lines(&out)
}

/// The names HTML gives the characters U+00A0 to U+00FF, in their order (`&uuml;`, `&ccedil;`, `&eacute;`, `&deg;`).
const LATIN1_NAMES: [&str; 96] = [
    "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf", "laquo", "not", "shy", "reg",
    "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro", "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14",
    "frac12", "frac34", "iquest", "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave", "Eacute",
    "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve", "Oacute", "Ocirc", "Otilde", "Ouml", "times",
    "Oslash", "Ugrave", "Uacute", "Ucirc", "Uuml", "Yacute", "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml",
    "aring", "aelig", "ccedil", "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc", "iuml", "eth", "ntilde",
    "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash", "ugrave", "uacute", "ucirc", "uuml", "yacute", "thorn",
    "yuml",
];

/// The other names HTML 4 gives characters: the letters Latin-1 lacks, Greek, arrows, mathematics and the marks of typography (issue #8554).
const SIGN_NAMES: [(&str, char); 138] = [
    ("OElig", 'Œ'), ("oelig", 'œ'), ("Scaron", 'Š'), ("scaron", 'š'), ("Yuml", 'Ÿ'), ("fnof", 'ƒ'), ("circ", 'ˆ'), ("tilde", '˜'),
    ("Alpha", 'Α'), ("Beta", 'Β'), ("Gamma", 'Γ'), ("Delta", 'Δ'), ("Epsilon", 'Ε'), ("Zeta", 'Ζ'), ("Eta", 'Η'), ("Theta", 'Θ'),
    ("Iota", 'Ι'), ("Kappa", 'Κ'), ("Lambda", 'Λ'), ("Mu", 'Μ'), ("Nu", 'Ν'), ("Xi", 'Ξ'), ("Omicron", 'Ο'), ("Pi", 'Π'),
    ("Rho", 'Ρ'), ("Sigma", 'Σ'), ("Tau", 'Τ'), ("Upsilon", 'Υ'), ("Phi", 'Φ'), ("Chi", 'Χ'), ("Psi", 'Ψ'), ("Omega", 'Ω'),
    ("alpha", 'α'), ("beta", 'β'), ("gamma", 'γ'), ("delta", 'δ'), ("epsilon", 'ε'), ("zeta", 'ζ'), ("eta", 'η'), ("theta", 'θ'),
    ("iota", 'ι'), ("kappa", 'κ'), ("lambda", 'λ'), ("mu", 'μ'), ("nu", 'ν'), ("xi", 'ξ'), ("omicron", 'ο'), ("pi", 'π'),
    ("rho", 'ρ'), ("sigmaf", 'ς'), ("sigma", 'σ'), ("tau", 'τ'), ("upsilon", 'υ'), ("phi", 'φ'), ("chi", 'χ'), ("psi", 'ψ'),
    ("omega", 'ω'), ("thetasym", 'ϑ'), ("upsih", 'ϒ'), ("piv", 'ϖ'), ("ensp", '\u{2002}'), ("emsp", '\u{2003}'),
    ("thinsp", '\u{2009}'), ("zwnj", '\u{200c}'), ("zwj", '\u{200d}'), ("lrm", '\u{200e}'), ("rlm", '\u{200f}'), ("dagger", '†'),
    ("Dagger", '‡'), ("permil", '‰'), ("prime", '′'), ("Prime", '″'), ("oline", '‾'), ("frasl", '⁄'), ("image", 'ℑ'),
    ("weierp", '℘'), ("real", 'ℜ'), ("alefsym", 'ℵ'), ("larr", '←'), ("uarr", '↑'), ("rarr", '→'), ("darr", '↓'), ("harr", '↔'),
    ("crarr", '↵'), ("lArr", '⇐'), ("uArr", '⇑'), ("rArr", '⇒'), ("dArr", '⇓'), ("hArr", '⇔'), ("forall", '∀'), ("part", '∂'),
    ("exist", '∃'), ("empty", '∅'), ("nabla", '∇'), ("isin", '∈'), ("notin", '∉'), ("ni", '∋'), ("prod", '∏'), ("sum", '∑'),
    ("minus", '−'), ("lowast", '∗'), ("radic", '√'), ("prop", '∝'), ("infin", '∞'), ("ang", '∠'), ("and", '∧'), ("or", '∨'),
    ("cap", '∩'), ("cup", '∪'), ("int", '∫'), ("there4", '∴'), ("sim", '∼'), ("cong", '≅'), ("asymp", '≈'), ("ne", '≠'),
    ("equiv", '≡'), ("le", '≤'), ("ge", '≥'), ("sub", '⊂'), ("sup", '⊃'), ("nsub", '⊄'), ("sube", '⊆'), ("supe", '⊇'),
    ("oplus", '⊕'), ("otimes", '⊗'), ("perp", '⊥'), ("sdot", '⋅'), ("lceil", '⌈'), ("rceil", '⌉'), ("lfloor", '⌊'), ("rfloor", '⌋'),
    ("lang", '\u{27e8}'), ("rang", '\u{27e9}'), ("loz", '◊'), ("spades", '♠'), ("clubs", '♣'), ("hearts", '♥'), ("diams", '♦'),
];

/// The character of a reference by number. 128 to 159 are the signs of Windows-1252, as HTML says and browsers show them: old pages
/// write `&#146;` for an apostrophe and `&#150;` for a dash.
fn numbered(code: u32) -> Option<char> {
    match code {
        0x8E => Some('Ž'),
        0x9E => Some('ž'),
        0x80..=0x9F => Some(HIGH[code as usize - 0x80]),
        _ => char::from_u32(code),
    }
}

/// The character references of HTML that pages use: the five of XML, the ones HTML 4 has a name for, the other Turkish letters, and
/// every one by number. An unknown one stays as written.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // (only as far as a name can go: a long file can have many a & and no ;)
        let end = rest.bytes().take(13).position(|b| b == b';');
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "sbquo" => Some('‚'),
            "bdquo" => Some('„'),
            "lsaquo" => Some('‹'),
            "rsaquo" => Some('›'),
            "bull" => Some('•'),
            "trade" => Some('™'),
            "euro" => Some('€'),
            "Gbreve" => Some('Ğ'),
            "gbreve" => Some('ğ'),
            "Idot" => Some('İ'),
            "imath" | "inodot" => Some('ı'),
            "Scedil" => Some('Ş'),
            "scedil" => Some('ş'),
            n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16).ok().and_then(numbered),
            n if n.starts_with('#') => n[1..].parse::<u32>().ok().and_then(numbered),
            n => LATIN1_NAMES.iter().copied().zip('\u{a0}'..).chain(SIGN_NAMES).find(|(known, _)| *known == n).map(|(_, c)| c),
        };
        if name == "shy" {
            // (a soft hyphen: only a place where a word may break)
            rest = &rest[end + 1..];
            continue;
        }
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Markdown makes a link of an address by itself, and a backslash before a sign in it, or right after it, was a part of that link.
    #[test]
    fn web_addresses_in_a_text_still_lead_where_they_did_as_markdown() {
        let text = "See https://example.com/my_file?a=1&b=2, please\nwww.example.com/a_b\n(https://example.com/~me/x_y)\n<https://example.com/c_d>\nmy_file *here*\nlast &copy; line";
        let html = |md: &str| convert_text(md, TextFormat::Md, TextFormat::Html, "").unwrap();
        let links = |html: &str| html.split("href=\"").skip(1).map(|h| h.split('"').next().unwrap().replace("&amp;", "&")).collect::<Vec<_>>();
        let want = ["https://example.com/my_file?a=1&b=2", "http://www.example.com/a_b", "https://example.com/~me/x_y", "https://example.com/c_d"];
        let page = html(&convert_text(text, TextFormat::Txt, TextFormat::Md, "").unwrap());
        assert_eq!(links(&page), want);
        assert_eq!(page.matches("<br />").count(), 5, "every line stays a line: {page}");
        assert!(page.contains("my_file *here*") && page.contains("last &amp;copy; line"), "{page}");
        // a table and a document go the same way
        let sheet = crate::table::Sheet { name: String::new(), rows: vec![vec![crate::table::Cell::Text("site".into())], vec![crate::table::Cell::Text(want[0].into())]] };
        assert_eq!(links(&html(&String::from_utf8(crate::table_out::markdown(&sheet)).unwrap())), want[..1]);
        assert_eq!(links(&html(&crate::doc_write::markdown(&crate::doc_read::plain(text), &mut Vec::new()))), want);
    }

    /// `[https://example.com/docs]` led to `https://example.com/docs\`, and the backslash was in the text too.
    #[test]
    fn a_web_address_in_brackets_works_when_a_text_becomes_markdown() {
        for (text, want) in [
            ("[https://example.com/docs]", &["https://example.com/docs"] as &[_]),
            ("Run `https://example.com/install.sh`, then", &["https://example.com/install.sh"]),
            ("https://example.com/a_b|www.example.com|ok", &["https://example.com/a_b"]),
            ("*https://example.com* (https://example.com/a_(b)) https://example.com/?a=1&copy;", &["https://example.com", "https://example.com/a_(b)", "https://example.com/?a=1"]),
            ("{\"https://example.com/a_b\":[\"https://example.com/c*d*e\"]}", &["https://example.com/a_b", "https://example.com/c*d*e"]),
            ("https://example.com/?id[]=1&id[]=2 and", &["https://example.com/?id[]=1&id[]=2"]),
            ("<a href=\"https://example.com/?a=1&amp;b=2\">", &[]),
            ("https://*.example.com/* and [www.example.com/*a*]", &[]),
            // (Chinese has no spaces beside an address)
            ("访问https://example.com/a_b_c 或<https://example.com/docs>查看", &["https://example.com/a_b_c", "https://example.com/docs"]),
        ] {
            let md = convert_text(text, TextFormat::Txt, TextFormat::Md, "").unwrap();
            let page = convert_text(&md, TextFormat::Md, TextFormat::Html, "").unwrap();
            let links: Vec<String> = page.split("href=\"").skip(1).map(|h| decode_entities(h.split('"').next().unwrap()).replace("%5B", "[").replace("%5D", "]")).collect();
            assert_eq!(links, want, "{md}");
            assert_eq!(convert_text(&md, TextFormat::Md, TextFormat::Txt, "").unwrap(), format!("{text}\n"), "the text stays as it was: {md}");
        }
    }

    #[test]
    fn the_old_windows_numbers_of_a_page_are_its_quotes_and_dashes() {
        assert_eq!(decode_entities("it&#146;s &#147;so&#148; &#150; 5 &#128; &#x99; &#142;&#158;"), "it’s “so” – 5 € ™ Žž");
        assert_eq!(decode_entities("&#127;&#129;&#160;&#8217;"), "\u{7f}\u{81}\u{a0}’", "the others stay what they are");
        assert_eq!(convert_text("<p>1999&#150;2004, it&#146;s old</p>", TextFormat::Html, TextFormat::Txt, "").unwrap(), "1999–2004, it’s old\n");
    }

    #[test]
    fn letters_written_by_name_are_read() {
        assert_eq!(decode_entities("f&uuml;r &Ccedil;ay &eacute;t&eacute; stra&szlig;e &yuml;"), "für Çay été straße ÿ");
        assert_eq!(decode_entities("&Idot;&scedil;&inodot;&gbreve; 5&deg; 2&times;3 &frac12; &sect;"), "İşığ 5° 2×3 ½ §");
        assert_eq!(decode_entities("&copy;&nbsp;&laquo;a&raquo; &uuml &nothing; &Uuml;"), "©\u{a0}«a» &uuml &nothing; Ü");
    }

    #[test]
    fn raised_and_lowered_text_has_its_signs_in_text() {
        let page = "<p>10 m<sup>2</sup>, 10<SUP class=\"e\">-3</SUP>, H<sub>2</sub>O, the 1<sup>st</sup>, <b>x</b><sup><b>2</b></sup>, a note<sup>[1]</sup></p>";
        let text = "10 m², 10⁻³, H₂O, the 1st, x², a note[1]\n";
        assert_eq!(html_to_plain(page), text);
        assert_eq!(html_to_plain("<ul><li><sup>2</sup>H</li></ul><table><tr><td>m<sup>2</sup></td><td>4</td></tr></table>"), "- ²H\n\nm²\t4\n");
        // (one that is never ended, and an end without a start)
        assert_eq!(html_to_plain("<p>10<sup>2</p><p>next</sup> 3</sub></p>"), "102\n\nnext 3\n");
        let md = "10 m<sup>2</sup>, 10<SUP>-3</SUP>, H<sub>2</sub>O, the 1<sup>st</sup>, **x**<sup>**2**</sup>, a note<sup>\\[1\\]</sup>\n\n# 5<sup>2</sup>\n\n| m<sup>2</sup> |\n|---|\n| 4 |\n";
        assert_eq!(convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap(), format!("{text}\n5²\n\nm²\n4\n"));
    }

    /// Issue #8554: "next &rarr; page" was left as it is written in the page's source.
    #[test]
    fn arrows_greek_letters_and_signs_written_by_name_are_read() {
        assert_eq!(decode_entities("a &rarr; b, 5 &le; x &ne; 7, &alpha; + &Omega;, &scaron;kola, 1&thinsp;000, &dagger; &hearts;"), "a → b, 5 ≤ x ≠ 7, α + Ω, škola, 1\u{2009}000, † ♥");
        assert_eq!(decode_entities("&langle &Rarr; &rarr &sigma;&sigmaf;"), "&langle &Rarr; &rarr σς", "an unknown name stays as written");
        assert_eq!(html_to_plain("<p>next &rarr; page</p>"), "next → page\n");
    }

    #[test]
    fn the_reading_above_a_word_of_a_page_is_in_brackets_in_text() {
        for ruby in ["漢字<rt>かんじ</rt>", "漢字<rt> かんじ", "漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp>", "漢字<rp>(<rt>かんじ<rp>)"] {
            assert_eq!(html_to_plain(&format!("<p>これは<ruby>{ruby}</ruby>です。</p>")), "これは漢字(かんじ)です。\n");
        }
        assert_eq!(html_to_plain("<ruby>東<rt>とう</rt>京<rt>きょう</rt></ruby>の<ruby>人<rt></rt></ruby>"), "東(とう)京(きょう)の人\n");
    }

    #[test]
    fn a_short_quote_has_its_marks_in_text() {
        assert_eq!(html_to_plain("<p>He said <q>come <b>in</b></q>.</p>"), "He said \u{201c}come in\u{201d}.\n");
    }

    #[test]
    fn a_selection_gets_the_targets_every_file_has() {
        assert_eq!(text_targets(["txt"]), [TextFormat::Md, TextFormat::Html]);
        assert_eq!(text_targets(["md", "markdown"]), [TextFormat::Html, TextFormat::Txt]);
        assert_eq!(text_targets(["txt", "md"]), [TextFormat::Html], "the one both have");
        assert_eq!(text_targets(["htm"]), [TextFormat::Txt]);
        assert!(text_targets(["txt", "png"]).is_empty());
        assert!(text_targets([]).is_empty());
    }

    #[test]
    fn a_footnote_keeps_its_number_in_text() {
        let text = |md: &str| convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert_eq!(text("Tea[^1] and buns[^Bun].\n\n[^1]: Black.\n[^Bun]: With *raisins*.\n\n    And more.\n"), "Tea[1] and buns[Bun].\n\n[1] Black.\n\n[Bun] With raisins.\n\nAnd more.\n");
        assert_eq!(text("a[^none] b\n"), "a[^none] b\n", "no such note: the text as it is");
    }

    #[test]
    fn a_link_by_label_keeps_its_address() {
        let md = "See [the *docs*][1], [Home] and [none].\n\n> [quoted][1]\n\n[1]: https://a.com\n[home]: https://b.com \"title\"\n[1]: https://second.com\n";
        let txt = convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert_eq!(txt, "See the docs (https://a.com), Home (https://b.com) and [none].\n\nquoted (https://a.com)\n");
    }

    #[test]
    fn a_pages_to_do_list_keeps_its_ticks_in_text() {
        let md = "- [ ] milk\n- [x] bread\n  - [x] white\n";
        let page = convert_text(md, TextFormat::Md, TextFormat::Html, "list").unwrap();
        assert_eq!(html_to_plain(&page), md);
        let boxes = "<ul><li><input type='checkbox' checked><p>One</p><li><p><input type=checkbox>two</p></ul><input type=text value=x>";
        assert_eq!(html_to_plain(boxes), "- [x] One\n\n- [ ] two\n");
    }

    #[test]
    fn a_numbered_list_of_a_page_has_its_numbers_in_text() {
        assert_eq!(html_to_plain("<ol><li>a</li><li><p>b</p></li></ol>"), "1. a\n2. b\n");
        assert_eq!(html_to_plain("<ol class=x start=\"4\"><li>a<ul><li>dot</ul><li>b</ol><ul><li>c</ul>"), "4. a\n  - dot\n5. b\n\n- c\n");
    }

    #[test]
    fn what_belongs_to_a_list_item_is_indented_under_it() {
        assert_eq!(html_to_plain("<ul><li>a<ul><li>b<ol><li>c</ol></ul></ul><p>d</p>"), "- a\n  - b\n    1. c\n\nd\n");
        let text = |md: &str| convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert_eq!(text("1. a\n   - b\n     more\n2. c\n\n   para\n\nend\n"), "1. a\n  - b\n    more\n2. c\n  para\n\nend\n");
        assert_eq!(text("- x\n\n  ```\n  if y:\n      z\n  ```\n- w\n"), "- x\n  if y:\n      z\n- w\n");
    }

    #[test]
    fn every_line_of_a_pages_list_item_is_indented_under_it() {
        assert_eq!(html_to_plain("<ul><li>a<br>b<ul><li>c<p>d</p></li></ul>e</li><li>f</li></ul>g"), "- a\n  b\n  - c\n    d\n\n  e\n- f\n\ng\n");
        assert_eq!(html_to_plain("<ol><li>run<pre>if x:\n    <b>y</b>\nz</pre></li></ol>"), "1. run\n  if x:\n      y\n  z\n");
        assert_eq!(html_to_plain("<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>"), "- a\n  - b\n- c\n");
        assert_eq!(html_to_plain("<ul>\n <li>a</li>\n <li>b <i>c</i> d</li>\n</ul>\n<p>e</p>"), "- a\n- b c d\n\ne\n");
    }

    #[test]
    fn a_page_that_numbers_its_list_items_itself_keeps_the_numbers_in_text() {
        assert_eq!(html_to_plain("<ol><li>a<li value=\"5\">b<li>c</ol>"), "1. a\n5. b\n6. c\n");
        assert_eq!(html_to_plain("<OL Reversed>\n<li>a<ol><li>x<li>y</ol><li>b</OL><ol><li>c</ol>"), "2. a\n  1. x\n  2. y\n1. b\n\n1. c\n");
        assert_eq!(html_to_plain("<ol reversed start=10><li>a<li>b<li value=3>c<li>d</ol>"), "10. a\n9. b\n3. c\n2. d\n");
        assert_eq!(html_to_plain("<ul reversed><li value=4>a</ul><ol><li value=x>b</ol>"), "- a\n\n1. b\n");
    }

    #[test]
    fn a_page_of_endless_lists_does_not_grow_without_end() {
        let text = html_to_plain(&"<ul><li>a".repeat(20_000));
        assert!(text.len() < 20_000 * 70, "{}", text.len());
        assert!(text.ends_with(&format!("\n{}- a\n", "  ".repeat(MAX_INDENT))));
        let text = convert_text(&format!("{}a", "- ".repeat(60)), TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert!(text.lines().all(|l| l.len() <= 2 * MAX_INDENT + 130), "{text}");
    }

    #[test]
    fn text_bytes_are_read_with_or_without_a_mark() {
        assert_eq!(decode_text(b"\xEF\xBB\xBF\xC3\xA7ay"), "çay");
        assert_eq!(decode_text("çay".as_bytes()), "çay");
        assert_eq!(decode_text(&[0xFF, 0xFE, b'a', 0, 0xE7, 0]), "aç");
        assert_eq!(decode_text(&[0xFE, 0xFF, 0, b'a']), "a");
    }

    #[test]
    fn two_line_breaks_in_a_page_leave_an_empty_line() {
        assert_eq!(html_to_plain("a<br>b<br><br>c<br>\n<br/>d<br></p>e"), "a\nb\n\nc\n\nd\n\ne\n");
        assert_eq!(html_to_plain("<br><br>a<br><br><br>b"), "a\n\nb\n");
    }

    #[test]
    fn a_turkish_ansi_text_file_keeps_its_letters() {
        // "Şirket ığüşöç €5" as Notepad saved it before UTF-8 became its default
        let ansi = [0xDE, b'i', b'r', b'k', b'e', b't', b' ', 0xFD, 0xF0, 0xFC, 0xFE, 0xF6, 0xE7, b' ', 0x80, b'5'];
        assert_eq!(decode_text(&ansi), "Şirket ığüşöç €5");
    }

    #[test]
    fn tabs_and_lines_of_spaces_keep_their_meaning_in_markdown() {
        let text = "a\n\tb\n\n\tnot code\n  \tnor this\n      \nlast\n";
        let md = convert_text(text, TextFormat::Txt, TextFormat::Md, "t").unwrap();
        assert_eq!(convert_text(&md, TextFormat::Md, TextFormat::Txt, "t").unwrap(), "a\n\tb\n\n\tnot code\n  \tnor this\n\nlast\n", "{md}");
        let html = convert_text(&md, TextFormat::Md, TextFormat::Html, "t").unwrap();
        assert!(!html.contains("<pre>") && html.matches("<p>").count() == 3, "{html}");
    }

    #[test]
    fn a_utf8_text_file_with_a_bad_byte_stays_utf8() {
        // cut off in the middle of its last "ş"
        let mut cut = "kardeş ve ş".as_bytes().to_vec();
        cut.pop();
        assert_eq!(decode_text(&cut), "kardeş ve \u{FFFD}");
        // one stray byte after UTF-8 letters
        assert_eq!(decode_text(b"\xC5\x9Fey \xFE"), "şey \u{FFFD}");
    }

    #[test]
    fn a_character_reference_in_plain_text_stays_as_written() {
        let text = "AT&amp;T, &copy; and a & b\n";
        let md = convert_text(text, TextFormat::Txt, TextFormat::Md, "t").unwrap();
        assert_eq!(convert_text(&md, TextFormat::Md, TextFormat::Txt, "t").unwrap(), text, "{md}");
    }

    #[test]
    fn plain_text_as_markdown_reads_back_the_same() {
        let text = "# not a heading\n- not a list\n1. not numbered\nsome *stars* and _under_ [box] <tag>\nnext line\n\nnew paragraph\n    indented";
        let md = convert_text(text, TextFormat::Txt, TextFormat::Md, "t").unwrap();
        // what Markdown shows is the text again: every line, every sign
        let back = convert_text(&md, TextFormat::Md, TextFormat::Txt, "t").unwrap();
        let want = "# not a heading\n- not a list\n1. not numbered\nsome *stars* and _under_ [box] <tag>\nnext line\n\nnew paragraph\n    indented\n";
        assert_eq!(back, want, "{md}");
    }

    #[test]
    fn a_space_between_two_tags_keeps_their_words_apart() {
        assert_eq!(html_to_plain("<p><b>one</b> <i>two</i>\n<a>three</a><b>four</b></p>\n<p> five</p>"), "one two threefour\n\nfive\n");
        assert_eq!(html_to_plain("<tr> <td><b>1</b> </td> <td>2</td> </tr>\n<tr><td>3</td></tr>"), "1 \t2\n3\n");
    }

    /// Issue #8546: a README's centred name ran into the sentence below it.
    #[test]
    fn a_line_of_html_in_markdown_does_not_run_into_the_next_paragraph() {
        let text = |md: &str| convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert_eq!(text("<h1 align=\"center\">Name</h1>\n\nA tool.\n\n<img src=\"a.png\" alt=\"The window\">\n\n## Use\n"), "Name\n\nA tool.\n\nThe window\n\nUse\n");
        assert_eq!(text("- one\n\n  <p>two</p>\n\n  three\n\n> <p>four</p>\n>\n> five\n"), "- one\n  two\n  three\n\nfour\n\nfive\n");
        // tags inside a line, and a line of tags without words, change nothing
        assert_eq!(text("<div align=\"center\">\n\nPress <kbd>A</kbd> <img alt=\"here\"> now\n\n</div>\n\nend\n"), "Press A here now\n\nend\n");
    }

    #[test]
    fn markdown_becomes_a_page_and_its_words() {
        let md = "# Title\n\nSome **bold** and a [link](https://example.com).\n\n- one\n- [x] two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<script>alert(1)</script>\n";
        let html = convert_text(md, TextFormat::Md, TextFormat::Html, "My <notes>").unwrap();
        assert!(html.starts_with("<!DOCTYPE html>") && html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<title>My &lt;notes&gt;</title>"));
        assert!(html.contains("<h1>Title</h1>") && html.contains("<strong>bold</strong>") && html.contains("<table>"));
        assert!(html.contains("<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none';"), "no script of the Markdown runs");
        let txt = convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap();
        assert_eq!(txt, "Title\n\nSome bold and a link (https://example.com).\n\n- one\n- [x] two\n\na\tb\n1\t2\n");
        // a README's HTML heading gives its words
        let readme = "<p align=\"center\">\n  <b>A file manager.</b><br>\n  Written in Rust.\n</p>\n\nText.\n";
        assert_eq!(convert_text(readme, TextFormat::Md, TextFormat::Txt, "").unwrap(), "A file manager.\nWritten in Rust.\n\nText.\n");
    }

    #[test]
    fn the_properties_above_a_note_are_not_its_words() {
        for md in ["---\ntitle: Notes\ntags: [a, b]\n---\n\n# Plan\n\nText.\n", "+++\ntitle = \"Notes\"\n+++\n\n# Plan\n\nText.\n"] {
            assert_eq!(convert_text(md, TextFormat::Md, TextFormat::Txt, "").unwrap(), "Plan\n\nText.\n");
            let html = convert_text(md, TextFormat::Md, TextFormat::Html, "n").unwrap();
            assert!(html.contains("<h1>Plan</h1>") && !html.contains("Notes"), "{html}");
        }
        // a line at the top that nothing closes, and one further down, are lines as before
        assert_eq!(convert_text("---\n\nText.\n", TextFormat::Md, TextFormat::Txt, "").unwrap(), "----------\n\nText.\n");
        assert_eq!(convert_text("A\n\n---\n\nB\n\n---\n", TextFormat::Md, TextFormat::Txt, "").unwrap(), "A\n\n----------\n\nB\n\n----------\n");
    }

    #[test]
    fn a_picture_of_a_page_leaves_its_description_in_text() {
        assert_eq!(html_to_plain("<p>See <img src=a.png alt=\"the red &amp; blue > plan\"/> here</p>"), "See the red & blue > plan here\n");
        assert_eq!(html_to_plain("<IMG ALT='&amp;lt;'><img src=dot.gif alt=\"\"><img src=b.png>"), "&lt;\n");
        assert_eq!(html_to_plain("<ul><li><img alt=one><li><p><img alt=two></p></ul>"), "- one\n- two\n");
        assert_eq!(html_to_plain("<noscript><img alt=hidden></noscript>x"), "x\n");
    }

    #[test]
    fn a_list_items_paragraph_stays_beside_its_dash() {
        assert_eq!(html_to_plain("<ul>\n<li>\n<p>one</p>\n<p>more</p></li><li><div><b>two</b></div></li></ul>"), "- one\n\n  more\n\n- two\n");
        assert_eq!(html_to_plain("<p>a - <div>b</div>"), "a -\nb\n");
    }

    #[test]
    fn plain_text_as_a_page_keeps_its_paragraphs_and_lines() {
        let html = convert_text("a < b\nnext\r\n\r\nsecond", TextFormat::Txt, TextFormat::Html, "x").unwrap();
        assert!(html.contains("<p>a &lt; b<br>\nnext</p>\n<p>second</p>"), "{html}");
    }

    #[test]
    fn angle_brackets_that_are_no_tag_stay_in_the_text() {
        assert_eq!(html_to_plain("<p>if a < b then c > d</p>"), "if a < b then c > d\n");
        assert_eq!(html_to_plain("<p>I <3 it, 1<2</p>end"), "I <3 it, 1<2\n\nend\n");
        assert_eq!(html_to_plain("<a title=\"a > b\" href = 'x>y'>link</a>"), "link\n");
        assert_eq!(html_to_plain("<a href=it's>link</a>, <b title=\"open>bold</b>"), "link, bold\n");
    }

    #[test]
    fn a_table_without_the_ends_of_its_cells_keeps_them_apart() {
        let table = "<table>\n<tr><th>Name\n<th>Price\n<tr><td>Tea\n<td><p>3.50\n<td>\n<td>x\n</table>";
        assert_eq!(html_to_plain(table), "Name\tPrice\nTea\t3.50\t\tx\n");
        let closed = "<table><tr><th>Name</th><th>Price</th></tr><tr><td>Tea</td><td><p>3.50</p></td><td></td><td>x</td></tr></table>";
        assert_eq!(html_to_plain(closed), html_to_plain(table));
    }

    #[test]
    fn a_table_with_paragraphs_in_its_cells_keeps_its_rows() {
        let page = "<table>\n<tr>\n<td>\n<p>Tea</p>\n</td>\n<td><p>3</p></td></tr><tr><td><div>Bun</div></td><td><p>&nbsp;</p></td><td>4<br></td></tr></table>end";
        assert_eq!(html_to_plain(page), "Tea\t3\nBun\t\t4\n\nend\n");
        assert_eq!(html_to_plain("<table><tr><td>a<td><tr><td>b</table>d"), "a\nb\n\nd\n", "end tags left out");
        assert_eq!(html_to_plain("<table><tr><td>a</td><td><ul><li>€</li></ul></td><td>b</td></tr></table>"), "a\n- €\tb\n");
        // (the empty cells' tabs go before the list: where its cell began is inside the sign by then)
        assert!(html_to_plain("<table><tr><td>a</td><td></td><td></td><td></td><td><ul><li>€</li></ul></td></tr></table>").starts_with("a\n- €\n"));
        // a table that lays out a page: what has lines of its own keeps them
        let page = "<table><tr><td><p>one</p><p>two</p></td><td><p>three</p></td></tr></table>";
        assert_eq!(html_to_plain(page), "one\n\ntwo\n\nthree\n");
        let page = "<table><tr><td><table><tr><td><p>x</p></td><td>y</td></tr></table></td><td><h1>T</h1><p>z</p></td></tr></table>";
        assert_eq!(html_to_plain(page), "x\ty\n\nT\n\nz\n");
    }

    #[test]
    fn a_page_becomes_its_words() {
        let html = "<html><head><title>T</title><style>p{color:red}</style></head><body>\n<h1>Head&shy;ing</h1><p>One   two\n three &amp; four&nbsp;five &#8364; &#x41;</p>\
            <!-- gone --><script>var x = '<p>';</script><ul><li>a</li><li>b <b>bold</b></li></ul><table><tr><td>1</td><td>2</td></tr></table>\
            <pre>  keep\n    this</pre>after<br>line</body></html>";
        assert_eq!(
            html_to_plain(html),
            // (a non-breaking space is a space in plain text)
            "Heading\n\nOne two three & four five € A\n\n- a\n- b bold\n\n1\t2\n\n  keep\n    this\n\nafter\nline\n"
        );
    }

    #[test]
    fn a_less_than_sign_in_a_script_does_not_swallow_the_page() {
        assert_eq!(html_to_plain("<p>a</p><script>for (i=0;i<n;i++) {}</script><p>b</p>"), "a\n\nb\n");
        assert_eq!(html_to_plain("<p>a</p><SCRIPT>if (x<y) { s = '<!--' }</Script >b"), "a\n\nb\n");
        assert_eq!(html_to_plain("<head><style>p::before{content:'<'}</style></head><body>b</body>"), "b\n");
        assert_eq!(html_to_plain("a<script>never closed <b>"), "a\n");
    }

    #[test]
    fn a_pair_that_is_not_offered_is_an_error() {
        assert!(convert_text("x", TextFormat::Html, TextFormat::Md, "").is_err());
        assert!(convert_text("x", TextFormat::Txt, TextFormat::Txt, "").is_err());
    }

    #[test]
    fn a_page_without_the_end_of_its_head_keeps_its_words() {
        assert_eq!(html_to_plain("<head><meta charset=utf-8><title>T</title><body><p>Hi</p></body>"), "Hi\n");
        assert_eq!(html_to_plain("<html><head>\n<title>T</title>\n<h1>Hi</h1><p>there</p>"), "Hi\n\nthere\n");
        assert_eq!(html_to_plain("<head><title>T</title></head><p>Hi</p>"), "Hi\n");
    }

    #[test]
    fn a_text_file_is_written_beside_itself_and_never_over_another() {
        let dir = std::env::temp_dir().join(format!("rf-text-convert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("notes.md");
        std::fs::write(&src, "# Hi\n").unwrap();
        std::fs::write(dir.join("notes.html"), "taken").unwrap();
        let made = convert_text_file(&src, TextFormat::Html).unwrap();
        assert_eq!(made, dir.join("notes (2).html"));
        assert!(std::fs::read_to_string(&made).unwrap().contains("<h1>Hi</h1>"));
        assert_eq!(std::fs::read_to_string(dir.join("notes.html")).unwrap(), "taken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A heading such as "#1 rule" lost its `#` in every conversion.
    #[test]
    fn a_heading_that_begins_with_a_number_sign_keeps_it() {
        let md = "## #1 rule\n\n> # ##tag **b** #\n\n- #\t# a\n\nText # # b\n\n# #\n\n## a #\n\n```\n# # code\n```\n";
        assert_eq!(heading_signs(md), "## \\#1 rule\n\n> # \\##tag **b** #\n\n- #\t\\# a\n\nText # # b\n\n# #\n\n## a #\n\n```\n# # code\n```\n");
        assert!(matches!(heading_signs("# One\n\n## Two ##\n"), std::borrow::Cow::Borrowed(_)));
        let html = convert_text(md, TextFormat::Md, TextFormat::Html, "t").unwrap();
        for part in ["<h2>#1 rule</h2>", "<h1>##tag <strong>b</strong></h1>", "<h1># a</h1>", "<p>Text # # b</p>", "<h2>a</h2>", "# # code"] {
            assert!(html.contains(part), "{part}: {html}");
        }
        assert!(convert_text(md, TextFormat::Md, TextFormat::Txt, "t").unwrap().starts_with("#1 rule\n"));
        let doc = crate::doc_read::markdown(md, None);
        assert!(matches!(&doc.blocks[0], crate::doc::Block::Heading(2, s) if crate::doc::spans_text(s) == "#1 rule"));
    }
}
