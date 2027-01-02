//! "Open with" on Linux: the programs the desktop offers for a file type, read the freedesktop way.
//!
//! - A file's type is its MIME type, found from its extension in shared-mime-info's `globs2` (the heaviest
//!   glob wins); its aliases (`aliases`: `video/x-matroska` is `video/matroska`) are the same type, and its
//!   parents (`subclasses`: `text/x-rust` is a `text/plain`) are offered for too. A file without an extension
//!   has its type from its whole name (`Makefile`), else from how it starts (`magic`).
//! - The programs are `.desktop` files: the user's and the system's `mimeapps.list` name the default ones and
//!   the added and removed ones, and each `applications` folder's `mimeinfo.cache` lists the rest.
//! - A program starts with its `Exec=` line, the files put in for its field codes (`%f %F %u %U`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::ctxmenu::ShellIcon;

/// One program offered for a file type: the name its menu row shows, its icon (a theme name or a path) and the
/// icon itself when a PNG of it was found.
#[derive(Clone)]
pub struct App {
    pub name: String,
    /// The `.desktop` file id (`org.gnome.TextEditor.desktop`): as on Windows (issue 3725), two programs can share one name,
    /// so a row is opened by this, never by its name
    pub id: String,
    pub icon_location: String,
    pub icon_index: i32,
    pub icon: Option<ShellIcon>,
}

/// The programs offered for `ext` (".txt"): the default first, then the ones the user added, then the rest, each
/// once; hidden and removed ones are left out.
pub fn handlers(ext: &str) -> Vec<App> {
    let dirs = Dirs::from_env();
    apps_for(ext, &dirs)
        .into_iter()
        .map(|e| {
            let icon = find_icon(&e.icon, &dirs.data);
            App { name: e.name, id: e.id, icon_location: e.icon, icon_index: 0, icon }
        })
        .collect()
}

/// The MIME type of an extension ("txt"), from the desktop's type database.
pub(crate) fn mime_for_ext(ext: &str) -> Option<String> {
    mime_of(ext.trim_start_matches('.'), &Dirs::from_env().data)
}

/// The name of the program that opens `path` when it is double-clicked: the first of the programs offered for its
/// extension (the desktop's default). `None` for a file with no extension or no program (Properties shows "Not selected").
pub fn default_app_name(path: &Path) -> Option<String> {
    default_app_in(path, &Dirs::from_env())
}

fn default_app_in(path: &Path, dirs: &Dirs) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    apps_for(ext, dirs).into_iter().next().map(|e| e.name)
}

/// Makes the program `id` (a `.desktop` file id) the one that opens files of `ext`'s type: the user's `mimeapps.list` gets it as the
/// default and among the added programs (a program that does not list the type is then still offered), and it is no longer
/// among the removed ones. The rest of the file is kept as it was.
pub fn set_default(ext: &str, id: &str) -> anyhow::Result<()> {
    set_default_in(ext, id, &Dirs::from_env())
}

fn set_default_in(ext: &str, id: &str, dirs: &Dirs) -> anyhow::Result<()> {
    let ext = ext.trim_start_matches('.');
    let mime = mime_of(ext, &dirs.data).ok_or_else(|| anyhow::anyhow!("no file type is known for .{ext}"))?;
    let data = mime_data(dirs);
    let aliases = &data.aliases;
    // (xdg-open / xdg-mime on non-GNOME/KDE desktops still query legacy aliases such as video/x-matroska
    // without consulting mime/aliases, so every alias of the type gets the new default too)
    let mimes = aliases.names(&mime);
    let dir = dirs.config.first().filter(|d| d.is_absolute()).ok_or_else(|| anyhow::anyhow!("no config folder"))?;
    let mut path = dir.join("mimeapps.list");
    // (a list kept in a dotfiles repository is a link: the file it points to is written, the link stays)
    if let Ok(real) = std::fs::canonicalize(&path) {
        path = real;
    }
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // (a list that cannot be read is not replaced by one with a single line)
        Err(e) => return Err(e.into()),
    };
    let text = mimes.iter().fold(old, |acc, m| with_default(&acc, m, id));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let scratch = path.with_file_name(format!("mimeapps.list.rf-{}", std::process::id()));
    std::fs::write(&scratch, text)?;
    if let Err(e) = std::fs::rename(&scratch, &path) {
        let _ = std::fs::remove_file(&scratch);
        return Err(e.into());
    }
    Ok(())
}

/// `text` (a `mimeapps.list`) with `id` as the default for `mime`, added to its associations and not removed.
fn with_default(text: &str, mime: &str, id: &str) -> String {
    let t = edit_list(text, "Default Applications", mime, |_| vec![id.to_string()]);
    let t = edit_list(&t, "Added Associations", mime, |mut l| {
        if !l.iter().any(|x| x == id) {
            l.push(id.to_string());
        }
        l
    });
    edit_list(&t, "Removed Associations", mime, |l| l.into_iter().filter(|x| x != id).collect())
}

/// Changes the programs listed for `mime` in `[section]`: `change` gets them (none when the line is not there) and returns the
/// new list; an empty one takes the line out. Every other line stays where it is; a missing section is added at the end.
fn edit_list(text: &str, section: &str, mime: &str, change: impl Fn(Vec<String>) -> Vec<String>) -> String {
    let join = |lines: Vec<String>| lines.join("\n") + "\n";
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let header = format!("[{section}]");
    let Some(start) = lines.iter().position(|l| l.trim() == header) else {
        let list = change(Vec::new());
        if !list.is_empty() {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(header);
            lines.push(format!("{mime}={};", list.join(";")));
        }
        return join(lines);
    };
    let end = lines[start + 1..].iter().position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |i| start + 1 + i);
    let hit = (start + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(k, _)| k.trim() == mime));
    let old: Vec<String> = hit
        .and_then(|i| lines[i].split_once('='))
        .map(|(_, v)| v.split(';').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect())
        .unwrap_or_default();
    let list = change(old);
    let line = format!("{mime}={};", list.join(";"));
    match (hit, list.is_empty()) {
        (Some(i), true) => {
            lines.remove(i);
        }
        (Some(i), false) => lines[i] = line,
        (None, true) => {}
        (None, false) => {
            // (after the section's last line, before the blank lines that lead to the next one)
            let mut at = end;
            while at > start + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            lines.insert(at, line);
        }
    }
    join(lines)
}

/// "Choose another app": every program that opens files and is shown in the desktop's app list, by name, but the ones
/// `handlers(ext)` offers already. Linux has no chooser of its own to hand this to (the portal's needs a window of the
/// desktop's toolkit to sit on), so the menu lists them.
pub fn other_apps(ext: &str) -> Vec<App> {
    let dirs = Dirs::from_env();
    // (by identity, not by name: two versions of one program share a display name, issue 3725)
    let offered: Vec<String> = apps_for(ext, &dirs).into_iter().map(|e| e.id).collect();
    others(&offered, all_apps(&dirs))
        .into_iter()
        .map(|e| {
            let icon = find_icon(&e.icon, &dirs.data);
            App { name: e.name, id: e.id, icon_location: e.icon, icon_index: 0, icon }
        })
        .collect()
}

/// The programs of `all` that open files and are not in `offered`, by name.
fn others(offered: &[String], all: Vec<Entry>) -> Vec<Entry> {
    // (`offered` holds desktop ids: two programs can share one display name, issue 3725)
    let offered: HashSet<&str> = offered.iter().map(String::as_str).collect();
    let mut out: Vec<Entry> = all.into_iter().filter(|e| !e.no_display && takes_files(&e.exec) && !offered.contains(e.id.as_str())).collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out.dedup_by(|a, b| a.id == b.id);
    out
}

/// Whether an `Exec` line has a place for files (a program without one would start without the file).
fn takes_files(exec: &str) -> bool {
    split_exec(exec).iter().any(|w| ["%f", "%F", "%u", "%U"].iter().any(|c| w.contains(c)))
}

/// The language names are shown in: the first of the variables that says one (an empty one is as good as not set).
pub(crate) fn language(var: impl Fn(&str) -> Option<String>) -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|k| var(k)).find(|v| !v.is_empty()).unwrap_or_default()
}

/// Every application of the data folders, each desktop id once (the first folder's wins; `a/b.desktop` is `a-b.desktop`).
fn all_apps(dirs: &Dirs) -> Vec<Entry> {
    let lang = language(|k| std::env::var(k).ok());
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for d in &dirs.data {
        let apps = d.join("applications");
        let mut stack = vec![apps.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|x| x != "desktop") {
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&apps) else { continue };
                let id = rel.to_string_lossy().replace('/', "-");
                if seen.contains(&id) {
                    continue;
                }
                seen.insert(id.clone());
                if let Ok(text) = std::fs::read_to_string(&path)
                    && let Some(entry) = parse_entry(&id, &path, &text, &lang)
                {
                    out.push(entry);
                }
            }
        }
    }
    out
}

/// The extension (".glb") "Open with" lists programs for: the items' own, when they all have the same one.
/// Its case is kept (`.C` is C++, `.c` is C: see `mime_of`); extensions that differ only in case are one selection.
/// Files without an extension have their MIME type here ("text/x-makefile"), which every function that takes an extension takes too.
/// It can read the files, so it is not for the interface thread.
pub fn ext_for_items(items: &[PathBuf]) -> Option<String> {
    items_type(items, &Dirs::from_env().data)
}

fn items_type(items: &[PathBuf], data: &[PathBuf]) -> Option<String> {
    // (read once, and only when a file needs it)
    let mut types = None;
    let mut ext = |p: &Path| match p.extension() {
        Some(e) => Some(format!(".{}", e.to_string_lossy())),
        None => type_without_ext(p, types.get_or_insert_with(|| Types::read(data))),
    };
    let first = ext(items.first()?)?;
    items.iter().skip(1).all(|p| ext(p).is_some_and(|e| e.to_lowercase() == first.to_lowercase())).then_some(first)
}

/// The type of a file whose name has no extension, found as the desktop finds it: from the whole name (`Makefile`, `README`), else
/// from how the file starts, else plain text when it reads as text. `None` for a folder, and for what is not on the disk and has no
/// known name.
fn type_without_ext(path: &Path, types: &Types) -> Option<String> {
    use std::io::Read as _;
    let meta = std::fs::metadata(path).ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    let known = types.names.iter().filter(|g| g.matches(&name)).max_by_key(|g| (g.weight, g.glob.len()));
    if let Some(g) = known {
        return Some(g.mime.clone());
    }
    // (only a real file is read: a pipe would wait for a program to write to it)
    if !meta?.is_file() {
        return None;
    }
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(HEAD).read_to_end(&mut head).ok()?;
    let by_content = types
        .magic
        .iter()
        .filter_map(|magic| magic_type(magic, &head))
        .reduce(|best, other| if other.0 > best.0 { other } else { best });
    Some(match by_content {
        Some((_, mime)) => mime,
        // (the test of the shared-mime-info specification; an empty file is one to write in)
        None if head.iter().take(128).all(|b| *b >= 0x20 || matches!(b, b'\t' | b'\n' | b'\r')) => "text/plain".into(),
        None => "application/octet-stream".into(),
    })
}

/// How much of a file is read to find its type. Only a few rare types are told further in.
const HEAD: u64 = 16 << 10;

/// What shared-mime-info knows of files by their whole name and by how they start.
struct Types {
    names: Vec<NameGlob>,
    magic: Vec<Vec<u8>>,
}

impl Types {
    fn read(data: &[PathBuf]) -> Types {
        Types { names: name_globs(data), magic: data.iter().filter_map(|d| std::fs::read(d.join("mime/magic")).ok()).collect() }
    }
}

/// A name of shared-mime-info's `globs2` that is not just an extension: `makefile`, `readme*`.
struct NameGlob {
    weight: u32,
    mime: String,
    glob: String,
    case_sensitive: bool,
}

impl NameGlob {
    fn matches(&self, name: &str) -> bool {
        if self.case_sensitive { fits(self.glob.as_bytes(), name.as_bytes()) } else { fits(self.glob.to_lowercase().as_bytes(), name.to_lowercase().as_bytes()) }
    }
}

fn name_globs(data: &[PathBuf]) -> Vec<NameGlob> {
    let mut out = Vec::new();
    for d in data {
        let Ok(text) = std::fs::read_to_string(d.join("mime/globs2")) else { continue };
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let mut parts = line.splitn(4, ':');
            let (Some(weight), Some(mime), Some(glob)) = (parts.next(), parts.next(), parts.next()) else { continue };
            if glob.starts_with("*.") {
                continue;
            }
            let case_sensitive = parts.next().is_some_and(|f| f.split(',').any(|f| f == "cs"));
            out.push(NameGlob { weight: weight.parse().unwrap_or(50), mime: mime.into(), glob: glob.into(), case_sensitive });
        }
    }
    out
}

/// Whether `name` fits `glob`: `*` is any text, `?` one byte, `[a-z]` one byte of a set.
fn fits(glob: &[u8], name: &[u8]) -> bool {
    match glob {
        [] => name.is_empty(),
        [b'*', rest @ ..] => (0..=name.len()).any(|i| fits(rest, &name[i..])),
        [b'[', rest @ ..] if rest.contains(&b']') => {
            let end = rest.iter().position(|b| *b == b']').unwrap_or(0);
            let (mut set, mut hit) = (&rest[..end], false);
            while let Some(&first) = set.first() {
                let last = if set.len() > 2 && set[1] == b'-' { set[2] } else { first };
                hit |= name.first().is_some_and(|b| (first..=last).contains(b));
                set = &set[if last == first { 1 } else { 3 }.min(set.len())..];
            }
            hit && fits(&rest[end + 1..], &name[1..])
        }
        [one, rest @ ..] => name.first().is_some_and(|b| *one == b'?' || b == one) && fits(rest, &name[1..]),
    }
}

/// The type shared-mime-info's `magic` file gives a file that starts with `head`, and how sure it is (its priority). The types are in
/// the order of their priority, so the first one that fits is the answer. `None` also for a damaged list.
fn magic_type(magic: &[u8], head: &[u8]) -> Option<(u32, String)> {
    let mut rest = magic.strip_prefix(b"MIME-Magic\0\n")?;
    let mut section: Option<(u32, String)> = None;
    // How deep the rules above this one fit. A rule counts only under one that fits, and a type fits when a rule with none below it does.
    let mut depth = 0;
    let mut last_fits = false;
    while !rest.is_empty() {
        if rest[0] == b'[' {
            if last_fits {
                return section;
            }
            let end = rest.iter().position(|b| *b == b'\n')?;
            let (priority, mime) = std::str::from_utf8(&rest[1..end]).ok()?.strip_suffix(']')?.split_once(':')?;
            section = Some((priority.parse().ok()?, mime.to_string()));
            (depth, last_fits) = (0, false);
            rest = &rest[end + 1..];
            continue;
        }
        let (rule, after) = MagicRule::read(rest)?;
        rest = after;
        if last_fits && rule.indent < depth {
            return section;
        }
        last_fits = false;
        if rule.indent <= depth {
            let hit = rule.fits(head);
            depth = if hit { rule.indent + 1 } else { rule.indent };
            last_fits = hit;
        }
    }
    if last_fits { section } else { None }
}

/// One line of `magic`: `[indent]>offset=value[&mask][~word][+range]`, the value and the mask as raw bytes.
struct MagicRule<'a> {
    indent: usize,
    offset: usize,
    value: &'a [u8],
    mask: Option<&'a [u8]>,
    word: usize,
    range: usize,
}

impl<'a> MagicRule<'a> {
    fn read(line: &'a [u8]) -> Option<(MagicRule<'a>, &'a [u8])> {
        fn number(b: &[u8]) -> Option<(usize, &[u8])> {
            let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
            Some((std::str::from_utf8(&b[..n]).ok()?.parse().ok()?, &b[n..]))
        }
        let (indent, rest) = if line[0] == b'>' { (0, line) } else { number(line)? };
        let (offset, rest) = number(rest.strip_prefix(b">")?)?;
        let rest = rest.strip_prefix(b"=")?;
        let len = u16::from_be_bytes([*rest.first()?, *rest.get(1)?]) as usize;
        let value = rest.get(2..2 + len)?;
        let mut rule = MagicRule { indent, offset, value, mask: None, word: 1, range: 1 };
        let mut rest = &rest[2 + len..];
        loop {
            match rest.split_first()? {
                (b'\n', after) => return Some((rule, after)),
                (b'&', after) => {
                    rule.mask = Some(after.get(..len)?);
                    rest = &after[len..];
                }
                (b'~', after) => (rule.word, rest) = number(after)?,
                (b'+', after) => (rule.range, rest) = number(after)?,
                _ => return None,
            }
        }
    }

    fn fits(&self, head: &[u8]) -> bool {
        // (numbers of the machine's own byte order are written big-endian)
        let swap = cfg!(target_endian = "little") && self.word > 1;
        let at = |i: usize| if swap { i / self.word * self.word + self.word - 1 - i % self.word } else { i };
        let byte = |of: &[u8], i: usize| of.get(at(i)).copied().unwrap_or(0);
        (self.offset..self.offset.saturating_add(self.range)).take_while(|start| start + self.value.len() <= head.len()).any(|start| {
            (0..self.value.len()).all(|i| {
                let mask = self.mask.map_or(0xff, |m| byte(m, i));
                head[start + i] & mask == byte(self.value, i) & mask
            })
        })
    }
}

/// Opens `items` with the program `id` (its `.desktop` file id, [`App::id`]) among those offered for `ext`.
pub fn invoke(ext: &str, id: &str, items: &[PathBuf]) -> anyhow::Result<()> {
    let dirs = Dirs::from_env();
    // (a program of "Choose another app" is not one of the type's: it is looked for among all of them)
    let entry = apps_for(ext, &dirs)
        .into_iter()
        .find(|e| e.id == id)
        .or_else(|| all_apps(&dirs).into_iter().find(|e| e.id == id))
        .ok_or_else(|| anyhow::anyhow!("no program {id:?} for {ext}"))?;
    let dir = items.first().and_then(|p| entry.start_in(p));
    for argv in command_lines(&entry, items) {
        let argv = if entry.terminal { in_terminal(argv)? } else { argv };
        let (program, args) = argv.split_first().ok_or_else(|| anyhow::anyhow!("{}: empty Exec line", entry.id))?;
        crate::shell::spawn_detached(Path::new(program), args, dir.as_deref())?;
    }
    // (a file opened with a program of the user's choice is one of the recent files too, as with a double-click)
    let files = items.to_vec();
    std::thread::spawn(move || files.iter().for_each(|p| crate::recent::note(p)));
    Ok(())
}

/// The desktop's program for plain text (`text/plain`'s default, else the first one offered for it): what "Edit in text editor"
/// (F4) starts when Settings names no editor, as Notepad is on Windows. Its name, for Settings.
pub fn text_editor_name() -> Option<String> {
    text_editor_in(&Dirs::from_env()).map(|e| e.name)
}

/// Opens `items` in the desktop's program for plain text ([`text_editor_name`]), whatever their own type is.
pub fn open_in_text_editor(items: &[PathBuf]) -> anyhow::Result<()> {
    let entry = text_editor_in(&Dirs::from_env()).ok_or_else(|| anyhow::anyhow!("no program for plain text"))?;
    // (a program that takes one file at a time is started once for each: at most 20 of them, as Notepad on Windows)
    let one_each = !(entry.exec.contains("%F") || entry.exec.contains("%U"));
    let items = if one_each { &items[..items.len().min(20)] } else { items };
    invoke(".txt", &entry.id, items)
}

fn text_editor_in(dirs: &Dirs) -> Option<Entry> {
    apps_for(".txt", dirs).into_iter().next()
}

/// A list of folders from the environment, or `default` when it is not set **or empty**: the XDG spec takes both as the same.
pub(crate) fn xdg_list(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.into())
}

/// Where the desktop keeps its settings and data (XDG Base Directory), most important first.
#[derive(Debug, Clone, Default)]
pub(crate) struct Dirs {
    pub config: Vec<PathBuf>,
    pub data: Vec<PathBuf>,
}

impl Dirs {
    pub(crate) fn from_env() -> Dirs {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let list = |name: &str, default: &str| -> Vec<PathBuf> {
            let v = var(name).unwrap_or_else(|| default.into());
            std::env::split_paths(&v).filter(|p| p.is_absolute()).collect()
        };
        let mut config = vec![var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"))];
        config.extend(list("XDG_CONFIG_DIRS", "/etc/xdg"));
        let mut data = vec![var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"))];
        data.extend(list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
        Dirs { config, data }
    }
}

/// A `.desktop` file, as much of it as "Open with" needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub exec: String,
    pub icon: String,
    /// `NoDisplay=true`: a program that opens files but is not in the app list (offered for its types, not among all)
    pub no_display: bool,
    /// `Terminal=true`: a program that runs in a terminal (vim)
    pub terminal: bool,
    /// `Path=`: the folder it is started in, when the entry names one
    pub folder: String,
}

impl Entry {
    /// Where the program is started: its own folder when it names one that is there (Wine's programs do), else the one of its file.
    fn start_in(&self, file: &Path) -> Option<PathBuf> {
        Some(PathBuf::from(&self.folder)).filter(|d| d.is_dir()).or_else(|| file.parent().map(Path::to_path_buf))
    }
}

/// The programs for `ext`, in the order they are offered. `ext` can be a MIME type ([`ext_for_items`]).
pub(crate) fn apps_for(ext: &str, dirs: &Dirs) -> Vec<Entry> {
    // (no extension has a slash in it)
    if ext.contains('/') {
        return apps_for_mime(ext, dirs);
    }
    // (the case stays: a case-sensitive glob is a different type, `*.C` against `*.c`)
    let ext = ext.trim_start_matches('.');
    if ext.is_empty() {
        return Vec::new();
    }
    let Some(mime) = mime_of(ext, &dirs.data) else { return Vec::new() };
    apps_for_mime(&mime, dirs)
}

/// Opens `path` with the desktop's program for `mime`, for a file whose extension names another type (#5961).
/// False when there is none or it did not start.
pub(crate) fn open_as(mime: &str, path: &Path) -> bool {
    let dirs = Dirs::from_env();
    let Some(entry) = apps_for_mime(mime, &dirs).into_iter().next() else { return false };
    let dir = entry.start_in(path);
    command_lines(&entry, std::slice::from_ref(&path.to_path_buf()))
        .into_iter()
        .map(|argv| if entry.terminal { in_terminal(argv).unwrap_or_default() } else { argv })
        .all(|argv| argv.split_first().is_some_and(|(program, args)| crate::shell::spawn_detached(Path::new(program), args, dir.as_deref()).is_ok()))
}

fn apps_for_mime(mime: &str, dirs: &Dirs) -> Vec<Entry> {
    let data = mime_data(dirs);
    let aliases = &data.aliases;
    let types = expand_parents(mime, &data.parents, aliases);
    let lists = &data.lists;
    let lang = language(|k| std::env::var(k).ok());

    let mut ids: Vec<String> = Vec::new();
    let push = |id: &str, ids: &mut Vec<String>| {
        if !ids.iter().any(|i| i == id) {
            ids.push(id.to_string());
        }
    };
    for t in &types {
        for id in lists.default.get(t).into_iter().flatten() {
            push(id, &mut ids);
        }
    }
    for t in &types {
        for id in lists.added.get(t).into_iter().flatten() {
            push(id, &mut ids);
        }
    }
    for id in cached_ids(&data.cached, &types, aliases) {
        push(&id, &mut ids);
    }
    let removed = |id: &str| types.iter().any(|t| lists.removed.get(t).is_some_and(|r| r.iter().any(|x| x == id)));
    let mut out: Vec<Entry> = Vec::new();
    for id in ids {
        if removed(&id) {
            continue;
        }
        if let Some(e) = find_entry(&id, &dirs.data, &lang)
            && !out.iter().any(|o| o.id == e.id)
        {
            out.push(e);
        }
    }
    out
}

/// The parsed `globs2` tables, kept until a file changes: opening a file asked for its type
/// by reading and scanning the whole database, every time. Case-sensitive globs are keyed as
/// written, case-blind ones lower-cased; each key keeps its heaviest entry, first on a tie,
/// as the scan did.
struct Globs {
    stamps: Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)>,
    sensitive: HashMap<String, ((u32, bool), String)>,
    blind: HashMap<String, ((u32, bool), String)>,
}

static GLOBS: std::sync::Mutex<Option<Globs>> = std::sync::Mutex::new(None);

fn globs(data: &[PathBuf]) -> std::sync::MutexGuard<'static, Option<Globs>> {
    let stamps: Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)> = data
        .iter()
        .map(|d| {
            let path = d.join("mime/globs2");
            let stamp = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len())));
            (path, stamp)
        })
        .collect();
    let mut cache = GLOBS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_some_and(|g| g.stamps == stamps) {
        return cache;
    }
    let mut sensitive: HashMap<String, ((u32, bool), String)> = HashMap::new();
    let mut blind: HashMap<String, ((u32, bool), String)> = HashMap::new();
    for (path, _) in &stamps {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let mut parts = line.splitn(4, ':');
            let (Some(weight), Some(mime), Some(glob)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let case_sensitive = parts.next().is_some_and(|f| f.split(',').any(|f| f == "cs"));
            let rank = (weight.parse::<u32>().unwrap_or(50), case_sensitive);
            let (table, key) = if case_sensitive {
                (&mut sensitive, glob.to_string())
            } else {
                (&mut blind, glob.to_ascii_lowercase())
            };
            let entry = table.entry(key).or_insert_with(|| (rank, mime.to_string()));
            if rank > entry.0 {
                *entry = (rank, mime.to_string());
            }
        }
    }
    *cache = Some(Globs { stamps, sensitive, blind });
    cache
}

/// The MIME type of an extension: the heaviest `*.ext` glob of shared-mime-info.
fn mime_of(ext: &str, data: &[PathBuf]) -> Option<String> {
    let want = format!("*.{ext}");
    // (a case-sensitive glob that matches wins over a case-blind one of the same weight: `*.C` is C++, `*.c` is C)
    let cache = globs(data);
    let table = cache.as_ref()?;
    [table.sensitive.get(&want), table.blind.get(&want.to_ascii_lowercase())]
        .into_iter()
        .flatten()
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, mime)| mime.clone())
}

/// The MIME type aliases of shared-mime-info (`mime/aliases`: `alias canonical`, e.g. `video/x-matroska video/matroska`).
/// Desktop files, `mimeinfo.cache`, `mimeapps.list` and `xdg-mime` often still use an alias where `globs2` names the
/// canonical type, so both resolve to the same key when reading and are updated together when writing a default.
#[derive(Debug, Default)]
struct Aliases {
    to_canonical: HashMap<String, String>,
    by_canonical: HashMap<String, Vec<String>>,
}

impl Aliases {
    fn read(data: &[PathBuf]) -> Aliases {
        let mut raw: HashMap<String, String> = HashMap::new();
        for d in data {
            let Ok(text) = std::fs::read_to_string(d.join("mime/aliases")) else { continue };
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let (Some(alias), Some(canon)) = (parts.next(), parts.next()) else { continue };
                if alias != canon {
                    raw.entry(alias.to_string()).or_insert_with(|| canon.to_string());
                }
            }
        }
        // Resolve chains and break cycles deterministically (shared-mime-info ships e.g. application/pkcs12 <-> application/x-pkcs12).
        let resolve = |start: &str| -> String {
            let mut cur = start;
            let mut seen: Vec<&str> = Vec::new();
            while let Some(next) = raw.get(cur) {
                if let Some(pos) = seen.iter().position(|&s| s == cur) {
                    return seen[pos..].iter().copied().min().unwrap_or(cur).to_string();
                }
                seen.push(cur);
                cur = next.as_str();
            }
            cur.to_string()
        };
        let mut keys: Vec<&str> = raw.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut to_canonical: HashMap<String, String> = HashMap::new();
        let mut by_canonical: HashMap<String, Vec<String>> = HashMap::new();
        for alias in keys {
            let canon = resolve(alias);
            if alias != canon {
                to_canonical.insert(alias.to_string(), canon.clone());
                let list = by_canonical.entry(canon).or_default();
                if !list.iter().any(|a| a == alias) {
                    list.push(alias.to_string());
                }
            }
        }
        Aliases { to_canonical, by_canonical }
    }

    fn canonical<'a>(&'a self, mime: &'a str) -> &'a str {
        self.to_canonical.get(mime).map(String::as_str).unwrap_or(mime)
    }

    /// `mime`'s canonical name followed by every alias that maps to it.
    fn names(&self, mime: &str) -> Vec<String> {
        let canon = self.canonical(mime);
        let mut out = vec![canon.to_string()];
        if let Some(aliases) = self.by_canonical.get(canon) {
            out.extend(aliases.iter().cloned());
        }
        out
    }
}

/// The `subclasses` table: each type and the types it is a kind of.
fn parents_map(data: &[PathBuf], aliases: &Aliases) -> HashMap<String, Vec<String>> {
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    for d in data {
        let Ok(text) = std::fs::read_to_string(d.join("mime/subclasses")) else { continue };
        for line in text.lines() {
            if let Some((child, parent)) = line.split_once(' ') {
                let child = aliases.canonical(child.trim()).to_string();
                let parent = aliases.canonical(parent.trim()).to_string();
                let list = parents.entry(child).or_default();
                if !list.contains(&parent) {
                    list.push(parent);
                }
            }
        }
    }
    parents
}

/// `mime` and the types it is a kind of, nearest first; every text type is also `text/plain`.
fn expand_parents(mime: &str, parents: &HashMap<String, Vec<String>>, aliases: &Aliases) -> Vec<String> {
    let mime = aliases.canonical(mime);
    let mut out = vec![mime.to_string()];
    let mut i = 0;
    while i < out.len() && out.len() < 16 {
        for p in parents.get(&out[i]).cloned().unwrap_or_default() {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        i += 1;
    }
    if mime.starts_with("text/") && !out.iter().any(|t| t == "text/plain") {
        out.push("text/plain".into());
    }
    out
}

/// The three lists of `mimeapps.list`, merged with the most important file first.
#[derive(Debug, Default)]
pub(crate) struct MimeApps {
    pub default: HashMap<String, Vec<String>>,
    pub added: HashMap<String, Vec<String>>,
    pub removed: HashMap<String, Vec<String>>,
}

impl MimeApps {
    fn files(dirs: &Dirs) -> Vec<PathBuf> {
        let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(str::to_lowercase).collect();
        let mut files: Vec<PathBuf> = Vec::new();
        for d in &dirs.config {
            files.extend(desktops.iter().map(|de| d.join(format!("{de}-mimeapps.list"))));
            files.push(d.join("mimeapps.list"));
        }
        for d in &dirs.data {
            let apps = d.join("applications");
            files.extend(desktops.iter().map(|de| apps.join(format!("{de}-mimeapps.list"))));
            files.push(apps.join("mimeapps.list"));
            // (the list before mimeapps.list: still the only one on some systems)
            files.push(apps.join("defaults.list"));
        }
        files
    }

    fn read_files(files: &[PathBuf], aliases: &Aliases) -> MimeApps {
        let mut out = MimeApps::default();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(f) {
                out.merge_with(&text, aliases);
            }
        }
        out
    }

    /// Adds one file's lists after the ones read already (which win for a default), folding aliases onto their canonical type.
    fn merge_with(&mut self, text: &str, aliases: &Aliases) {
        let mut section = "";
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                section = line;
                continue;
            }
            let Some((mime, ids)) = line.split_once('=') else { continue };
            let ids = ids.split(';').map(str::trim).filter(|i| !i.is_empty()).map(String::from);
            let list = match section {
                "[Default Applications]" => &mut self.default,
                "[Added Associations]" => &mut self.added,
                "[Removed Associations]" => &mut self.removed,
                _ => continue,
            };
            let key = aliases.canonical(mime.trim()).to_string();
            let have = list.entry(key).or_default();
            for id in ids {
                if !have.contains(&id) {
                    have.push(id);
                }
            }
        }
    }
}

/// Each folder's `mimeinfo.cache`, parsed into its lines in file order: type, then the ids it lists.
fn cached_maps(data: &[PathBuf]) -> Vec<Vec<(String, Vec<String>)>> {
    data.iter()
        .map(|d| {
            let mut lines = Vec::new();
            if let Ok(text) = std::fs::read_to_string(d.join("applications/mimeinfo.cache")) {
                for line in text.lines() {
                    if let Some((m, ids)) = line.split_once('=') {
                        lines.push((m.trim().to_string(), ids.split(';').map(str::trim).filter(|i| !i.is_empty()).map(String::from).collect()));
                    }
                }
            }
            lines
        })
        .collect()
}

/// The desktop ids `mimeinfo.cache` lists for each type in `types` (or any of its aliases), type by
/// type, folder by folder, in file order.
fn cached_ids(maps: &[Vec<(String, Vec<String>)>], types: &[String], aliases: &Aliases) -> Vec<String> {
    let mut out = Vec::new();
    for t in types {
        for lines in maps {
            for (m, ids) in lines {
                if aliases.canonical(m) == t.as_str() {
                    out.extend(ids.iter().cloned());
                }
            }
        }
    }
    out
}

/// The parsed MIME tables one Open-with lookup needs, kept between lookups.
struct MimeData {
    aliases: Aliases,
    parents: HashMap<String, Vec<String>>,
    lists: MimeApps,
    cached: Vec<Vec<(String, Vec<String>)>>,
}

/// What a source file looked like when it was parsed: there or not, its modified time and its size.
/// Installing a program, changing a default or regenerating a cache changes at least one of them,
/// so a lookup after such a change parses again instead of answering from before it.
type Stamp = (bool, Option<std::time::SystemTime>, u64);

fn stamp(path: &Path) -> Stamp {
    match std::fs::metadata(path) {
        Ok(md) => (true, md.modified().ok(), md.len()),
        Err(_) => (false, None, 0),
    }
}

/// The MIME tables for `dirs`, parsed once and kept while every source file is unchanged.
/// A lookup still stats each source file, so a new program or a changed default is seen at once;
/// what it no longer does is re-read and re-parse the whole of each table for every file type asked.
fn mime_data(dirs: &Dirs) -> Arc<MimeData> {
    let lists = MimeApps::files(dirs);
    let mut sources: Vec<PathBuf> = Vec::new();
    for d in &dirs.data {
        sources.push(d.join("mime/aliases"));
        sources.push(d.join("mime/subclasses"));
        sources.push(d.join("applications/mimeinfo.cache"));
    }
    sources.extend(lists.iter().cloned());
    let key: Vec<(PathBuf, Stamp)> = sources.iter().map(|p| (p.clone(), stamp(p))).collect();
    static KEPT: Mutex<Option<(Vec<(PathBuf, Stamp)>, Arc<MimeData>)>> = Mutex::new(None);
    if let Ok(kept) = KEPT.lock()
        && let Some((kept_key, data)) = &*kept
        && *kept_key == key
    {
        return Arc::clone(data);
    }
    let aliases = Aliases::read(&dirs.data);
    let data = Arc::new(MimeData { parents: parents_map(&dirs.data, &aliases), lists: MimeApps::read_files(&lists, &aliases), cached: cached_maps(&dirs.data), aliases });
    if let Ok(mut kept) = KEPT.lock() {
        *kept = Some((key, Arc::clone(&data)));
    }
    data
}

/// The `.desktop` file of a desktop id, from the first data folder that has it (`a-b.desktop` may also be `a/b.desktop`).
fn find_entry(id: &str, data: &[PathBuf], lang: &str) -> Option<Entry> {
    for d in data {
        let apps = d.join("applications");
        if let Some(p) = entry_file(&apps, id)
            && let Ok(text) = std::fs::read_to_string(&p)
        {
            return parse_entry(id, &p, &text, lang);
        }
    }
    None
}

/// The file of the id `id` below `apps`: a "-" in it may stand for a folder, at any depth (`wine-Programs-My-App.desktop` is
/// `wine/Programs/My-App.desktop`).
fn entry_file(apps: &Path, id: &str) -> Option<PathBuf> {
    Some(apps.join(id)).filter(|p| p.is_file()).or_else(|| {
        id.match_indices('-').find_map(|(i, _)| {
            let folder = apps.join(id.get(..i).filter(|f| !f.is_empty())?);
            if folder.is_dir() { entry_file(&folder, &id[i + 1..]) } else { None }
        })
    })
}

/// The `[Desktop Entry]` group of a `.desktop` file; `None` for one that is hidden, not an application, has no
/// command, or whose `TryExec` program is not installed.
pub(crate) fn parse_entry(id: &str, path: &Path, text: &str, lang: &str) -> Option<Entry> {
    let mut in_main = false;
    let mut keys: HashMap<String, String> = HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            keys.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
        }
    }
    let yes = |k: &str| keys.get(k).is_some_and(|v| v == "true");
    if yes("Hidden") || keys.get("Type").is_some_and(|t| t != "Application") {
        return None;
    }
    let exec = keys.get("Exec").filter(|e| !e.is_empty())?.clone();
    if let Some(t) = keys.get("TryExec").filter(|t| !t.is_empty())
        && !(if t.contains('/') { Path::new(t).is_file() } else { crate::on_path(t) })
    {
        return None;
    }
    let name = name_keys(lang).iter().find_map(|k| keys.get(k).filter(|v| !v.is_empty()).cloned())?;
    Some(Entry { id: id.to_string(), path: path.to_path_buf(), name, exec, icon: keys.get("Icon").cloned().unwrap_or_default(), no_display: yes("NoDisplay"), terminal: yes("Terminal"), folder: keys.get("Path").cloned().unwrap_or_default() })
}

/// The keys a program's name is looked for in, best first: "ru_RU.UTF-8" → Name[ru_RU], then Name[ru], then Name.
/// A variant after `@` is kept, in the desktop entry specification's order: "sr_RS.UTF-8@latin" → Name[sr_RS@latin],
/// Name[sr_RS], Name[sr@latin], Name[sr], Name. Without it a desktop in Serbian Latin letters got the Cyrillic names.
pub(crate) fn name_keys(lang: &str) -> Vec<String> {
    let (locale, variant) = lang.split_once('@').unwrap_or((lang, ""));
    let variant = variant.split('.').next().unwrap_or("");
    let code = locale.split('.').next().unwrap_or("");
    let short = code.split('_').next().unwrap_or("");
    let mut codes = Vec::new();
    if !variant.is_empty() && !code.is_empty() {
        codes.push(format!("{code}@{variant}"));
    }
    codes.push(code.to_string());
    if !variant.is_empty() && !short.is_empty() && short != code {
        codes.push(format!("{short}@{variant}"));
    }
    codes.push(short.to_string());
    let mut keys: Vec<String> = codes.iter().filter(|c| !c.is_empty()).map(|c| format!("Name[{c}]")).collect();
    keys.push("Name".to_string());
    keys
}

/// The command lines that open `items` with `entry`: one when its `Exec` takes a list (`%F`, `%U`), else one per item.
/// A command with no field code for files gets them at its end.
/// (The files' names are bytes, not always text: one that is not UTF-8 goes over as it is.)
pub(crate) fn command_lines(entry: &Entry, items: &[PathBuf]) -> Vec<Vec<OsString>> {
    let words = split_exec(&entry.exec);
    let takes_list = words.iter().any(|w| w == "%F" || w == "%U");
    let takes_one = words.iter().any(|w| w.contains("%f") || w.contains("%u"));
    let build = |files: &[PathBuf]| -> Vec<OsString> {
        let mut out = Vec::new();
        let mut placed = false;
        for w in &words {
            match w.as_str() {
                "%F" | "%U" => {
                    out.extend(files.iter().map(|f| f.clone().into_os_string()));
                    placed = true;
                }
                "%i" => {
                    if !entry.icon.is_empty() {
                        out.push("--icon".into());
                        out.push(entry.icon.clone().into());
                    }
                }
                _ => {
                    let mut s = OsString::new();
                    let mut chars = w.chars().peekable();
                    while let Some(c) = chars.next() {
                        if c != '%' {
                            s.push(c.encode_utf8(&mut [0; 4]));
                            continue;
                        }
                        match chars.next() {
                            Some('%') => s.push("%"),
                            Some('f') | Some('u') => {
                                if let Some(f) = files.first() {
                                    s.push(f);
                                }
                                placed = true;
                            }
                            Some('c') => s.push(&entry.name),
                            Some('k') => s.push(&entry.path),
                            // deprecated (%d %D %n %N %v %m) and unknown codes are dropped
                            _ => {}
                        }
                    }
                    if !s.is_empty() || !w.contains('%') {
                        out.push(s);
                    }
                }
            }
        }
        if !placed {
            out.extend(files.iter().map(|f| f.clone().into_os_string()));
        }
        out
    };
    if takes_list || !takes_one || items.len() <= 1 {
        vec![build(items)]
    } else {
        items.iter().map(|i| build(std::slice::from_ref(i))).collect()
    }
}

/// `argv` as a command line that runs it in the user's terminal, whose own part comes first.
fn in_terminal(argv: Vec<OsString>) -> anyhow::Result<Vec<OsString>> {
    Ok(crate::shell::in_terminal(Vec::new())?.into_iter().map(OsString::from).chain(argv).collect())
}

/// An `Exec` value split into words, read as GLib does: first the escapes every value of a desktop file can have (`\\` is a
/// backslash), then those of the command. Quotes hold a word together, and a backslash makes the character after it part of the word,
/// in double quotes only `"`, `` ` ``, `$` and a backslash. Wine writes the space of a Windows path so: `Start\\ Menu`.
pub(crate) fn split_exec(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    let exec = unescaped(exec);
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if quote == Some(c) => quote = None,
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                any = true;
            }
            '\\' if quote.is_none() || (quote == Some('"') && chars.peek().is_some_and(|n| matches!(n, '"' | '`' | '$' | '\\'))) => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && quote.is_none() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A string value of a desktop file with its escapes resolved: `\s`, `\n`, `\t`, `\r` and `\\`. Another one stays as it is written.
fn unescaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        let real = if c != '\\' {
            None
        } else {
            match chars.peek() {
                Some('\\') => Some('\\'),
                Some('s') => Some(' '),
                Some('n') => Some('\n'),
                Some('t') => Some('\t'),
                Some('r') => Some('\r'),
                _ => None,
            }
        };
        out.push(real.unwrap_or(c));
        if real.is_some() {
            chars.next();
        }
    }
    out
}

/// A program's icon as a 32 px BGRA picture: a path, or a theme name looked up in the hicolor theme and in
/// pixmaps. Only PNGs are read (an icon that is only an SVG shows the menu's own program icon).
fn find_icon(icon: &str, data: &[PathBuf]) -> Option<ShellIcon> {
    if icon.is_empty() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if icon.starts_with('/') {
        candidates.push(PathBuf::from(icon));
    } else {
        for size in ["32x32", "48x48", "24x24", "64x64", "128x128", "256x256"] {
            candidates.extend(data.iter().map(|d| d.join(format!("icons/hicolor/{size}/apps/{icon}.png"))));
        }
        candidates.extend(data.iter().map(|d| d.join(format!("pixmaps/{icon}.png"))));
    }
    let path = candidates.into_iter().find(|p| p.extension().is_some_and(|e| e == "png") && p.is_file())?;
    let img = image::open(&path).ok()?.resize(32, 32, image::imageops::FilterType::Triangle).to_rgba8();
    let (width, height) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(ShellIcon { width, height, bgra, monochrome: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-openwith-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entry(exec: &str) -> Entry {
        Entry { id: "t.desktop".into(), path: "/usr/share/applications/t.desktop".into(), name: "Tool".into(), exec: exec.into(), icon: "tool".into(), no_display: false, terminal: false, folder: String::new() }
    }

    fn files(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_program_in_a_folder_inside_a_folder_is_found_by_its_id() {
        let root = scratch("nested");
        let apps = root.join("applications");
        for (file, name) in [("wine/Programs/My-App.desktop", "Deep"), ("my-kit/tool.desktop", "Dashed"), ("a-b.desktop", "Plain")] {
            std::fs::create_dir_all(apps.join(file).parent().unwrap()).unwrap();
            std::fs::write(apps.join(file), format!("[Desktop Entry]\nType=Application\nName={name}\nExec=x %f\n")).unwrap();
        }
        let data = [root.clone()];
        let name = |id: &str| find_entry(id, &data, "").map(|e| e.name);
        assert_eq!(name("wine-Programs-My-App.desktop").as_deref(), Some("Deep"));
        assert_eq!(name("my-kit-tool.desktop").as_deref(), Some("Dashed"));
        assert_eq!(name("a-b.desktop").as_deref(), Some("Plain"));
        assert_eq!(name("wine-Programs-Other.desktop"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exec_words_keep_their_quotes_together() {
        assert_eq!(split_exec(r#"env "A B" tool %f"#), ["env", "A B", "tool", "%f"]);
        assert_eq!(split_exec(r#"sh -c "echo \"hi\" \$HOME""#), ["sh", "-c", r#"echo "hi" $HOME"#]);
        assert_eq!(split_exec(r#"a "" b"#), ["a", "", "b"]);
    }

    #[test]
    fn a_list_code_takes_every_file_in_one_command() {
        let lines = command_lines(&entry("tool --new %F"), &files(&["/a b.txt", "/c.txt"]));
        assert_eq!(lines, [vec!["tool", "--new", "/a b.txt", "/c.txt"]]);
    }

    #[test]
    fn a_single_file_code_starts_one_command_per_file() {
        let lines = command_lines(&entry("tool %u"), &files(&["/a.txt", "/b.txt"]));
        assert_eq!(lines, [vec!["tool", "/a.txt"], vec!["tool", "/b.txt"]]);
    }

    /// An old disk or archive can hold names that are not UTF-8. The program was given another name, one with \u{FFFD} in it, and said
    /// that there is no such file.
    #[test]
    fn a_name_that_is_not_text_reaches_the_program_as_it_is() {
        use std::os::unix::ffi::OsStrExt as _;
        let file = PathBuf::from(std::ffi::OsStr::from_bytes(b"/old/caf\xe9.txt"));
        for exec in ["tool --file %f", "tool --file=%u", "tool --new %F", "tool --new %U", "tool --new"] {
            let line = command_lines(&entry(exec), std::slice::from_ref(&file)).remove(0);
            let last = line.last().unwrap().as_bytes();
            assert!(last.ends_with(b"/old/caf\xe9.txt"), "{exec}: {line:?}");
        }
    }

    #[test]
    fn the_other_codes_are_filled_or_dropped() {
        let lines = command_lines(&entry("tool %i --title=%c %k %d %% %f"), &files(&["/a.txt"]));
        assert_eq!(lines, [vec!["tool", "--icon", "tool", "--title=Tool", "/usr/share/applications/t.desktop", "%", "/a.txt"]]);
    }

    #[test]
    fn a_command_without_a_file_code_gets_the_files_at_its_end() {
        let lines = command_lines(&entry("tool --open"), &files(&["/a.txt", "/b.txt"]));
        assert_eq!(lines, [vec!["tool", "--open", "/a.txt", "/b.txt"]]);
    }

    #[test]
    fn hidden_and_non_applications_are_not_offered_and_the_name_follows_the_language() {
        let p = Path::new("/x.desktop");
        let text = "[Desktop Entry]\nType=Application\nName=Text Editor\nName[ru]=Текстовый редактор\nExec=ed %f\n[Desktop Action new]\nName=New\nExec=other\n";
        let e = parse_entry("x.desktop", p, text, "ru_RU.UTF-8").unwrap();
        assert_eq!((e.name.as_str(), e.exec.as_str()), ("Текстовый редактор", "ed %f"));
        assert_eq!(parse_entry("x.desktop", p, text, "de_DE.UTF-8").unwrap().name, "Text Editor");
        assert!(parse_entry("x.desktop", p, "[Desktop Entry]\nType=Application\nName=A\nExec=a\nHidden=true\n", "").is_none());
        assert!(parse_entry("x.desktop", p, "[Desktop Entry]\nType=Link\nName=A\nURL=http://x\n", "").is_none());
        assert!(parse_entry("x.desktop", p, "[Desktop Entry]\nType=Application\nName=A\nExec=a\nTryExec=/nonexistent/rf-tool\n", "").is_none());
    }

    #[test]
    fn the_default_comes_first_then_the_added_then_the_rest_and_removed_ones_go() {
        let root = scratch("order");
        let (cfg, data) = (root.join("config"), root.join("data"));
        let apps = data.join("applications");
        std::fs::create_dir_all(data.join("mime")).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(data.join("mime/globs2"), "50:text/plain:*.txt\n50:text/x-rust:*.rs\n").unwrap();
        std::fs::write(data.join("mime/subclasses"), "text/x-rust text/plain\n").unwrap();
        for (id, name) in [("ed.desktop", "Editor"), ("view.desktop", "Viewer"), ("ide.desktop", "IDE"), ("gone.desktop", "Gone"), ("pad.desktop", "Pad")] {
            std::fs::write(apps.join(id), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id} %f\n")).unwrap();
        }
        std::fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\ntext/plain=view.desktop;gone.desktop;pad.desktop;\ntext/x-rust=ide.desktop;\n").unwrap();
        std::fs::write(cfg.join("mimeapps.list"), "[Default Applications]\ntext/x-rust=ed.desktop\n[Added Associations]\ntext/plain=pad.desktop;\n[Removed Associations]\ntext/plain=gone.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![cfg], data: vec![data] };
        let names: Vec<String> = apps_for(".RS", &dirs).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Editor", "Pad", "IDE", "Viewer"]);
        assert!(apps_for(".unknown", &dirs).is_empty());
        // (F4's text editor is plain text's first program: here the one the user added)
        assert_eq!(text_editor_in(&dirs).map(|e| e.name).as_deref(), Some("Pad"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_default_app_of_a_path_is_the_first_one_offered_for_its_extension() {
        let root = scratch("default-app");
        let (cfg, data) = (root.join("config"), root.join("data"));
        let apps = data.join("applications");
        std::fs::create_dir_all(data.join("mime")).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(data.join("mime/globs2"), "50:text/plain:*.txt\n").unwrap();
        for (id, name) in [("a.desktop", "Alpha"), ("b.desktop", "Beta")] {
            std::fs::write(apps.join(id), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id} %f\n")).unwrap();
        }
        std::fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\ntext/plain=a.desktop;b.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![cfg.clone()], data: vec![data] };
        assert_eq!(default_app_in(Path::new("/x/note.txt"), &dirs).as_deref(), Some("Alpha"));
        std::fs::write(cfg.join("mimeapps.list"), "[Default Applications]\ntext/plain=b.desktop\n").unwrap();
        assert_eq!(default_app_in(Path::new("/x/NOTE.TXT"), &dirs).as_deref(), Some("Beta"));
        assert_eq!(default_app_in(Path::new("/x/noext"), &dirs), None);
        assert_eq!(default_app_in(Path::new("/x/file.unknown"), &dirs), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_default_is_set_in_its_section_and_the_rest_of_the_list_stays() {
        let old = "[Added Associations]\ntext/plain=code.desktop;\n\n[Default Applications]\n# mine\nvideo/mp4=mpv.desktop\ntext/plain=code.desktop;\n\n[Removed Associations]\ntext/plain=pad.desktop;gone.desktop;\n";
        let new = with_default(old, "text/plain", "pad.desktop");
        assert_eq!(
            new,
            "[Added Associations]\ntext/plain=code.desktop;pad.desktop;\n\n[Default Applications]\n# mine\nvideo/mp4=mpv.desktop\ntext/plain=pad.desktop;\n\n[Removed Associations]\ntext/plain=gone.desktop;\n"
        );
        // (the same choice again changes nothing)
        assert_eq!(with_default(&new, "text/plain", "pad.desktop"), new);
    }

    #[test]
    fn a_default_is_added_to_a_list_that_has_none_for_the_type_or_no_sections_at_all() {
        let new = with_default("[Default Applications]\nvideo/mp4=mpv.desktop\n\n[Added Associations]\n", "image/png", "viewer.desktop");
        assert_eq!(new, "[Default Applications]\nvideo/mp4=mpv.desktop\nimage/png=viewer.desktop;\n\n[Added Associations]\nimage/png=viewer.desktop;\n");
        assert_eq!(with_default("", "image/png", "v.desktop"), "[Default Applications]\nimage/png=v.desktop;\n\n[Added Associations]\nimage/png=v.desktop;\n");
    }

    /// Wine's entries: the backslashes of the path twice over, and one before each space of it.
    #[test]
    fn the_path_of_a_wine_program_is_one_word() {
        let exec = r#"env WINEPREFIX="/home/u/.wine" wine C:\\\\ProgramData\\\\Start\\ Menu\\\\Notepad++.lnk"#;
        assert_eq!(split_exec(exec), ["env", "WINEPREFIX=/home/u/.wine", "wine", r"C:\ProgramData\Start Menu\Notepad++.lnk"]);
        assert_eq!(split_exec(r#"sh -c "echo \\$HOME \\"a\\" 'b'" 'x "y" z'"#), ["sh", "-c", r#"echo $HOME "a" 'b'"#, r#"x "y" z"#]);
        assert_eq!(split_exec(r#"a "" b"#), ["a", "", "b"]);
    }

    #[test]
    fn an_empty_language_variable_is_passed_over() {
        let of = |vars: &[(&str, &str)]| language(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()));
        assert_eq!(of(&[("LC_ALL", ""), ("LANG", "tr_TR.UTF-8")]), "tr_TR.UTF-8");
        assert_eq!(of(&[("LC_MESSAGES", "de_DE.UTF-8"), ("LANG", "tr_TR.UTF-8")]), "de_DE.UTF-8");
        assert_eq!(of(&[]), "");
    }

    #[test]
    fn a_language_with_a_script_or_variant_shows_the_name_written_for_it() {
        let p = Path::new("/x.desktop");
        let text = "[Desktop Entry]\nType=Application\nName=Files\nName[sr]=Датотеке\nName[sr@latin]=Datoteke\nName[ca]=Fitxers\nName[ca@valencia]=Fitxers (valencià)\nExec=files %U\n";
        let name = |lang: &str| parse_entry("x.desktop", p, text, lang).unwrap().name;
        assert_eq!(name("sr_RS.UTF-8@latin"), "Datoteke", "Serbian in Latin letters is not shown in Cyrillic");
        assert_eq!(name("sr_RS@latin"), "Datoteke");
        assert_eq!(name("sr@latin"), "Datoteke");
        assert_eq!(name("ca_ES.UTF-8@valencia"), "Fitxers (valencià)");
        assert_eq!(name("sr_RS.UTF-8"), "Датотеке", "without the variant the plain language's name stays");
        assert_eq!(name("ca_ES.UTF-8@euro"), "Fitxers", "a variant the file has no name for falls back to the language");
        assert_eq!(name("en_US.UTF-8@latin"), "Files");
        assert_eq!(name_keys("sr_RS.UTF-8@latin"), ["Name[sr_RS@latin]", "Name[sr_RS]", "Name[sr@latin]", "Name[sr]", "Name"]);
        assert_eq!(name_keys("tr_TR.UTF-8"), ["Name[tr_TR]", "Name[tr]", "Name"]);
        assert_eq!(name_keys(""), ["Name"]);
        assert_eq!(name_keys("@latin"), ["Name"], "a variant without a language names nothing");
    }

    #[test]
    fn a_chosen_program_becomes_the_first_one_offered() {
        let root = scratch("set-default");
        let (cfg, data) = (root.join("config"), root.join("data"));
        let apps = data.join("applications");
        std::fs::create_dir_all(data.join("mime")).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(data.join("mime/globs2"), "50:text/plain:*.txt\n").unwrap();
        for (id, name) in [("a.desktop", "Alpha"), ("b.desktop", "Beta")] {
            std::fs::write(apps.join(id), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id} %f\n")).unwrap();
        }
        std::fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\ntext/plain=a.desktop;b.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![cfg.clone()], data: vec![data] };
        assert_eq!(default_app_in(Path::new("/x/n.txt"), &dirs).as_deref(), Some("Alpha"));
        // (the config folder does not exist yet: it is made)
        set_default_in("txt", "b.desktop", &dirs).unwrap();
        assert_eq!(default_app_in(Path::new("/x/n.txt"), &dirs).as_deref(), Some("Beta"));
        set_default_in(".txt", "a.desktop", &dirs).unwrap();
        assert_eq!(default_app_in(Path::new("/x/n.txt"), &dirs).as_deref(), Some("Alpha"));
        assert!(set_default_in("nosuchtype", "a.desktop", &dirs).is_err());
        assert!(std::fs::read_dir(&cfg).unwrap().all(|e| e.unwrap().file_name() == "mimeapps.list"), "no scratch file is left");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_heaviest_glob_names_the_type_and_case_counts_only_when_asked() {
        let root = scratch("glob");
        std::fs::create_dir_all(root.join("mime")).unwrap();
        std::fs::write(root.join("mime/globs2"), "#comment\n40:text/x-generic:*.c\n50:text/x-csrc:*.c\n50:text/x-c++src:*.C:cs\n").unwrap();
        assert_eq!(mime_of("c", std::slice::from_ref(&root)).as_deref(), Some("text/x-csrc"));
        assert_eq!(mime_of("C", std::slice::from_ref(&root)).as_deref(), Some("text/x-c++src"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_changed_globs2_is_read_again() {
        let root = scratch("glob-change");
        std::fs::create_dir_all(root.join("mime")).unwrap();
        std::fs::write(root.join("mime/globs2"), "50:text/plain:*.txt\n").unwrap();
        assert_eq!(mime_of("txt", std::slice::from_ref(&root)).as_deref(), Some("text/plain"));
        std::fs::write(root.join("mime/globs2"), "50:text/x-changed-longer:*.txt\n").unwrap();
        assert_eq!(mime_of("txt", std::slice::from_ref(&root)).as_deref(), Some("text/x-changed-longer"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The case of the extension reaches the glob lookup: a `.C` file is offered the C++ programs, not the C ones
    /// (the lookup knew, but the extension was lower-cased on the way to it). Files whose extensions differ only
    /// in case are still one selection.
    #[test]
    fn a_case_sensitive_extension_keeps_its_case_on_the_way_to_the_programs() {
        let root = scratch("case-ext");
        let data = root.join("data");
        let apps = data.join("applications");
        std::fs::create_dir_all(data.join("mime")).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(data.join("mime/globs2"), "50:text/x-csrc:*.c\n50:text/x-c++src:*.C:cs\n").unwrap();
        for (id, name) in [("c.desktop", "C Tool"), ("cpp.desktop", "C++ Tool")] {
            std::fs::write(apps.join(id), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id} %f\n")).unwrap();
        }
        std::fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\ntext/x-csrc=c.desktop;\ntext/x-c++src=cpp.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![], data: vec![data] };
        let offered = |file: &str| {
            let ext = ext_for_items(&files(&[file])).unwrap();
            apps_for(&ext, &dirs).into_iter().map(|e| e.name).collect::<Vec<_>>()
        };
        assert_eq!(offered("/x/main.C"), ["C++ Tool"]);
        assert_eq!(offered("/x/main.c"), ["C Tool"]);
        assert_eq!(ext_for_items(&files(&["/x/a.JPG", "/x/b.jpg"])).as_deref(), Some(".JPG"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_without_an_extension_get_programs_by_name_then_by_content() {
        let root = scratch("no-ext");
        std::fs::create_dir_all(root.join("mime")).unwrap();
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(root.join("mime/globs2"), "50:text/x-makefile:makefile\n10:text/x-readme:readme*\n50:application/x-shared:lib[0-9]\n50:text/plain:*.txt\n").unwrap();
        let mut magic = b"MIME-Magic\0\n[60:application/x-two]\n>0=\0\x02AB\n1>4=\0\x01C\n[50:application/pdf]\n>0=\0\x04%PDF+8\n".to_vec();
        // (a number in the machine's own byte order, with a mask)
        magic.extend(b"[40:application/x-word]\n>0=\0\x02\x12\x34&\xff\xff~2\n");
        std::fs::write(root.join("mime/magic"), magic).unwrap();
        for (id, mime) in [("editor", "text/plain"), ("reader", "application/pdf")] {
            std::fs::write(root.join(format!("applications/{id}.desktop")), format!("[Desktop Entry]\nType=Application\nName={id}\nExec={id} %f\nMimeType={mime};\n")).unwrap();
        }
        std::fs::write(root.join("applications/mimeinfo.cache"), "[MIME Cache]\ntext/plain=editor.desktop;\napplication/pdf=reader.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![], data: vec![root.clone()] };
        let word = 0x1234u16.to_ne_bytes();
        let file = |name: &str, bytes: &[u8]| {
            std::fs::write(root.join(name), bytes).unwrap();
            root.join(name)
        };
        let kind = |p: PathBuf| items_type(&[p], &dirs.data);
        assert_eq!(kind(file("Makefile", b"%PDF")).as_deref(), Some("text/x-makefile"), "the name goes first");
        assert_eq!(kind(file("README", b"hello")).as_deref(), Some("text/x-readme"));
        assert_eq!(kind(file("lib7", b"hello")).as_deref(), Some("application/x-shared"));
        assert_eq!(kind(file("LICENSE", "Größe\n".as_bytes())).as_deref(), Some("text/plain"));
        assert_eq!(kind(file(".profile", b"")).as_deref(), Some("text/plain"));
        assert_eq!(kind(file("scan", b"\n\n%PDF-1.7")).as_deref(), Some("application/pdf"));
        assert_eq!(kind(file("both", b"AB__C")).as_deref(), Some("application/x-two"));
        assert_eq!(kind(file("half", b"AB__D")).as_deref(), Some("text/plain"), "a rule below has to fit too");
        assert_eq!(kind(file("number", &word)).as_deref(), Some("application/x-word"));
        assert_eq!(kind(file("data", b"a\0b")).as_deref(), Some("application/octet-stream"));
        assert_eq!(kind(root.join("mime")), None, "a folder has no programs");
        assert_eq!(kind(root.join("gone")), None);

        let names = |e: &str| apps_for(e, &dirs).into_iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(names("text/x-readme"), ["editor"]);
        assert_eq!(names("application/pdf"), ["reader"]);
        assert_eq!(items_type(&[root.join("LICENSE"), root.join(".profile")], &dirs.data).as_deref(), Some("text/plain"));
        assert_eq!(items_type(&[root.join("LICENSE"), root.join("scan")], &dirs.data), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_program_for_the_terminal_is_known_as_one() {
        let text = |last: &str| format!("[Desktop Entry]\nType=Application\nName=Vim\nExec=vim %F\n{last}\n");
        assert!(parse_entry("vim.desktop", Path::new("/v"), &text("Terminal=true"), "").unwrap().terminal);
        assert!(!parse_entry("vim.desktop", Path::new("/v"), &text("Terminal=false"), "").unwrap().terminal);
    }

    #[test]
    fn another_app_is_any_listed_program_that_opens_files_but_the_offered_ones() {
        let root = scratch("others");
        let apps = root.join("applications");
        std::fs::create_dir_all(apps.join("sub")).unwrap();
        let w = |p: &str, body: &str| std::fs::write(apps.join(p), format!("[Desktop Entry]\nType=Application\n{body}\n")).unwrap();
        w("ed.desktop", "Name=Editor\nExec=ed %f");
        w("paint.desktop", "Name=paint\nExec=paint %U");
        w("sub/viewer.desktop", "Name=Viewer\nExec=viewer %F");
        w("clock.desktop", "Name=Clock\nExec=clock");
        w("helper.desktop", "Name=Helper\nExec=helper %f\nNoDisplay=true");
        let dirs = Dirs { config: vec![], data: vec![root.clone()] };
        let all = all_apps(&dirs);
        assert!(all.iter().any(|e| e.id == "sub-viewer.desktop"), "a program in a subfolder has the folder in its id");
        let names: Vec<String> = others(&["ed.desktop".to_string()], all).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["paint", "Viewer"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Issue 3725: two versions of a program share one display name and differ by their desktop
    /// id, so both stay in "Open with" and in "Choose another app".
    #[test]
    fn two_programs_with_one_name_are_told_apart_by_their_id() {
        let root = scratch("same-name");
        let apps = root.join("applications");
        std::fs::create_dir_all(root.join("mime")).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(root.join("mime/globs2"), "50:application/x-touchdesigner:*.toe\n").unwrap();
        for (id, exec) in [("touch-2023.desktop", "touch2023"), ("touch-2024.desktop", "touch2024")] {
            let body = format!("[Desktop Entry]\nType=Application\nName=TouchDesigner\nExec={exec} %f\n");
            std::fs::write(apps.join(id), body).unwrap();
        }
        std::fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\napplication/x-touchdesigner=touch-2023.desktop;touch-2024.desktop;\n").unwrap();
        let dirs = Dirs { config: vec![], data: vec![root.clone()] };
        let offered: Vec<String> = apps_for(".toe", &dirs).into_iter().map(|e| e.id).collect();
        assert_eq!(offered, ["touch-2023.desktop", "touch-2024.desktop"]);
        // the offered one is left out of "Choose another app" by its id, and the other stays even
        // though its name is the same
        let rest: Vec<String> = others(&["touch-2023.desktop".to_string()], all_apps(&dirs)).into_iter().map(|e| e.id).collect();
        assert_eq!(rest, ["touch-2024.desktop"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_program_starts_in_the_folder_its_entry_names() {
        let root = scratch("folder");
        let (own, file) = (root.join("game"), root.join("files/map.bsp"));
        std::fs::create_dir_all(&own).unwrap();
        let text = |folder: &Path| format!("[Desktop Entry]\nType=Application\nName=Game\nExec=game %f\nPath={}\n", folder.display());
        let start = |text: &str| parse_entry("game.desktop", Path::new("game.desktop"), text, "").unwrap().start_in(&file);
        assert_eq!(start(&text(&own)), Some(own.clone()));
        // a folder that is gone, or none: the file's own, as before
        assert_eq!(start(&text(&root.join("gone"))), Some(root.join("files")));
        assert_eq!(start("[Desktop Entry]\nType=Application\nName=Game\nExec=game %f\n"), Some(root.join("files")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_program_starts_with_the_file() {
        let root = scratch("invoke");
        let out = root.join("out.txt");
        let script = root.join("tool.sh");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", out.display())).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = Entry { exec: format!("{} --x %f", script.display()), ..entry("") };
        let file = root.join("a b.txt");
        for argv in command_lines(&e, std::slice::from_ref(&file)) {
            let (p, a) = argv.split_first().unwrap();
            crate::shell::spawn_detached(Path::new(p), a, None).unwrap();
        }
        for _ in 0..250 {
            if std::fs::read_to_string(&out).is_ok_and(|s| s.lines().count() == 2) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("--x\n{}\n", file.display()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mime_aliases_share_handlers_respect_priority_and_update_together() {
        let root = scratch("aliases");
        let (cfg_user, cfg_sys) = (root.join("cfg-user"), root.join("cfg-sys"));
        let (data_hi, data_lo) = (root.join("data-hi"), root.join("data-lo"));
        for d in [&cfg_user, &cfg_sys, &data_hi.join("applications"), &data_lo.join("applications"), &data_lo.join("mime")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(data_lo.join("mime/globs2"), "50:video/matroska:*.mkv\n").unwrap();
        std::fs::write(data_lo.join("mime/aliases"), "video/x-matroska video/matroska\n").unwrap();
        std::fs::write(data_lo.join("mime/subclasses"), "video/matroska application/x-matroska\n").unwrap();
        for (id, name) in [("kdenlive.desktop", "Kdenlive"), ("mpv.desktop", "mpv"), ("vlc.desktop", "VLC")] {
            std::fs::write(data_lo.join("applications").join(id), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id} %f\n")).unwrap();
        }
        std::fs::write(data_hi.join("applications/mimeinfo.cache"), "[MIME Cache]\nvideo/x-matroska=kdenlive.desktop;\n").unwrap();
        std::fs::write(
            data_lo.join("applications/mimeinfo.cache"),
            "[MIME Cache]\nvideo/x-matroska=mpv.desktop;vlc.desktop;\napplication/x-matroska=mpv.desktop;\n",
        )
        .unwrap();
        // Without a user default, the higher-priority cache's alias handler comes first (not the subclass's).
        let dirs = Dirs { config: vec![cfg_user.clone(), cfg_sys.clone()], data: vec![data_hi, data_lo] };
        let names = |d: &Dirs| apps_for(".mkv", d).into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(&dirs), ["Kdenlive", "mpv", "VLC"]);
        // A higher-priority user entry under the alias beats a lower-priority system entry under the canonical name,
        // and a removal under the alias hides that program too.
        std::fs::write(cfg_sys.join("mimeapps.list"), "[Default Applications]\nvideo/matroska=vlc.desktop;\n").unwrap();
        std::fs::write(
            cfg_user.join("mimeapps.list"),
            "[Default Applications]\nvideo/x-matroska=kdenlive.desktop;\n[Removed Associations]\nvideo/x-matroska=mpv.desktop;\n",
        )
        .unwrap();
        assert_eq!(names(&dirs), ["Kdenlive", "VLC"]);
        // Choosing mpv updates both the canonical type and its alias so xdg-mime / xdg-open querying video/x-matroska see it too.
        set_default_in("mkv", "mpv.desktop", &dirs).unwrap();
        let written = std::fs::read_to_string(cfg_user.join("mimeapps.list")).unwrap();
        assert!(written.contains("video/matroska=mpv.desktop;"), "{written}");
        assert!(written.contains("video/x-matroska=mpv.desktop;"), "{written}");
        assert_eq!(default_app_in(Path::new("/x/clip.mkv"), &dirs).as_deref(), Some("mpv"));
        assert_eq!(names(&dirs), ["mpv", "VLC", "Kdenlive"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cyclic_and_chained_mime_aliases_resolve_deterministically() {
        let root = scratch("alias-cycles");
        std::fs::create_dir_all(root.join("mime")).unwrap();
        std::fs::write(
            root.join("mime/aliases"),
            "# real shared-mime-info cycle + chain\napplication/pkcs12 application/x-pkcs12\napplication/x-pkcs12 application/pkcs12\na/one a/two\na/two a/three\n",
        )
        .unwrap();
        let aliases = Aliases::read(std::slice::from_ref(&root));
        assert_eq!(aliases.canonical("application/pkcs12"), "application/pkcs12");
        assert_eq!(aliases.canonical("application/x-pkcs12"), "application/pkcs12");
        assert_eq!(aliases.names("application/pkcs12"), ["application/pkcs12", "application/x-pkcs12"]);
        assert_eq!(aliases.names("application/x-pkcs12"), ["application/pkcs12", "application/x-pkcs12"]);
        assert_eq!(aliases.canonical("a/one"), "a/three");
        assert_eq!(aliases.names("a/one"), ["a/three", "a/one", "a/two"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
