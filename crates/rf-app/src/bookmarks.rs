//! A bookmarks bar as browsers have one, under the address bar (Settings › Appearance › "Bookmarks bar", issue 694). A bookmark is a folder or a file of this PC, a tag, or a web address; bookmarks can be grouped in folders, which open
//! as menus. The bar is kept in `bookmarks.json` beside `settings.toml`, and it is imported from and exported to the Netscape bookmark
//! file that browsers write (Chrome, Edge, Firefox) and that Clover, the tabs-for-Explorer extension, wrote too.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Bookmark {
    /// A folder or a file (a path), a tag ([`tag_id`]), or a web address.
    Link { name: String, target: String },
    /// A group of bookmarks: a menu on the bar.
    Folder { name: String, children: Vec<Bookmark> },
}

impl Bookmark {
    pub fn name(&self) -> &str {
        match self {
            Bookmark::Link { name, .. } | Bookmark::Folder { name, .. } => name,
        }
    }

    /// The bookmark of a folder or file of this PC, under its own name.
    pub fn for_path(path: &Path) -> Self {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned());
        Bookmark::Link { name, target: path.to_string_lossy().into_owned() }
    }

    /// The bookmark of a tag (issue 2549), under the name the tag is kept by (`crate::i18n::td` shows it in the interface's language).
    pub fn for_tag(tag: &rf_core::tags::TagDef) -> Self {
        Bookmark::Link { name: tag.name.clone(), target: format!("tag:{}", tag.id) }
    }
}

/// The tag a link leads to, by its number, which a renamed tag keeps: `tag:3`.
///
/// WHY a link and not a kind of its own: an older version takes a file with a kind it does not know for a damaged one, sets it aside
/// and starts with an empty bar.
pub fn tag_id(target: &str) -> Option<u32> {
    target.trim().strip_prefix("tag:")?.parse().ok()
}

/// Where a link leads: a path of this PC, or (`None`) a tag ([`tag_id`]) or a web address for the browser.
pub fn local_path(target: &str) -> Option<PathBuf> {
    let t = target.trim();
    let b = t.as_bytes();
    let is_path = (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()) || t.starts_with("\\\\")
        // (Linux and macOS: every path from the root)
        || (cfg!(not(windows)) && t.starts_with('/'));
    is_path.then(|| PathBuf::from(t))
}

/// The bar's bookmarks, read from the file once and kept here while the app runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bookmarks {
    pub items: Arc<Vec<Bookmark>>,
    /// Set when `load` could not read an existing file (such as a lock or permission error)
    /// so a later `save` does not overwrite the user's bookmarks with an empty list.
    unreadable: bool,
}

impl Global for Bookmarks {}

type PendingEdit = Box<dyn FnOnce(&mut Vec<Bookmark>)>;

/// Tracks the one-time background read of `bookmarks.json` and edits queued before it finishes.
#[derive(Default)]
struct BookmarkLoad {
    /// True once the initial read has completed (or there is no config folder to read from).
    ready: bool,
    /// Edits submitted via [`update`] while the initial read is still in flight.
    pending: Vec<PendingEdit>,
}

impl Global for BookmarkLoad {}

fn file() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("bookmarks.json"))
}

/// Starts the one-time background read of `bookmarks.json` if it has not been started yet.
fn ensure_loaded(cx: &mut App) {
    if cx.has_global::<BookmarkLoad>() {
        return;
    }
    if !cx.has_global::<Bookmarks>() {
        cx.set_global(Bookmarks::default());
    }
    let Some(path) = file() else {
        cx.set_global(BookmarkLoad { ready: true, pending: Vec::new() });
        return;
    };
    cx.set_global(BookmarkLoad { ready: false, pending: Vec::new() });
    cx.spawn(async move |cx| {
        let loaded = cx.background_executor().spawn(async move { load(&path) }).await;
        cx.update(|cx| finish_load(loaded, cx));
    })
    .detach();
}

/// Applies edits queued before the initial disk read finished and reports whether the result needs saving.
fn apply_loaded(mut loaded: Bookmarks, pending: Vec<PendingEdit>) -> (Bookmarks, bool) {
    let before = Arc::clone(&loaded.items);
    if !pending.is_empty() {
        let items = Arc::make_mut(&mut loaded.items);
        for edit in pending {
            edit(items);
        }
    }
    let changed = loaded.items != before;
    (loaded, changed)
}

/// Installs the bookmarks read off the UI thread, replays any queued edits, and redraws open windows.
fn finish_load(loaded: Bookmarks, cx: &mut App) {
    let pending = {
        let state = cx.global_mut::<BookmarkLoad>();
        state.ready = true;
        std::mem::take(&mut state.pending)
    };
    let (store, should_save) = apply_loaded(loaded, pending);
    cx.set_global(store.clone());
    if should_save {
        spawn_save(store);
    }
    cx.refresh_windows();
}

/// Whether the initial background read of `bookmarks.json` is still in flight.
pub fn is_loading(cx: &App) -> bool {
    cx.try_global::<BookmarkLoad>().is_some_and(|state| !state.ready)
}

/// The bar's bookmarks (starts an asynchronous read from the file the first time).
pub fn items(cx: &mut App) -> Arc<Vec<Bookmark>> {
    ensure_loaded(cx);
    Arc::clone(&cx.global::<Bookmarks>().items)
}

/// Reads the bookmarks file. A damaged file is moved aside, the way the settings file is, so the
/// next save cannot silently overwrite what the user may still repair: the bar starts empty, the
/// old bookmarks stay in the `.bozuk-` copy. An existing file that could not be opened (such as a
/// lock or permission error) stays in place and marks the store unreadable.
fn load(path: &Path) -> Bookmarks {
    let text = match rf_core::read_config(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Bookmarks::default(),
        // Not valid text (a damaged file, not a passing lock): keep it aside like a bad JSON.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            log::warn!("bookmarks: {e}");
            return Bookmarks { unreadable: !rf_core::backup_corrupt(path), ..Bookmarks::default() };
        }
        Err(e) => {
            log::warn!("bookmarks: {e}");
            return Bookmarks {
                items: Arc::new(Vec::new()),
                unreadable: true,
            };
        }
    };
    match serde_json::from_str::<Vec<Bookmark>>(text.trim_start_matches('\u{feff}')) {
        Ok(items) => Bookmarks { items: Arc::new(items), unreadable: false },
        Err(e) => {
            log::warn!("bookmarks: {e}");
            Bookmarks { unreadable: !rf_core::backup_corrupt(path), ..Bookmarks::default() }
        }
    }
}

/// Writes the bookmarks file whole or not at all: write-then-rename, as the settings save
/// does, so a crash never leaves a half-written file for the next start to move aside.
fn save(path: &Path, store: &Bookmarks) -> std::io::Result<()> {
    if store.unreadable {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "bookmarks file could not be read; refusing to overwrite",
        ));
    }
    let text = serde_json::to_string_pretty(&*store.items).map_err(|e| std::io::Error::other(e))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // a name of its own per write, so two processes never share the temporary file
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), n));
    let written = rf_core::write_flushed(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Writes `store` to `bookmarks.json` on a background thread, serializing writes and skipping stale snapshots.
fn spawn_save(store: Bookmarks) {
    let Some(path) = file() else { return };
    // writes take turns, and a write that a newer change has already passed is skipped:
    // two quick changes must not land in the wrong order and bring the older list back
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static LATEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mine = LATEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let _turn = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if mine < LATEST.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Err(e) = save(&path, &store) {
            log::warn!("bookmarks save: {e}");
        }
    });
}

/// Changes the bar's bookmarks, writes them to the file (off this thread) and draws the windows again.
/// Edits made before the initial disk read completes are queued so unread bookmarks are never overwritten.
pub fn update(cx: &mut App, f: impl FnOnce(&mut Vec<Bookmark>) + 'static) {
    ensure_loaded(cx);
    if !cx.global::<BookmarkLoad>().ready {
        cx.global_mut::<BookmarkLoad>().pending.push(Box::new(f));
        return;
    }
    let mut store = cx.global::<Bookmarks>().clone();
    f(Arc::make_mut(&mut store.items));
    cx.set_global(store.clone());
    spawn_save(store);
    cx.refresh_windows();
}

/// The bookmarks of folders and files follow a rename or a move made in rustyfiles, as the pins do (`places::pins_follow`): the
/// (old, new) paths of one batch.
pub fn follow(cx: &mut App, pairs: &[(PathBuf, PathBuf)]) {
    ensure_loaded(cx);
    // A read-only pass first: the tree is cloned only when a bookmark will actually move.
    if is_loading(cx) || followed(&cx.global::<Bookmarks>().items, pairs) {
        let pairs = pairs.to_vec();
        update(cx, move |items| {
            followed_apply(items, &pairs);
        });
    }
}

/// The renamed path a bookmark target goes to, if any: the nearest renamed folder above it (or itself).
fn followed_to(old: &Path, map: &std::collections::HashMap<&Path, &Path>) -> Option<PathBuf> {
    old.ancestors().find_map(|a| {
        map.get(a).map(|to| {
            let rest = old.strip_prefix(a).unwrap_or(Path::new(""));
            if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) }
        })
    })
}

/// The pairs by their old path: the last of a repeated old path wins, as the longest-match scan had it.
fn pair_map(pairs: &[(PathBuf, PathBuf)]) -> std::collections::HashMap<&Path, &Path> {
    pairs.iter().map(|(from, to)| (from.as_path(), to.as_path())).collect()
}

/// Whether any bookmark would follow `pairs`, without touching the list.
fn followed(items: &[Bookmark], pairs: &[(PathBuf, PathBuf)]) -> bool {
    fn walk(items: &[Bookmark], map: &std::collections::HashMap<&Path, &Path>) -> bool {
        items.iter().any(|item| match item {
            Bookmark::Folder { children, .. } => walk(children, map),
            Bookmark::Link { target, .. } => local_path(target).is_some_and(|old| followed_to(&old, map).is_some()),
        })
    }
    walk(items, &pair_map(pairs))
}

/// [`follow`] on the list itself. Every target is looked up once, so two folders may take each other's names. A
/// bookmark that has the name of its folder or file gets the new one; a name of the user's own stays.
fn followed_apply(items: &mut [Bookmark], pairs: &[(PathBuf, PathBuf)]) {
    let map = pair_map(pairs);
    fn walk(items: &mut [Bookmark], map: &std::collections::HashMap<&Path, &Path>) {
        for item in items {
            match item {
                Bookmark::Folder { children, .. } => walk(children, map),
                Bookmark::Link { name, target } => {
                    let Some(old) = local_path(target) else { continue };
                    let Some(new) = followed_to(&old, map) else { continue };
                    if *name == Bookmark::for_path(&old).name() {
                        *name = Bookmark::for_path(&new).name().to_string();
                    }
                    *target = new.to_string_lossy().into_owned();
                }
            }
        }
    }
    walk(items, &map);
}

/// The bookmarks of tag `id` follow it: renamed from `old` to `new`, or deleted (`None`), which takes them off the bar.
pub fn follow_tag(cx: &mut App, id: u32, old: &str, new: Option<&str>) {
    ensure_loaded(cx);
    if is_loading(cx) || tag_followed(&mut cx.global::<Bookmarks>().items.to_vec(), id, old, new) {
        let (old, new) = (old.to_string(), new.map(str::to_string));
        update(cx, move |items| {
            tag_followed(items, id, &old, new.as_deref());
        });
    }
}

/// [`follow_tag`] on the list itself. Whether any did. A name of the user's own stays, as in [`followed`].
fn tag_followed(items: &mut Vec<Bookmark>, id: u32, old: &str, new: Option<&str>) -> bool {
    let of_tag = |target: &str| tag_id(target) == Some(id);
    let before = items.len();
    items.retain(|b| new.is_some() || !matches!(b, Bookmark::Link { target, .. } if of_tag(target)));
    let mut changed = items.len() != before;
    for item in items {
        match (item, new) {
            (Bookmark::Folder { children, .. }, _) => changed |= tag_followed(children, id, old, new),
            (Bookmark::Link { name, target }, Some(new)) if of_tag(target) && *name == old && old != new => {
                *name = new.to_string();
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

// ---- The Netscape bookmark file ("bookmarks.html")

fn unescape(s: &str) -> String {
    // One pass: "&amp;lt;" stays "&lt;", as the chained replaces made it.
    let s = s.trim();
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (rep, len) = if tail.starts_with("&lt;") {
            ("<", 4)
        } else if tail.starts_with("&gt;") {
            (">", 4)
        } else if tail.starts_with("&quot;") {
            ("\"", 6)
        } else if tail.starts_with("&#39;") {
            ("'", 5)
        } else if tail.starts_with("&amp;") {
            ("&", 5)
        } else {
            ("&", 1)
        };
        out.push_str(rep);
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// The value of attribute `name` in the text of a tag (`A HREF="…" ADD_DATE="…"`), whatever its case.
/// The name must start an attribute of its own: a `DATA-HREF` before the real `HREF`, or the words
/// inside another attribute's value, are not it.
fn attr(tag: &str, name: &str) -> Option<String> {
    // Searched in place: a tag can carry a long ICON="data:…" attribute that must not be copied to find HREF.
    let (bytes, pat) = (tag.as_bytes(), format!("{name}=\""));
    let mut in_quotes = false;
    for (i, &b) in bytes.iter().enumerate() {
        if !in_quotes
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes.get(i..i + pat.len()).is_some_and(|w| w.eq_ignore_ascii_case(pat.as_bytes()))
        {
            let value = &tag[i + pat.len()..];
            return Some(value[..value.find('"')?].to_string());
        }
        in_quotes ^= b == b'"';
    }
    None
}

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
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

fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' | '/' | ':' | '(' | ')' | '!' | '$' | '\'' | '*' | ',' | ';' | '=' | '@' | '+' => out.push(c),
            _ => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    out
}

/// A bookmark file's address as a link's target: `file:///E:/Juegos/Mi%20carpeta` is the path `E:\Juegos\Mi carpeta`.
fn target_of(href: &str) -> String {
    let h = href.trim();
    match h.strip_prefix("file:///").or_else(|| h.strip_prefix("FILE:///")) {
        Some(rest) => {
            let path = percent_decode(rest);
            // ("file:///home/me" on Linux has no drive after the third slash)
            if cfg!(not(windows)) && path.as_bytes().get(1) != Some(&b':') { format!("/{path}") } else { path.replace('/', "\\") }
        }
        None => match h.strip_prefix("file://") {
            // a share: file://server/share
            Some(rest) => format!("\\\\{}", percent_decode(rest).replace('/', "\\")),
            None => h.to_string(),
        },
    }
}

fn href_of(target: &str) -> String {
    match local_path(target) {
        Some(p) => {
            let s = p.to_string_lossy();
            if s.starts_with('/') {
                return format!("file://{}", percent_encode_path(&s));
            }
            let s = s.replace('\\', "/");
            match s.strip_prefix("//") {
                Some(share) => format!("file://{}", percent_encode_path(share)),
                None => format!("file:///{}", percent_encode_path(&s)),
            }
        }
        None => target.to_string(),
    }
}

/// The bookmarks of a Netscape bookmark file. The bar is the folder the file marks as the toolbar's
/// (`PERSONAL_TOOLBAR_FOLDER="true"`), as browsers read it; whatever else the file has follows it, its folders as folders.
pub fn parse_html(text: &str) -> Vec<Bookmark> {
    let lower = text.to_ascii_lowercase();
    // open folders: (name, children, is the toolbar's)
    let mut stack: Vec<(String, Vec<Bookmark>, bool)> = vec![(String::new(), Vec::new(), false)];
    let mut header: Option<(String, bool)> = None;
    let mut toolbar: Option<Vec<Bookmark>> = None;
    let mut i = 0;
    while let Some(off) = lower[i..].find('<') {
        let start = i + off;
        let Some(len) = lower[start..].find('>') else { break };
        let end = start + len;
        let tag = &lower[start + 1..end];
        let raw = &text[start + 1..end];
        i = end + 1;
        if tag.starts_with("h3") {
            let close = lower[i..].find("</h3>").map_or(i, |o| i + o);
            header = Some((unescape(&text[i..close]), tag.contains("personal_toolbar_folder=\"true\"")));
            i = close;
        } else if tag == "a" || tag.starts_with("a ") {
            let close = lower[i..].find("</a>").map_or(i, |o| i + o);
            let name = unescape(&text[i..close]);
            if let Some(href) = attr(raw, "href") {
                // (an address in the file is written as HTML: `&amp;` for `&`)
                let target = target_of(&unescape(&href));
                let name = if name.is_empty() { target.clone() } else { name };
                if let Some(top) = stack.last_mut() {
                    top.1.push(Bookmark::Link { name, target });
                }
            }
            i = close;
        } else if tag.starts_with("dl") {
            // a folder's list; the file's own outer list has no header
            let (name, is_toolbar) = header.take().unwrap_or_default();
            stack.push((name, Vec::new(), is_toolbar));
        } else if tag.starts_with("/dl") && stack.len() > 1 {
            let (name, children, is_toolbar) = stack.pop().unwrap_or_default();
            if is_toolbar && toolbar.is_none() {
                toolbar = Some(children);
            } else if name.is_empty() {
                // the outer list: its items are the root's
                if let Some(top) = stack.last_mut() {
                    top.1.extend(children);
                }
            } else if let Some(top) = stack.last_mut() {
                top.1.push(Bookmark::Folder { name, children });
            }
        }
    }
    // (a list left open at the end of the file counts as closed)
    while stack.len() > 1 {
        let (name, children, is_toolbar) = stack.pop().unwrap_or_default();
        if is_toolbar && toolbar.is_none() {
            toolbar = Some(children);
        } else if let Some(top) = stack.last_mut() {
            if name.is_empty() {
                top.1.extend(children);
            } else {
                top.1.push(Bookmark::Folder { name, children });
            }
        }
    }
    let rest = stack.pop().map(|s| s.1).unwrap_or_default();
    let mut out = toolbar.unwrap_or_default();
    out.extend(rest);
    out
}

/// The bar as a Netscape bookmark file, its bookmarks in the toolbar's folder: browsers (and Clover) read it back as their bar.
pub fn to_html(items: &[Bookmark]) -> String {
    fn write(out: &mut String, items: &[Bookmark], depth: usize) {
        let pad = "    ".repeat(depth);
        for b in items {
            match b {
                Bookmark::Link { name, target } => {
                    out.push_str(&format!("{pad}<DT><A HREF=\"{}\">{}</A>\n", escape(&href_of(target)), escape(name)));
                }
                Bookmark::Folder { name, children } => {
                    out.push_str(&format!("{pad}<DT><H3>{}</H3>\n{pad}<DL><p>\n", escape(name)));
                    write(out, children, depth + 1);
                    out.push_str(&format!("{pad}</DL><p>\n"));
                }
            }
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<!-- This is an automatically generated file.\n     It will be read and overwritten.\n     DO NOT EDIT! -->\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    out.push_str(&format!("    <DT><H3 ADD_DATE=\"{now}\" LAST_MODIFIED=\"{now}\" PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks</H3>\n    <DL><p>\n"));
    write(&mut out, items, 2);
    out.push_str("    </DL><p>\n</DL><p>\n");
    out
}

#[cfg(test)]
mod tests {
    // (not `super::*`: GPUI's own `test` attribute would come with it and stand for the standard one)
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::{Bookmark, Bookmarks, PendingEdit, apply_loaded, attr, escape, followed, followed_apply, load, parse_html, save, to_html, unescape};

    #[test]
    fn an_attribute_is_not_read_out_of_another_name_or_value() {
        assert_eq!(attr(r#"A DATA-HREF="https://wrong.example" HREF="https://right.example""#, "href").as_deref(), Some("https://right.example"));
        assert_eq!(attr(r#"A TITLE="href=&quot;https://wrong.example&quot;" HREF="https://right.example""#, "href").as_deref(), Some("https://right.example"));
        assert_eq!(attr(r#"A HREF="https://right.example""#, "href").as_deref(), Some("https://right.example"));
    }

    const SAMPLE: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
    <DT><H3 ADD_DATE="1498714413" LAST_MODIFIED="1552072263" PERSONAL_TOOLBAR_FOLDER="true">Bookmarks</H3>
    <DL><p>
        <DT><A HREF="file:///D:/Projects/My%20Folder" ADD_DATE="1498714479" ICON="data:image/png;base64,AAAA">My Folder</A>
        <DT><H3>More</H3>
        <DL><p>
            <DT><A HREF="https://example.com/a?b=1&amp;c=2">Web &amp; more</A>
        </DL><p>
    </DL><p>
    <DT><A HREF="file:///C:/Tools">Tools</A>
</DL><p>
"#;

    #[test]
    fn reads_the_toolbar_folder_first_then_the_rest() {
        let items = parse_html(SAMPLE);
        assert_eq!(
            items,
            vec![
                Bookmark::Link { name: "My Folder".into(), target: r"D:\Projects\My Folder".into() },
                Bookmark::Folder {
                    name: "More".into(),
                    children: vec![Bookmark::Link { name: "Web & more".into(), target: "https://example.com/a?b=1&c=2".into() }]
                },
                Bookmark::Link { name: "Tools".into(), target: r"C:\Tools".into() },
            ]
        );
    }

    /// A real bookmark file, when `BOOKMARKS_FILE` names one (a browser's export).
    #[test]
    fn reads_a_real_file() {
        let Some(path) = std::env::var_os("BOOKMARKS_FILE") else { return };
        let text = std::fs::read_to_string(path).unwrap();
        let items = parse_html(text.trim_start_matches('\u{feff}'));
        for b in &items {
            println!("{b:?}");
        }
        assert!(!items.is_empty());
        assert_eq!(parse_html(&to_html(&items)), items);
    }

    #[test]
    fn a_damaged_file_is_kept_aside_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("rf-bookmarks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bookmarks.json");

        // no file yet: an empty bar, and nothing set aside
        assert!(load(&path).items.is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        // a damaged file: an empty bar, but the file itself survives under its `.bozuk-` name
        std::fs::write(&path, "[{\"kind\":\"link\",\"name\":\"cut off\"").unwrap();
        assert!(load(&path).items.is_empty());
        assert!(!path.exists());
        let kept: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].file_name().unwrap().to_string_lossy().starts_with("bookmarks.json.bozuk-"));
        assert!(std::fs::read_to_string(&kept[0]).unwrap().contains("cut off"));

        // saving after that writes a fresh file and leaves the kept copy alone
        let list = vec![Bookmark::Link { name: "Tools".into(), target: r"C:\Tools".into() }];
        let store = Bookmarks { items: Arc::new(list.clone()), unreadable: false };
        save(&path, &store).unwrap();
        assert_eq!(*load(&path).items, list);
        assert!(kept[0].exists());
        // and no temporary file is left behind
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entities_escape_and_unescape_in_one_pass() {
        assert_eq!(unescape("a &amp;lt; b"), "a &lt; b");
        assert_eq!(unescape("&lt;tag&gt; &quot;x&quot; &#39;y&#39;"), "<tag> \"x\" 'y'");
        assert_eq!(unescape("plain & simple"), "plain & simple");
        assert_eq!(escape("a & b <c> \"d\""), "a &amp; b &lt;c&gt; &quot;d&quot;");
        let tag = format!("A HREF=\"https://example.com/\" ICON=\"data:image/png;base64,{}\"", "A".repeat(4000));
        assert_eq!(attr(&tag, "href").as_deref(), Some("https://example.com/"));
    }

    #[test]
    fn bookmarks_follow_the_nearest_renamed_folder() {
        let mut items = vec![
            Bookmark::Link { name: "file.txt".into(), target: r"C:\Work\App\file.txt".into() },
            Bookmark::Link { name: "Mine".into(), target: r"C:\Work\notes.txt".into() },
            Bookmark::Link { name: "Other".into(), target: r"D:\Elsewhere\x.txt".into() },
        ];
        let pairs = vec![
            (PathBuf::from(r"C:\Work"), PathBuf::from(r"C:\Job")),
            (PathBuf::from(r"C:\Work\App"), PathBuf::from(r"C:\Apps\App2")),
        ];
        assert!(followed(&items, &pairs));
        followed_apply(&mut items, &pairs);
        let targets: Vec<&str> = items.iter().map(|b| match b { Bookmark::Link { target, .. } => target.as_str(), _ => "" }).collect();
        assert_eq!(targets, [r"C:\Apps\App2\file.txt", r"C:\Job\notes.txt", r"D:\Elsewhere\x.txt"]);
        // a swap: each takes the other's name, looked up once
        let mut items = vec![Bookmark::Link { name: "A".into(), target: r"C:\A".into() }];
        followed_apply(&mut items, &[(PathBuf::from(r"C:\A"), PathBuf::from(r"C:\B")), (PathBuf::from(r"C:\B"), PathBuf::from(r"C:\A"))]);
        assert!(matches!(&items[0], Bookmark::Link { target, .. } if target == r"C:\B"));
    }

    #[test]
    fn writes_what_it_reads_back() {
        let items = parse_html(SAMPLE);
        assert_eq!(parse_html(&to_html(&items)), items);
        assert!(to_html(&items).contains("file:///D:/Projects/My%20Folder"));
    }

    #[test]
    #[cfg(not(windows))]
    fn a_folder_of_linux_is_a_place_and_not_a_web_address() {
        use super::{href_of, local_path, target_of};
        let folder = Bookmark::for_path(std::path::Path::new("/home/me/My Work"));
        let Bookmark::Link { target, .. } = &folder else { panic!() };
        assert_eq!(local_path(target).as_deref(), Some(std::path::Path::new("/home/me/My Work")));
        assert_eq!(local_path("https://example.com/a"), None);
        // and it comes back from an exported file as it was
        assert_eq!(href_of("/home/me/My Work"), "file:///home/me/My%20Work");
        assert_eq!(target_of("file:///home/me/My%20Work"), "/home/me/My Work");
        assert_eq!(parse_html(&to_html(std::slice::from_ref(&folder))), [folder]);
    }

    #[test]
    #[cfg(windows)]
    fn an_unreadable_bookmarks_file_is_not_overwritten_on_save() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("rf-bookmarks-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bookmarks.json");

        let original = Bookmarks {
            items: Arc::new(vec![Bookmark::Link {
                name: "Projects".into(),
                target: r"D:\Projects".into(),
            }]),
            unreadable: false,
        };
        save(&path, &original).unwrap();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let mut loaded = load(&path);
        drop(lock);

        assert!(loaded.items.is_empty());
        assert!(path.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        Arc::make_mut(&mut loaded.items).push(Bookmark::Link {
            name: "New".into(),
            target: r"C:\New".into(),
        });
        let err = save(&path, &loaded).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let recovered = load(&path);
        assert_eq!(recovered.items, original.items);
        save(&path, &recovered).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmarks_follow_a_rename_and_keep_a_name_of_the_users_own() {
        let top = if cfg!(windows) { r"C:\top" } else { "/top" };
        let at = |path: &str| path.split('/').fold(std::path::PathBuf::from(top), |dir, part| dir.join(part));
        let link = |name: &str, target: std::path::PathBuf| Bookmark::Link { name: name.into(), target: target.to_string_lossy().into_owned() };
        let web = Bookmark::Link { name: "a".into(), target: "https://example.com/a".into() };
        let group = |children| Bookmark::Folder { name: "a".into(), children };
        let mut items = vec![link("a", at("a")), link("Mine", at("b")), web.clone(), group(vec![link("in", at("a/in"))]), link("ab", at("ab"))];
        assert!(!followed(&items, &[(at("x"), at("y"))]), "nothing of it is a bookmark");
        let swap = [(at("a"), at("b")), (at("b"), at("a"))];
        assert!(followed(&items, &swap));
        followed_apply(&mut items, &swap);
        assert_eq!(items, [link("b", at("b")), link("Mine", at("a")), web, group(vec![link("in", at("b/in"))]), link("ab", at("ab"))]);
    }

    #[test]
    fn the_bookmark_of_a_tag_follows_it_and_keeps_a_name_of_the_users_own() {
        let tag = |name: &str, id| Bookmark::for_tag(&rf_core::tags::TagDef { id, name: name.into(), color: 0 });
        let own = Bookmark::Link { name: "Mine".into(), target: "tag:3".into() };
        let path = Bookmark::Link { name: "Work".into(), target: r"C:\Work".into() };
        let group = |children| Bookmark::Folder { name: "Work".into(), children };
        let mut items = vec![tag("Work", 3), own.clone(), path.clone(), tag("Work", 30), group(vec![tag("Work", 3)])];
        assert!(!super::tag_followed(&mut items, 4, "Work", Some("Job")), "no bookmark of that tag");
        assert!(super::tag_followed(&mut items, 3, "Work", Some("Job")));
        assert_eq!(items, [tag("Job", 3), own, path.clone(), tag("Work", 30), group(vec![tag("Job", 3)])]);
        // deleted: its bookmarks go, whatever they are called
        assert!(super::tag_followed(&mut items, 3, "Job", None));
        assert_eq!(items, [path, tag("Work", 30), group(vec![])]);
    }

    #[test]
    fn the_bookmark_of_a_tag_is_a_link_that_older_versions_can_read() {
        let tag = Bookmark::for_tag(&rf_core::tags::TagDef { id: 3, name: "R&D".into(), color: 0 });
        assert_eq!(serde_json::to_string(&tag).unwrap(), r#"{"kind":"link","name":"R&D","target":"tag:3"}"#);
        assert_eq!(super::tag_id("tag:3"), Some(3));
        for other in ["tag:", "tag:red", "https://example.com/tag:3", r"C:\tag"] {
            assert_eq!(super::tag_id(other), None, "{other}");
        }
        assert_eq!(super::local_path("tag:3"), None);
        // and it comes back from an exported file as it was
        assert_eq!(parse_html(&to_html(std::slice::from_ref(&tag))), [tag]);
    }

    #[test]
    fn queued_edits_that_change_nothing_do_not_write_the_file() {
        let (_, should_save) = apply_loaded(Bookmarks::default(), vec![Box::new(|_| {})]);
        assert!(!should_save);
    }

    #[test]
    fn queued_edits_apply_to_loaded_bookmarks_in_order() {
        let loaded = Bookmarks {
            items: Arc::new(vec![Bookmark::Link { name: "Docs".into(), target: r"C:\Docs".into() }]),
            unreadable: false,
        };
        let pending: Vec<PendingEdit> = vec![
            Box::new(|b| b.push(Bookmark::Link { name: "Tools".into(), target: r"C:\Tools".into() })),
            Box::new(|b| {
                if let Some(Bookmark::Link { name, .. }) = b.get_mut(0) {
                    *name = "Documents".into();
                }
            }),
        ];
        let (store, should_save) = apply_loaded(loaded, pending);
        assert!(should_save);
        assert_eq!(
            *store.items,
            vec![
                Bookmark::Link { name: "Documents".into(), target: r"C:\Docs".into() },
                Bookmark::Link { name: "Tools".into(), target: r"C:\Tools".into() },
            ]
        );
    }

    #[test]
    fn apply_loaded_without_pending_edits_does_not_request_save() {
        let loaded = Bookmarks {
            items: Arc::new(vec![Bookmark::Link { name: "Docs".into(), target: r"C:\Docs".into() }]),
            unreadable: false,
        };
        let ptr_before = Arc::clone(&loaded.items);
        let (store, should_save) = apply_loaded(loaded.clone(), Vec::new());
        assert!(!should_save);
        assert_eq!(store, loaded);
        assert!(Arc::ptr_eq(&store.items, &ptr_before));
    }

    #[test]
    fn queued_edits_preserve_unreadable_flag_and_existing_bookmarks() {
        let unreadable = Bookmarks { items: Arc::new(Vec::new()), unreadable: true };
        let pending: Vec<PendingEdit> = vec![Box::new(|b| {
            b.push(Bookmark::Link { name: "New".into(), target: r"C:\New".into() });
        })];
        let (store, should_save) = apply_loaded(unreadable, pending);
        assert!(should_save);
        assert!(store.unreadable);
        let dir = std::env::temp_dir().join(format!("rf-bookmarks-unreadable-pending-{}", std::process::id()));
        let err = save(&dir.join("bookmarks.json"), &store).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        // An import queued while disk bookmarks are still loading appends as a folder rather than replacing them.
        let disk = Bookmarks {
            items: Arc::new(vec![Bookmark::Link { name: "Existing".into(), target: r"D:\Existing".into() }]),
            unreadable: false,
        };
        let imported = vec![Bookmark::Link { name: "Imported".into(), target: "https://example.com".into() }];
        let import_edit: Vec<PendingEdit> = vec![Box::new(move |b| {
            if b.is_empty() {
                *b = imported;
            } else {
                b.push(Bookmark::Folder { name: "browser".into(), children: imported });
            }
        })];
        let (merged, should_save) = apply_loaded(disk, import_edit);
        assert!(should_save);
        assert_eq!(merged.items.len(), 2);
        assert!(matches!(&merged.items[1], Bookmark::Folder { name, children } if name == "browser" && children.len() == 1));
    }
}
