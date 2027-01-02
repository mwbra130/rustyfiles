//! Editing archives: [`add`] files / folders under an inner directory and [`delete`] entries.
//!
//! Every edit rewrites the archive into a temporary file next to it and atomically renames that
//! over the original on success. Errors and cancellation remove the `.part` file and leave the
//! original untouched.
//!
//! * zip: untouched entries are raw-copied (no recompression, encrypted entries stay as they
//!   are, no password needed); new entries are deflated, AES-256 encrypted when the archive
//!   already holds encrypted entries, which takes the archive's password.
//! * 7z: untouched blocks are copied as they are encoded (solid ones stay solid); a solid block
//!   that loses entries to a delete is encoded again with LZMA2, new entries too. An encrypted
//!   archive stays encrypted with the same password.
//! * tar, tar.gz, tar.zst, tar.xz: streamed through and re-compressed with the same codec.
//!
//! The password in [`Options`] is only used to *read* encrypted content and to keep an already
//! protected archive protected; an unprotected archive is never encrypted by an edit.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use anyhow::{Context, Result, bail};

use super::{
    Cancelled, CompressCtx, Item, Kind, Options, PasswordError, Progress, collect, kind_of, names,
    open_7z_archive, open_source, open_stream, sanitize, split_name, sz_content_methods, sz_content_methods_mt,
    sz_is_encrypted, sz_password, sz_put, tar_put, volume, zip_put, zstd_level, CHUNK,
};
use volume::ReadSeek;

/// What an edit did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EditStats {
    /// Files added.
    pub added_files: u64,
    /// Folders added (including the ones inside added folders).
    pub added_dirs: u64,
    /// Added items that were auto-renamed (`name (2).ext`) because the name existed: top-level ones, and in a folder that went
    /// into one that is there, a file whose name a folder has or the other way round.
    pub renamed: u64,
    /// Archive entries removed (a deleted folder counts all of its entries).
    pub removed: u64,
    /// Size of the archive after the edit.
    pub archive_bytes: u64,
}

/// Whether [`add`] / [`delete`] can modify this archive: zip, 7z, tar, tar.gz, tar.zst, tar.xz
/// (not RAR, ISO, single-file gz / xz / zst, or split volumes).
pub fn is_editable(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if volume::split_number(&name).is_some() {
        return false;
    }
    matches!(super::named_kind(path), Some(Kind::Zip | Kind::SevenZ | Kind::Tar | Kind::TarGz | Kind::TarZst | Kind::TarXz | Kind::TarBz2))
}

/// Canonical form of an inner path: `/` separated, no empty / `.` components, no edge slashes.
/// A name already in that form (nearly every stored name) is borrowed, not rebuilt.
fn norm(name: &str) -> Cow<'_, str> {
    let bytes = name.as_bytes();
    let mut start = 0;
    for i in 0..=bytes.len() {
        if i == bytes.len() || bytes[i] == b'/' {
            let comp = &bytes[start..i];
            if (comp.is_empty() && !name.is_empty()) || comp == b"." {
                break;
            }
            start = i + 1;
            if i == bytes.len() {
                return Cow::Borrowed(name);
            }
        } else if bytes[i] == b'\\' {
            break;
        }
    }
    Cow::Owned(name.replace('\\', "/").split('/').filter(|c| !c.is_empty() && *c != ".").collect::<Vec<_>>().join("/"))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Adds files / folders from disk under `inner_dir` (`/` separated path inside the archive,
/// `""` = root). A top-level name that already exists inside `inner_dir` becomes `name (2).ext`
/// (folders: `name (2)`); the archive itself is never added to itself. Symlinks / junctions are
/// treated like in [`crate::compress`]. See the module docs for the per-format behaviour.
pub fn add(
    archive: &Path,
    sources: &[PathBuf],
    inner_dir: &str,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    add_with(archive, sources, inner_dir, opts, &|_| crate::Taken::KeepBoth, progress, cancelled)
}

// The question and the rewrite must pick the same member. An archive can hold Readme.txt and README.txt
// (#5103): prefer the exact name, and never remove both for one Replace. The parent is the folder being browsed.
#[derive(Default)]
struct AddTargets {
    exact: HashMap<String, crate::ArchiveEntry>,
    folded: HashMap<String, String>,
    /// Everything below those names: the path as stored, and whether it is a folder.
    below: Vec<(String, bool)>,
}

/// What the folders an added folder goes into hold already, by the path of each.
#[derive(Default)]
struct There {
    /// Whether it is a folder (one with no entry of its own too).
    dir: HashMap<String, bool>,
    /// The stored path by its folder's path and its own name in lower case.
    folded: HashMap<String, String>,
}

impl There {
    fn of(targets: &AddTargets) -> There {
        let mut there = There::default();
        for (path, is_dir) in &targets.below {
            there.put(path, *is_dir);
            let mut up = path.as_str();
            while let Some((dir, _)) = up.rsplit_once('/') {
                if there.dir.insert(dir.to_string(), true) == Some(true) {
                    break;
                }
                there.fold(dir);
                up = dir;
            }
        }
        there
    }

    fn put(&mut self, path: &str, is_dir: bool) {
        *self.dir.entry(path.to_string()).or_default() |= is_dir;
        self.fold(path);
    }

    fn fold(&mut self, path: &str) {
        self.folded.entry(folded_name(path)).or_insert_with(|| path.to_string());
    }

    /// What `path` would meet: the exact name first, then one that differs only in case (as [`AddTargets::get`]).
    fn get(&self, path: &str) -> Option<(&str, bool)> {
        let (path, is_dir) = self.dir.get_key_value(path).or_else(|| self.dir.get_key_value(self.folded.get(&folded_name(path))?))?;
        Some((path, *is_dir))
    }
}

/// `path` with its last name in lower case.
fn folded_name(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, name)) => format!("{dir}/{}", name.to_lowercase()),
        None => path.to_lowercase(),
    }
}

impl AddTargets {
    fn get(&self, top: &str) -> Option<&crate::ArchiveEntry> {
        self.exact.get(top).or_else(|| self.exact.get(self.folded.get(&top.to_lowercase())?))
    }
}

fn add_targets(archive: &Path, inner: &str, opts: &Options) -> Result<AddTargets> {
    let prefix = join(inner, "");
    let mut targets = AddTargets::default();
    for mut e in super::list_with(archive, opts)? {
        let n = norm(&e.path);
        let Some(rel) = n.strip_prefix(&prefix).filter(|r| !r.is_empty()) else { continue };
        let top = rel.split('/').next().unwrap();
        targets.folded.entry(top.to_lowercase()).or_insert_with(|| top.to_string());
        if rel == top {
            let top = top.to_string();
            e.path = join(inner, &top);
            targets.exact.insert(top, e);
        } else {
            targets.exact.entry(top.to_string()).or_insert_with(|| crate::ArchiveEntry {
                path: join(inner, top), size: 0, packed: 0, is_dir: true, modified_ms: 0, encrypted: false, is_link: false,
            });
            targets.below.push((n.into_owned(), e.is_dir));
        }
    }
    Ok(targets)
}

/// What is already in `inner_dir` of the archive under the top-level names that adding `sources` there would use: per source whose
/// name is taken (case ignored), its name as added, and the entry that is there (an implied folder, with no entry of its own, is a
/// folder of size 0 and no date). For asking the user before [`add_with`].
pub fn add_clashes(archive: &Path, sources: &[PathBuf], inner_dir: &str, opts: &Options) -> Result<Vec<(String, crate::ArchiveEntry)>> {
    let targets = add_targets(archive, &norm(inner_dir), opts)?;
    let mut out = Vec::new();
    for src in sources {
        let Some(top) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if let Some(e) = targets.get(&top) {
            out.push((top, e.clone()));
        }
    }
    Ok(out)
}

/// [`add`], with `taken` saying what becomes of an added item whose top-level name is already in `inner_dir` (given that name as
/// added): [`crate::Taken::Replace`] takes the old entry out, [`crate::Taken::Skip`] leaves the item out, [`crate::Taken::As`] adds
/// it under that name, [`crate::Taken::KeepBoth`] numbers it as [`add`] does. A folder that replaces a folder goes into it, as on a
/// disk: its files take the place of those of the same path, and what else the old one holds stays. A file never replaces a folder, or a
/// folder a file: both stay. (It took all of the old one out, and an archive has no Recycle Bin and no Undo.)
///
/// WHY (Discord thread 1584951157380485440): a file pasted into a .zip over one of the same name always came in as "name (2)", with
/// no way to replace the one inside, as Explorer's ZIP folder and a plain folder ask.
pub fn add_with(
    archive: &Path,
    sources: &[PathBuf],
    inner_dir: &str,
    opts: &Options,
    taken_as: &dyn Fn(&str) -> crate::Taken,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    ensure_editable(archive)?;
    let _editing = Editing::wait(archive, cancelled)?;
    add_waited(archive, sources, None, inner_dir, opts, taken_as, progress, cancelled)
}

/// A file in an archive, as a copy of it was taken out: its place, and what tells this version of it from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// `/` separated, as stored.
    path: String,
    size: u64,
    modified_ms: i64,
}

impl Member {
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// The one file at `inner` (letter case ignored, as everywhere here). `None` when nothing is there, when it is no plain file, and
/// when the name is not its alone (two members of one name, "a.txt" beside "A.TXT", a file and a folder): a save back must be
/// unambiguous.
fn member_among(entries: &[crate::ArchiveEntry], inner: &str) -> Option<Member> {
    let at = norm(inner).to_lowercase();
    let below = format!("{at}/");
    let mut found = None;
    for e in entries {
        let stored = norm(&e.path);
        let n = stored.to_lowercase();
        if n.starts_with(&below) {
            return None;
        }
        if n == at {
            if found.is_some() || e.is_dir || e.is_link {
                return None;
            }
            found = Some(Member { path: stored.into_owned(), size: e.size, modified_ms: e.modified_ms });
        }
    }
    found
}

/// [`Member`] of the file `inner` of `archive`, for [`put_back`].
pub fn member(archive: &Path, inner: &str, opts: &Options) -> Result<Option<Member>> {
    Ok(member_among(&super::list_with(archive, opts)?, inner))
}

/// The archive no longer holds the file a copy was taken from (see [`put_back`]). Nothing was written.
#[derive(Debug)]
pub struct MemberChanged;

impl std::fmt::Display for MemberChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the member is no longer the one the copy was taken from")
    }
}
impl std::error::Error for MemberChanged {}

/// Puts the changed `copy` of a member in its place. `was` is the member as it was taken out: when the archive holds another one
/// there by now (another archive put at the same path, the member replaced or gone, a second one of its name) nothing is written and
/// the error is [`MemberChanged`]. After a success `was` is the member just written, for the next save.
pub fn put_back(
    archive: &Path,
    copy: &Path,
    was: &std::sync::Mutex<Member>,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    ensure_editable(archive)?;
    // (looked at while no other edit of ours runs: the edit before this one may be the last save of the same copy)
    let _editing = Editing::wait(archive, cancelled)?;
    let mut was = was.lock().unwrap_or_else(|e| e.into_inner());
    if member_among(&super::list_with(archive, opts)?, &was.path).as_ref() != Some(&*was) {
        return Err(MemberChanged.into());
    }
    // (by the member's own name: the copy of one Windows cannot name has another)
    let (dir, name) = was.path.rsplit_once('/').unwrap_or(("", &was.path));
    let stats = add_waited(archive, &[copy.to_path_buf()], Some(name), dir, opts, &|_| crate::Taken::Replace, progress, cancelled)?;
    if let Some(now) = super::list_with(archive, opts).ok().and_then(|entries| member_among(&entries, &was.path)) {
        *was = now;
    }
    Ok(stats)
}

/// [`add_with`], with the archive already waited for. `name`: what a single file among `sources` is called in the archive.
#[allow(clippy::too_many_arguments)]
fn add_waited(
    archive: &Path,
    sources: &[PathBuf],
    name: Option<&str>,
    inner_dir: &str,
    opts: &Options,
    taken_as: &dyn Fn(&str) -> crate::Taken,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    if sources.is_empty() {
        bail!(crate::tr::tr("Eklenecek öğe yok"));
    }
    let inner = norm(inner_dir);
    if !inner.is_empty() {
        sanitize(&inner)?;
    }
    let part = crate::part_path(archive);
    let mut items = collect(sources, &[archive.to_path_buf(), part])?;
    if let (Some(name), [it]) = (name, &mut items[..]) {
        it.name = name.to_string();
    }

    let targets = add_targets(archive, &inner, opts)?;
    let mut taken: HashSet<String> = targets.folded.keys().cloned().collect();

    // Resolve top-level collisions, then move everything under `inner`.
    // (a map, not a list to scan: adding many top-level items looked each one up in all the ones before it)
    let mut tops: HashMap<String, String> = HashMap::new(); // old top -> new top
    let mut renamed = 0u64;
    let mut replaced_files: HashSet<String> = HashSet::new();
    let mut skipped: HashSet<String> = HashSet::new();
    // the added folders that go into one that is there: where each of their folders goes
    let mut merged: HashMap<String, String> = HashMap::new();
    for it in &items {
        let top = it.name.split('/').next().unwrap_or("");
        if tops.contains_key(top) || skipped.contains(top) {
            continue;
        }
        let top = top.to_string();
        let is_dir = it.is_dir && !it.name.contains('/');
        let mut new = top.clone();
        if let Some(target) = targets.get(&top) {
            match taken_as(&top) {
                crate::Taken::Skip => {
                    skipped.insert(top);
                    continue;
                }
                crate::Taken::Replace if is_dir && target.is_dir => {
                    merged.insert(top.clone(), target.path.clone());
                    tops.insert(top, new);
                    continue;
                }
                // (a file where a folder is, or the other way round: both stay, as on a disk)
                crate::Taken::Replace if is_dir != target.is_dir => {}
                crate::Taken::Replace => {
                    replaced_files.insert(target.path.clone());
                    tops.insert(top, new);
                    continue;
                }
                crate::Taken::As(name) if !name.is_empty() && valid_name(&name).is_ok() => new = name,
                _ => {}
            }
        }
        let base = new.clone();
        let mut n = 2;
        while taken.contains(&new.to_lowercase()) {
            let (stem, ext) = if is_dir { (base.as_str(), "") } else { split_name(&base) };
            new = format!("{stem} ({n}){ext}");
            n += 1;
        }
        if new != top {
            renamed += 1;
        }
        taken.insert(new.to_lowercase());
        tops.insert(top, new);
    }
    items.retain(|it| !skipped.contains(it.name.split('/').next().unwrap_or("")));
    if items.is_empty() {
        return Ok(EditStats::default());
    }
    let mut there = if merged.is_empty() { There::default() } else { There::of(&targets) };
    // the names that come in: a number is free only when none of them has it either, before or after this one
    let coming: HashSet<String> = if merged.is_empty() { HashSet::new() } else { items.iter().map(|it| folded_name(&it.name)).collect() };
    items.retain_mut(|it| {
        if merged.contains_key(&it.name) {
            return false; // the folder that is there stays
        }
        // (a folder comes before what is in it)
        if let Some((dir, name)) = it.name.rsplit_once('/')
            && let Some(at) = merged.get(dir)
        {
            let mut new = join(at, name);
            match there.get(&new).map(|(path, is_dir)| (path.to_string(), is_dir)) {
                Some((path, true)) if it.is_dir => {
                    merged.insert(it.name.clone(), path);
                    return false;
                }
                Some((path, false)) if !it.is_dir => {
                    replaced_files.insert(path);
                }
                // a file where a folder is, or the other way round: both stay, as on a disk
                Some(_) => {
                    let (stem, ext) = if it.is_dir { (name, "") } else { split_name(name) };
                    let free = |name: &String| there.get(&join(at, name)).is_none() && !coming.contains(&folded_name(&format!("{dir}/{name}")));
                    new = join(at, &(2..).map(|n| format!("{stem} ({n}){ext}")).find(free).expect("a free number"));
                    there.put(&new, it.is_dir);
                    renamed += 1;
                }
                None => {}
            }
            if it.is_dir {
                merged.insert(it.name.clone(), new.clone());
            }
            it.name = new;
            return true;
        }
        let (top, rest) = match it.name.split_once('/') {
            Some((t, r)) => (t, Some(r)),
            None => (it.name.as_str(), None),
        };
        let new = tops.get(top).expect("top registered above");
        it.name = match (inner.is_empty(), rest) {
            (true, Some(rest)) => format!("{new}/{rest}"),
            (true, None) => new.clone(),
            (false, Some(rest)) => format!("{inner}/{new}/{rest}"),
            (false, None) => format!("{inner}/{new}"),
        };
        true
    });
    if items.is_empty() {
        return Ok(EditStats::default());
    }

    let added_files = items.iter().filter(|i| !i.is_dir).count() as u64;
    let added_dirs = items.iter().filter(|i| i.is_dir).count() as u64;
    // A ZIP can hold "Photos", "Photos/" and "Photos/one.jpg". Replacing the file must leave the other two alone.
    let removed = |name: &str, is_dir: bool| Ok(!is_dir && replaced_files.contains(&*norm(name)));
    let info = rewrite(archive, opts, &removed, &|_| None, items, progress, cancelled)?;
    Ok(EditStats { added_files, added_dirs, renamed, removed: info.removed, archive_bytes: info.archive_bytes })
}

/// Removes entries from the archive. A folder path removes the folder entry and everything
/// below it. Paths use `/` and match exactly (case-sensitive, like the stored names). If nothing
/// matches, the archive is left untouched and `removed` is 0. A path that names both a file
/// and a folder cannot be deleted by name alone.
pub fn delete(
    archive: &Path,
    inner_paths: &[String],
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    ensure_editable(archive)?;
    let _editing = Editing::wait(archive, cancelled)?;
    let paths: HashMap<_, _> = inner_paths.iter().map(|p| norm(p).into_owned()).filter(|p| !p.is_empty())
        .map(|p| (p, Cell::new(None))).collect();
    if paths.is_empty() {
        bail!(crate::tr::tr("Silinecek öğe yok"));
    }
    // Delete gets just the selected path. A file "Photos" and a folder "Photos" can share
    // one row, even when the only sign of the folder is "Photos/Trip/one.jpg".
    let removed = |name: &str, is_dir: bool| {
        let n = norm(name);
        let mut path: &str = &n;
        let mut found = false;
        loop {
            if let Some(seen) = paths.get(path) {
                let folder = is_dir || path != n;
                if seen.replace(Some(folder)).is_some_and(|was_folder| was_folder != folder) {
                    bail!(crate::tr::tr("Arşivde “{path}” adında hem dosya hem klasör var. Hiçbir şey silinmedi. İki öğeyi ayrı gösteren bir program kullanın.").replace("{path}", path));
                }
                found = true;
            }
            let Some((parent, _)) = path.rsplit_once('/') else { break };
            path = parent;
        }
        Ok(found)
    };
    let info = rewrite(archive, opts, &removed, &|_| None, Vec::new(), progress, cancelled)?;
    Ok(EditStats { removed: info.removed, archive_bytes: info.archive_bytes, ..Default::default() })
}

/// Validates a single path component typed by the user (rename / new folder).
fn valid_name(name: &str) -> Result<()> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        // (Windows drops dots and spaces at a name's end: ".. " would be "..", and no such member can be taken out again)
        || name.trim_end_matches(['.', ' ']).is_empty()
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control());
    if bad {
        bail!(crate::tr::tr("Geçersiz ad"));
    }
    Ok(())
}

/// Whether `name` lower-cases to `lower`, which is already lower case.
fn lower_eq(name: &str, lower: &str) -> bool {
    // Lowering letter by letter differs from lowering the whole name only for a final sigma,
    // so fold that one letter, then check a name that matches exactly as the set used to.
    let folded = name.chars().flat_map(|c| c.to_lowercase()).map(|c| if c == '\u{03c2}' { '\u{03c3}' } else { c });
    folded.eq(lower.chars().map(|c| if c == '\u{03c2}' { '\u{03c3}' } else { c })) && name.to_lowercase() == lower
}

/// The names that exist in the archive, and whether `wanted` (already lower case) is one of
/// them, counting the folders entries imply. Only that one name is ever asked about, so it is
/// checked during the walk instead of building a set of every name and folder, lower-cased.
fn existing_names(archive: &Path, opts: &Options, wanted: Option<&str>, keep_raw: bool) -> Result<(bool, Vec<String>)> {
    let mut taken = false;
    let mut raw = Vec::new();
    // A name or an implied folder can only be `wanted` at the same depth:
    // lower-casing never makes or removes a `/`.
    let depth = wanted.map(|w| w.matches('/').count());
    for e in super::list_with(archive, opts)? {
        let mut n = norm(&e.path).into_owned();
        if !taken && let (Some(wanted), Some(depth)) = (wanted, depth) {
            let mut d = 0;
            for (i, _) in n.match_indices('/') {
                if d == depth && lower_eq(&n[..i], wanted) {
                    taken = true;
                    break;
                }
                d += 1;
            }
            if !taken && d == depth && lower_eq(&n, wanted) {
                taken = true;
            }
        }
        if keep_raw {
            // Keep a folder distinct from a file of the same name even when stored without a slash.
            if e.is_dir {
                n.push('/');
            }
            raw.push(n);
        }
    }
    Ok((taken, raw))
}

/// Renames the file or folder `from` (`/` separated inner path) to `to_name` (new last
/// component only). A folder rename moves every entry below it. A name shared by a file
/// and a folder cannot be renamed by path alone. Errors: "Geçersiz ad",
/// "Öğe bulunamadı", "Bu adda bir öğe zaten var" (case-insensitive; a case-only change of the
/// same item is allowed). `EditStats::renamed` counts the renamed entries. Same formats and
/// encryption behaviour as [`add`] / [`delete`].
pub fn rename(
    archive: &Path,
    from: &str,
    to_name: &str,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    ensure_editable(archive)?;
    let _editing = Editing::wait(archive, cancelled)?;
    valid_name(to_name)?;
    let from = norm(from);
    if from.is_empty() {
        bail!(crate::tr::tr("Öğe bulunamadı"));
    }
    let prefix = format!("{from}/");
    let parent = from.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let new_from = join(parent, to_name);
    let case_only = new_from.to_lowercase() == from.to_lowercase();
    let wanted = (!case_only).then(|| new_from.to_lowercase());
    let (taken, raw) = existing_names(archive, opts, wanted.as_deref(), true)?;
    // One walk over the names answers all three questions below, not one walk each.
    let new_prefix = format!("{new_from}/");
    let (mut file, mut folder, mut case_taken) = (false, false, false);
    for n in &raw {
        file |= n == &*from;
        folder |= n.starts_with(&prefix);
        if case_only {
            case_taken |= n == &new_from || n.starts_with(&new_prefix);
        }
        if file && folder && (!case_only || case_taken) {
            break;
        }
    }
    if !file && !folder {
        bail!(crate::tr::tr("Öğe bulunamadı"));
    }
    if new_from == from {
        return Ok(EditStats { archive_bytes: fs::metadata(archive).map(|m| m.len()).unwrap_or(0), ..Default::default() });
    }
    if file && folder {
        bail!(crate::tr::tr("Arşivde “{path}” adında hem dosya hem klasör var. Hiçbir öğe yeniden adlandırılmadı. İki öğeyi ayrı gösteren bir program kullanın.").replace("{path}", &from));
    }
    // Docs and docs can both be there (#5103), even with no entries of their own.
    // A change of case must not merge one folder into the other.
    let occupied = if case_only { case_taken } else { taken };
    if occupied {
        bail!(crate::tr::tr("Bu adda bir öğe zaten var"));
    }
    let mapper = |name: &str| -> Option<String> {
        let n = norm(name);
        // (a folder's entry may end in the `\` some Windows tools write: without a separator it would be written as a file)
        let slash = if name.ends_with(['/', '\\']) { "/" } else { "" };
        if n == from {
            Some(format!("{new_from}{slash}"))
        } else {
            n.strip_prefix(&prefix).map(|rest| format!("{new_from}/{rest}{slash}"))
        }
    };
    let info = rewrite(archive, opts, &|_, _| Ok(false), &mapper, Vec::new(), progress, cancelled)?;
    Ok(EditStats { renamed: info.mapped, archive_bytes: info.archive_bytes, ..Default::default() })
}

/// Adds an empty folder entry `inner_dir/name/`. Errors: "Geçersiz ad", "Bu adda bir öğe zaten
/// var" (case-insensitive). `EditStats::added_dirs` is 1 on success. Missing parent folders in
/// `inner_dir` are only implied (no extra entries are written).
pub fn create_dir(
    archive: &Path,
    inner_dir: &str,
    name: &str,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<EditStats> {
    ensure_editable(archive)?;
    let _editing = Editing::wait(archive, cancelled)?;
    valid_name(name)?;
    let inner = norm(inner_dir);
    if !inner.is_empty() {
        sanitize(&inner)?;
    }
    let full = join(&inner, name);
    let (taken, _) = existing_names(archive, opts, Some(&full.to_lowercase()), false)?;
    if taken {
        bail!(crate::tr::tr("Bu adda bir öğe zaten var"));
    }
    // The shared writers take an on-disk source for the metadata; use a scratch directory.
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let scratch = std::env::temp_dir().join(format!(
        "rf-archive-mkdir-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&scratch)?;
    let mtime = fs::metadata(&scratch).and_then(|m| m.modified()).ok();
    let item = Item { path: scratch.clone(), name: full, is_dir: true, size: 0, mtime, mode: 0 };
    let res = rewrite(archive, opts, &|_, _| Ok(false), &|_| None, vec![item], progress, cancelled);
    let _ = fs::remove_dir(&scratch);
    let info = res?;
    Ok(EditStats { added_dirs: 1, archive_bytes: info.archive_bytes, ..Default::default() })
}

fn ensure_editable(archive: &Path) -> Result<()> {
    if !is_editable(archive) {
        bail!(crate::tr::tr("Bu arşiv biçimi düzenlenemez"));
    }
    Ok(())
}

/// One edit of an archive at a time (issue 5264). A second edit of the same archive waits until the first
/// one is done. Both edits would otherwise share the same `.part` file. The second edit would
/// remove the first edit part file as a stale leftover. The first edit would then rename the
/// half written second part file over the archive and report success. Each edit also has to
/// read the entries the edit before it left behind. Waiting edits keep the order they came in.
/// Each edit takes a ticket and only the first ticket for its archive may run. A rename from
/// one name to the next name then sees the name the edit before it made. A waiting edit can
/// still be cancelled and its ticket leaves the queue.
struct Editing(u64);

static EDITING: std::sync::Mutex<Vec<(PathBuf, u64)>> = std::sync::Mutex::new(Vec::new());
static NEXT_TICKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Editing {
    fn wait(archive: &Path, cancelled: &dyn Fn() -> bool) -> Result<Editing> {
        let key = fs::canonicalize(archive).unwrap_or_else(|_| archive.to_path_buf());
        // Windows paths name the same file in any letter case.
        #[cfg(windows)]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        EDITING.lock().unwrap_or_else(|e| e.into_inner()).push((key.clone(), ticket));
        loop {
            {
                let queue = EDITING.lock().unwrap_or_else(|e| e.into_inner());
                let first = queue.iter().find(|(path, _)| *path == key).map(|(_, t)| *t);
                if first == Some(ticket) {
                    return Ok(Editing(ticket));
                }
            }
            if cancelled() {
                EDITING.lock().unwrap_or_else(|e| e.into_inner()).retain(|(_, t)| *t != ticket);
                return Err(Cancelled.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl Drop for Editing {
    fn drop(&mut self) {
        EDITING.lock().unwrap_or_else(|e| e.into_inner()).retain(|(_, t)| *t != self.0);
    }
}

struct Info {
    removed: u64,
    mapped: u64,
    archive_bytes: u64,
}

fn check(ctx: &mut CompressCtx) -> Result<()> {
    if (ctx.cancelled)() {
        ctx.was_cancelled = true;
        bail!("iptal");
    }
    Ok(())
}

/// The edit queue (#5264) cannot stop another program replacing the archive. A replacement
/// can keep its size and time, and a change in place can keep its file ID.
fn archive_stamp(path: &Path) -> io::Result<((u64, u64), u64, std::time::SystemTime)> {
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    Ok((volume::file_id(&file)?, meta.len(), meta.modified()?))
}

/// The queue (#5264) only knows about this process. Another copy of the app may still be writing
/// the part beside the archive. Removing it as a leftover let one edit put the other's half file in place.
fn edit_part(archive: &Path) -> io::Result<(PathBuf, fs::File)> {
    let mut part = crate::part_path(archive);
    let mut n = 0u64;
    loop {
        match fs::File::create_new(&part) {
            Ok(file) => return Ok((part, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                n += 1;
                part = archive.with_file_name(format!("edit-{}-{n}.rustyfiles.part", std::process::id()));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Waits until the finished part file is on the disk, so the rename over the archive cannot
/// outrun its data (issue 9011). Opened for writing without truncating: the writers that made
/// it have already closed it. A share that has no such call (some network and FUSE ones) says so:
/// the archive is saved there as before.
fn sync_part(part: &Path) -> io::Result<()> {
    match fs::OpenOptions::new().write(true).open(part)?.sync_all() {
        Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) || cfg!(windows) && e.raw_os_error() == Some(1) => Ok(()),
        other => other,
    }
}

/// Waits until the rename itself is on the disk. Best effort, and only where a folder can be
/// opened and synced: the edit has already succeeded, so a failure here changes nothing the
/// caller can act on.
fn sync_folder(archive: &Path) {
    #[cfg(not(windows))]
    if let Some(folder) = archive.parent() {
        if let Ok(dir) = fs::File::open(folder) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(windows)]
    let _ = archive;
}

/// Rewrites `archive` without the entries `removed` selects and with `items` appended.
fn rewrite(
    archive: &Path,
    opts: &Options,
    removed: &dyn Fn(&str, bool) -> Result<bool>,
    mapper: &dyn Fn(&str) -> Option<String>,
    items: Vec<Item>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<Info> {
    let kind = kind_of(archive).context(crate::tr::tr("Desteklenmeyen arşiv türü"))?;
    // An archive opened through a link: the file the link leads to is the one to change. A rename over the link itself put a new
    // archive in the link's place and left the real one as it was.
    let real = match fs::symlink_metadata(archive) {
        Ok(m) if m.is_symlink() => fs::canonicalize(archive)?,
        _ => archive.to_path_buf(),
    };
    let original = archive_stamp(&real).with_context(|| crate::tr::tr("Arşiv açılamadı: {path}").replace("{path}", &archive.display().to_string()))?;
    let (part, output) = edit_part(&real)?;
    let part_id = volume::file_id(&output)?;
    let new_total: u64 = items.iter().map(|i| i.size).sum();
    let mut ctx = CompressCtx {
        progress,
        cancelled,
        done: 0,
        total: new_total,
        last_emit: 0,
        was_cancelled: false,
        current: String::new(),
    };
    // Counts the entries `mapper` actually renamed.
    let mapped = Cell::new(0u64);
    let map = |n: &str| {
        let r = mapper(n);
        if r.is_some() {
            mapped.set(mapped.get() + 1);
        }
        r
    };
    let res = match kind {
        Kind::Zip => rewrite_zip(archive, output, opts, removed, &map, &items, &mut ctx),
        Kind::SevenZ => rewrite_7z(archive, output, opts, removed, &map, &items, &mut ctx),
        _ => rewrite_tar(kind, archive, output, removed, &map, &items, &mut ctx),
    };
    let archive = real.as_path();
    // An older copy of the app can still replace the part. Neither install nor remove its file.
    if archive_stamp(&part).map(|s| s.0).ok() != Some(part_id) {
        bail!(crate::tr::tr("Arşiv değişti veya okunamıyor. Değişiklikler kaydedilmedi ({path})").replace("{path}", &archive.display().to_string()));
    }
    match res {
        Ok(n) if n == 0 && items.is_empty() && mapped.get() == 0 => {
            let _ = fs::remove_file(&part);
            Ok(Info { removed: 0, mapped: 0, archive_bytes: fs::metadata(archive).map(|m| m.len()).unwrap_or(0) })
        }
        Ok(n) => {
            // the changed archive takes the place of the old one, so who may read it stays as it was: a private one was open to all
            #[cfg(not(windows))]
            if let Ok(m) = fs::metadata(archive) {
                let _ = fs::set_permissions(&part, m.permissions());
            }
            // (a changed download is still one: what is extracted from it is marked by it)
            super::quarantine::path(&super::quarantine::of(archive), &part);
            if archive_stamp(archive).ok() != Some(original) {
                let _ = fs::remove_file(&part);
                bail!(crate::tr::tr("Arşiv değişti veya okunamıyor. Değişiklikler kaydedilmedi ({path})").replace("{path}", &archive.display().to_string()));
            }
            // The rename can reach the disk before the new archive does: after a power cut the name was there
            // and the file empty, with the old archive gone (issue 9011). Wait for the part file first, the
            // way a settings save does (issue 8850).
            if let Err(e) = sync_part(&part) {
                let _ = fs::remove_file(&part);
                return Err(anyhow::Error::new(e).context(crate::tr::tr("Arşiv güncellenemedi: {path}").replace("{path}", &archive.display().to_string())));
            }
            if let Err(e) = fs::rename(&part, archive) {
                let _ = fs::remove_file(&part);
                return Err(anyhow::Error::new(e).context(crate::tr::tr("Arşiv güncellenemedi: {path}").replace("{path}", &archive.display().to_string())));
            }
            sync_folder(archive);
            ctx.emit(true);
            Ok(Info { removed: n, mapped: mapped.get(), archive_bytes: fs::metadata(archive).map(|m| m.len()).unwrap_or(0) })
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            if ctx.was_cancelled || (ctx.cancelled)() { Err(Cancelled.into()) } else { Err(e) }
        }
    }
}

fn rewrite_zip(
    archive: &Path,
    output: fs::File,
    opts: &Options,
    removed: &dyn Fn(&str, bool) -> Result<bool>,
    map: &dyn Fn(&str) -> Option<String>,
    items: &[Item],
    ctx: &mut CompressCtx,
) -> Result<u64> {
    let mut za = zip::ZipArchive::new(BufReader::new(open_source(archive)?)).context(crate::tr::tr("Zip dosyası okunamadı"))?;
    let names = names::Names::of_zip(&mut za);
    let mut encrypted = false;
    let mut keep_bytes = 0u64;
    // What the first pass learns about each entry, by index: its name, whether it goes, and
    // whether its code page was guessed. The writing pass below used to open every entry,
    // decode its name and ask `removed` all over again.
    let mut entries: Vec<(String, bool, bool)> = Vec::with_capacity(za.len());
    for i in 0..za.len() {
        let f = za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?;
        encrypted |= f.encrypted();
        let fallback = f.name().context(crate::tr::tr("Zip girdi adı çözülemedi"))?;
        let guessed = names.guessed(f.name_raw(), &fallback);
        let name = names.name(f.name_raw(), fallback).into_owned();
        let gone = removed(&name, f.is_dir())?;
        if !gone {
            keep_bytes = keep_bytes.saturating_add(f.compressed_size());
        }
        entries.push((name, gone, guessed));
    }
    // The zip crate holds one entry for a name, so writing drops every other file of that name, which the listing shows. Only an
    // edit that takes them all out goes on.
    if za.has_duplicate_names() {
        let mut seen = HashSet::new();
        for e in super::list_with(archive, opts)? {
            if !e.is_dir && !removed(&e.path, false)? && !seen.insert(e.path) {
                bail!(crate::tr::tr("Bu arşiv biçimi düzenlenemez"));
            }
        }
    }
    ctx.total = ctx.total.saturating_add(keep_bytes);
    // A file added to a protected archive is protected too, with the password the archive has: without one it went in for anyone to
    // read, and with a mistyped one the archive ended up with two passwords (a private security report).
    if encrypted && items.iter().any(|i| !i.is_dir) {
        super::check_password(archive, opts)?;
    }
    // (the same bytes as the files that are there: a second reading of the password would be a second password)
    let pw = if encrypted { super::zip_password(&mut za, opts) } else { None };
    let mut zw = zip::ZipWriter::new(BufWriter::with_capacity(CHUNK, output));
    let mut n_removed = 0u64;
    for (i, (name, gone, guessed)) in entries.into_iter().enumerate() {
        check(ctx)?;
        if gone {
            n_removed += 1;
            continue;
        }
        let f = za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?;
        let csize = f.compressed_size();
        match map(&name) {
            Some(new) => zw.raw_copy_file_rename(f, new.as_str()).context(crate::tr::tr("Zip girdisi kopyalanamadı"))?,
            // names whose code page was guessed are stored as UTF-8: the names left after the edit may be too few to guess from again
            None if guessed => {
                zw.raw_copy_file_rename(f, name.as_str()).context(crate::tr::tr("Zip girdisi kopyalanamadı"))?
            }
            None => zw.raw_copy_file(f).context(crate::tr::tr("Zip girdisi kopyalanamadı"))?,
        }
        ctx.current = name;
        ctx.done = ctx.done.saturating_add(csize);
        ctx.emit(false);
    }
    for item in items {
        zip_put(&mut zw, item, 5, pw.as_ref().map(|p| p.as_slice()), ctx)?;
    }
    // (the text a ZIP can carry for the whole archive)
    zw.set_raw_comment(za.comment().into())?;
    zw.finish()?.flush()?;
    Ok(n_removed)
}

/// The old archive for raw block copies: a seek to where it already is keeps the read buffer.
struct Packed {
    r: BufReader<Box<dyn ReadSeek>>,
    at: Option<u64>,
}

/// [`Packed`] reporting the bytes copied and honouring cancel.
struct Copying<'a, 'b> {
    src: &'a mut Packed,
    ctx: &'a mut CompressCtx<'b>,
}

impl Read for Copying<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.ctx.cancelled)() {
            self.ctx.was_cancelled = true;
            return Err(io::Error::other("iptal"));
        }
        let n = self.src.r.read(buf)?;
        self.src.at = self.src.at.map(|p| p + n as u64);
        self.ctx.done += n as u64;
        self.ctx.emit(false);
        Ok(n)
    }
}

impl Seek for Copying<'_, '_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::Start(p) = to {
            if self.src.at == Some(p) {
                return Ok(p);
            }
        }
        let p = self.src.r.seek(to)?;
        self.src.at = Some(p);
        Ok(p)
    }
}

/// What the thread decoding a block sends: one kept entry's data in pieces, then `End`.
enum Piece {
    Data(Vec<u8>),
    End,
    Failed(sevenz_rust2::Error),
}

/// One kept entry's data from the decoding thread, as the encoder reads it.
struct Piped<'a, 'b> {
    rx: &'a mpsc::Receiver<Piece>,
    ctx: &'a RefCell<&'a mut CompressCtx<'b>>,
    buf: Vec<u8>,
    at: usize,
    end: bool,
}

impl Read for Piped<'_, '_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.end {
            return Ok(0);
        }
        {
            let mut c = self.ctx.borrow_mut();
            if (c.cancelled)() {
                c.was_cancelled = true;
                return Err(io::Error::other("iptal"));
            }
        }
        if self.at == self.buf.len() {
            match self.rx.recv() {
                Ok(Piece::Data(v)) => (self.buf, self.at) = (v, 0),
                Ok(Piece::End) => {
                    self.end = true;
                    return Ok(0);
                }
                Ok(Piece::Failed(e)) => return Err(io::Error::other(e)),
                Err(_) => return Err(io::Error::other("7z block decoder stopped")),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        let mut c = self.ctx.borrow_mut();
        c.done += n as u64;
        c.emit(false);
        Ok(n)
    }
}

/// The decoding thread's source: fails once the encoder no longer wants its data.
struct Stoppable<'a> {
    r: BufReader<Box<dyn ReadSeek>>,
    stop: &'a AtomicBool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("iptal"));
        }
        self.r.read(buf)
    }
}

impl Seek for Stoppable<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.r.seek(to)
    }
}

/// 7z has no password check value: the smallest encrypted entry with a CRC is decoded to test it.
fn sz_check_password(archive: &Path, ar: &sevenz_rust2::Archive, opts: &Options) -> Result<()> {
    let aes = |b: &sevenz_rust2::Block| b.coders.iter().any(|c| c.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256);
    let pick = (0..ar.blocks.len())
        // (an empty block says nothing about the password)
        .filter(|&b| aes(&ar.blocks[b]) && ar.blocks[b].get_unpack_size() > 0)
        .map(|b| {
            let block = &ar.blocks[b];
            let first = ar.stream_map.block_first_file_index.get(b).copied();
            let first = first.filter(|&i| ar.stream_map.file_block_index.get(i) == Some(&Some(b))).and_then(|i| ar.files.get(i));
            match first {
                Some(e) if e.size > 0 && (e.has_crc || block.has_crc && e.size == block.get_unpack_size()) => (false, e.size, b),
                _ => (true, block.get_unpack_size(), b),
            }
        })
        .min();
    let Some((whole, _, b)) = pick else { return Ok(()) };
    let pw = sz_password(opts);
    let mut src = BufReader::with_capacity(CHUNK, open_source(archive)?);
    let (mut want, mut read) = (0u64, 0u64);
    sevenz_rust2::BlockDecoder::new(1, b, ar, &pw, &mut src)
        .for_each_entries(&mut |e, r| {
            want = want.saturating_add(e.size);
            read = read.saturating_add(io::copy(r, &mut io::sink())?);
            Ok(whole)
        })
        .map_err(|e| super::map_7z_pw(e, opts))?;
    if read != want {
        return Err(PasswordError::Wrong.into());
    }
    Ok(())
}

/// Encodes block `b` again without the removed entries, decoded on a helper thread.
#[allow(clippy::too_many_arguments)]
fn sz_reencode<W: Write + Seek>(
    sw: &mut sevenz_rust2::ArchiveWriter<W>,
    archive: &Path,
    ar: &sevenz_rust2::Archive,
    b: usize,
    deleted: &[bool],
    map: &dyn Fn(&str) -> Option<String>,
    opts: &Options,
    ctx: &mut CompressCtx,
) -> std::result::Result<(), sevenz_rust2::Error> {
    let first = ar.stream_map.block_first_file_index[b];
    let span = ar.stream_map.file_block_index[first..].iter().take_while(|x| **x == Some(b)).count();
    let members = &ar.files[first..first + span];
    let keep: Vec<bool> = members.iter().zip(&deleted[first..]).map(|(e, d)| e.has_stream && !d).collect();
    let mut entries = Vec::new();
    for e in members.iter().zip(&keep).filter(|(_, k)| **k).map(|(e, _)| e) {
        let mut entry = e.clone();
        if let Some(new) = map(&e.name) {
            entry.name = new;
        }
        entries.push(entry);
    }
    let pw = sz_password(opts);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        let (tx, rx) = mpsc::sync_channel::<Piece>(4);
        let stop = &stop;
        s.spawn(move || {
            let mut k = 0;
            let res = open_source(archive).map_err(sevenz_rust2::Error::from).and_then(|f| {
                let mut src = Stoppable { r: BufReader::with_capacity(CHUNK, f), stop };
                // one thread decodes far faster than the encoder takes it in, and spares its memory
                sevenz_rust2::BlockDecoder::new(1, b, ar, &pw, &mut src).for_each_entries(&mut |e, r| {
                    // the decoder hands over the block's entries in order, one call each
                    let i = k;
                    k += 1;
                    if members.get(i).is_none_or(|m| !std::ptr::eq(e, m)) {
                        return Err(sevenz_rust2::Error::Other("7z block entries out of order".into()));
                    }
                    if !keep[i] {
                        return Ok(true);
                    }
                    let mut left = e.size;
                    while left > 0 {
                        let mut buf = vec![0u8; left.min(CHUNK as u64) as usize];
                        let n = r.read(&mut buf)?;
                        if n == 0 {
                            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
                        }
                        buf.truncate(n);
                        left -= n as u64;
                        if tx.send(Piece::Data(buf)).is_err() {
                            return Ok(false);
                        }
                    }
                    Ok(tx.send(Piece::End).is_ok())
                })
            });
            if let Err(e) = res {
                let _ = tx.send(Piece::Failed(e));
            }
        });
        let cell = RefCell::new(&mut *ctx);
        let readers = (0..entries.len())
            .map(|_| sevenz_rust2::SourceReader::new(Piped { rx: &rx, ctx: &cell, buf: Vec::new(), at: 0, end: false }))
            .collect();
        let res = sw.push_archive_entries(entries, readers).map(|_| ());
        stop.store(true, Ordering::Relaxed);
        drop(rx);
        res
    })
}

/// Copies untouched blocks as they are, so a rename writes only a new header.
fn rewrite_7z(
    archive: &Path,
    output: fs::File,
    opts: &Options,
    removed: &dyn Fn(&str, bool) -> Result<bool>,
    map: &dyn Fn(&str) -> Option<String>,
    items: &[Item],
    ctx: &mut CompressCtx,
) -> Result<u64> {
    // Header-encrypted archives only open with the password; otherwise look at the coders.
    let (ar, header_encrypted) = match open_7z_archive(archive, &Options::default()) {
        Ok(a) => (a, false),
        Err(e) if e.downcast_ref::<PasswordError>() == Some(&PasswordError::Required) => {
            (open_7z_archive(archive, opts)?, true)
        }
        Err(e) => return Err(e),
    };
    let encrypted = header_encrypted || sz_is_encrypted(&ar);
    if encrypted && opts.pw().is_none() {
        return Err(PasswordError::Required.into());
    }
    // The new header is encrypted with this password, and copied blocks are never decoded.
    if encrypted && !header_encrypted {
        sz_check_password(archive, &ar, opts)?;
    }
    let pw = if encrypted { opts.pw() } else { None };

    let blocks = ar.blocks.len();
    let (mut files, mut gone, mut crcs, mut kept) = (vec![0usize; blocks], vec![0usize; blocks], vec![true; blocks], vec![0u64; blocks]);
    let mut deleted = Vec::with_capacity(ar.files.len());
    for (e, b) in ar.files.iter().zip(&ar.stream_map.file_block_index) {
        let remove = !e.is_anti_item && removed(&e.name, e.is_directory)?;
        deleted.push(remove);
        let Some(b) = b.filter(|_| e.has_stream) else { continue };
        files[b] += 1;
        crcs[b] &= e.has_crc;
        if remove {
            gone[b] += 1;
        } else {
            kept[b] = kept[b].saturating_add(e.size);
        }
    }
    // A raw copy needs every entry's CRC (a lone entry may keep it on the block).
    let raw: Vec<bool> = (0..blocks).map(|b| gone[b] == 0 && (crcs[b] || files[b] == 1 && ar.blocks[b].has_crc)).collect();
    let (firsts, sizes) = (ar.stream_map.block_first_pack_stream_index(), ar.pack_sizes());
    for b in (0..blocks).filter(|&b| files[b] > 0) {
        ctx.total = ctx.total.saturating_add(if raw[b] {
            let end = firsts.get(b + 1).copied().unwrap_or(sizes.len());
            sizes.get(firsts[b]..end).map_or(0, |s| s.iter().copied().fold(0u64, u64::saturating_add))
        } else {
            kept[b]
        });
    }

    let mut sw = sevenz_rust2::ArchiveWriter::new(BufWriter::with_capacity(CHUNK, output))
        .map_err(|e| anyhow::Error::new(e).context(crate::tr::tr("7z oluşturulamadı")))?;
    sw.set_content_methods(sz_content_methods_mt(5, pw, true, None));
    let mut src = Packed { r: BufReader::with_capacity(CHUNK, open_source(archive)?), at: None };
    let mut n_removed = 0u64;
    let mut written = vec![false; blocks];
    for ((e, b), remove) in ar.files.iter().zip(&ar.stream_map.file_block_index).zip(&deleted) {
        if e.is_anti_item {
            continue;
        }
        if *remove {
            n_removed += 1;
            continue;
        }
        check(ctx)?;
        let failed = |err: sevenz_rust2::Error| {
            anyhow::Error::new(err).context(crate::tr::tr("7z'ye yazılamadı: {name}").replace("{name}", &e.name))
        };
        let Some(b) = b.filter(|_| e.has_stream) else {
            let mut entry = e.clone();
            if let Some(new) = map(&e.name) {
                entry.name = new;
            }
            sw.push_archive_entry::<&[u8]>(entry, None).map_err(failed)?;
            continue;
        };
        // a block goes out whole, at its first kept entry
        if std::mem::replace(&mut written[b], true) {
            continue;
        }
        ctx.current = e.name.clone();
        if raw[b] {
            let mut from = Copying { src: &mut src, ctx: &mut *ctx };
            sw.push_raw_block(&ar, b, &mut from, |e| map(&e.name).unwrap_or_else(|| e.name.clone())).map_err(failed)?;
        } else {
            sz_reencode(&mut sw, archive, &ar, b, &deleted, map, opts, ctx).map_err(failed)?;
        }
    }
    sw.set_content_methods(sz_content_methods(5, pw));
    for item in items {
        sz_put(&mut sw, item, ctx)?;
    }
    sw.finish()?.flush()?;
    Ok(n_removed)
}

fn rewrite_tar(
    kind: Kind,
    archive: &Path,
    output: fs::File,
    removed: &dyn Fn(&str, bool) -> Result<bool>,
    map: &dyn Fn(&str) -> Option<String>,
    items: &[Item],
    ctx: &mut CompressCtx,
) -> Result<u64> {
    let old_len = super::source_len(archive)?;
    ctx.total = ctx.total.saturating_add(old_len);
    let open = |read: Rc<Cell<u64>>| open_stream(kind, archive, read);
    let out = BufWriter::with_capacity(CHUNK, output);
    let n: u64;
    let finish: Box<dyn FnOnce() -> io::Result<()>>;
    match kind {
        Kind::Tar => {
            let (k, out) = tar_copy(out, &open, old_len, removed, map, items, ctx)?;
            n = k;
            finish = Box::new(move || out.into_inner().map_err(|e| e.into_error())?.flush());
        }
        Kind::TarGz => {
            let enc = flate2::write::GzEncoder::new(out, flate2::Compression::new(6));
            let (k, enc) = tar_copy(enc, &open, old_len, removed, map, items, ctx)?;
            n = k;
            finish = Box::new(move || enc.finish()?.flush());
        }
        Kind::TarZst => {
            let enc = zstd::Encoder::new(out, zstd_level(5))?;
            let (k, enc) = tar_copy(enc, &open, old_len, removed, map, items, ctx)?;
            n = k;
            finish = Box::new(move || enc.finish()?.flush());
        }
        Kind::TarXz => {
            let enc = lzma_rust2::XzWriter::new(out, lzma_rust2::XzOptions::with_preset(5))?;
            let (k, enc) = tar_copy(enc, &open, old_len, removed, map, items, ctx)?;
            n = k;
            finish = Box::new(move || enc.finish()?.flush());
        }
        Kind::TarBz2 => {
            let enc = bzip2::write::BzEncoder::new(out, bzip2::Compression::new(6));
            let (k, enc) = tar_copy(enc, &open, old_len, removed, map, items, ctx)?;
            n = k;
            finish = Box::new(move || enc.finish()?.flush());
        }
        _ => bail!(crate::tr::tr("Bu arşiv biçimi düzenlenemez")),
    }
    finish().context(crate::tr::tr("Arşiv yazılamadı"))?;
    Ok(n)
}

/// The bytes a tar reader reads, kept from `from` on. The reader takes the headers of an entry apart, and an entry that does not
/// change goes into the new archive as it was.
struct Tape {
    old: Box<dyn Read>,
    at: u64,
    from: u64,
    kept: Vec<u8>,
}

struct Taped(Rc<RefCell<Tape>>);

impl Read for Taped {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let t = &mut *self.0.borrow_mut();
        let n = t.old.read(buf)?;
        let before = t.from.saturating_sub(t.at).min(n as u64) as usize;
        t.kept.extend_from_slice(&buf[before..n]);
        t.at += n as u64;
        Ok(n)
    }
}

/// Where the content of a name of the old tar is, for the hard links that lead to that name.
#[derive(Clone)]
enum Content {
    /// Under this name now.
    At(Vec<u8>),
    /// In the entry of this number of the old archive, which is not copied.
    Left(usize),
}

/// A name of a tar as its hard links are matched to it: `./a` and `a/` are `a`.
fn tar_key(name: &[u8]) -> Vec<u8> {
    name.split(|b| *b == b'/').filter(|c| !c.is_empty() && *c != b".").collect::<Vec<_>>().join(&b'/')
}

/// Copies the old tar entries (minus the removed ones) into a new builder, then the new items. An entry whose name stays is copied
/// byte for byte: its name need not be UTF-8, and its records may say more than the reader knows.
///
/// A file with more names is in a tar once: its other names are hard links, entries that only say the first name. So a link follows
/// its file to a new name, and when the file goes and the link stays, the content is written under the link's name. By then the
/// content has gone by, so it takes a second reading of the old archive, made only in that case.
fn tar_copy<W: Write>(
    w: W,
    open: &dyn Fn(Rc<Cell<u64>>) -> Result<Box<dyn Read>>,
    old_len: u64,
    removed: &dyn Fn(&str, bool) -> Result<bool>,
    map: &dyn Fn(&str) -> Option<String>,
    items: &[Item],
    ctx: &mut CompressCtx,
) -> Result<(u64, W)> {
    let mut tb = tar::Builder::new(w);
    let mut n_removed = 0u64;
    let added: HashSet<&str> = items.iter().map(|i| i.name.as_str()).collect();
    // (only the names this edit renames or removes)
    let mut contents: HashMap<Vec<u8>, Content> = HashMap::new();
    // The names that stay without their content: the number of the entry that has it.
    let mut owed: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    let counter = Rc::new(Cell::new(0u64));
    let tape = Rc::new(RefCell::new(Tape { old: open(counter.clone())?, at: 0, from: 0, kept: Vec::new() }));
    let mut ar = tar::Archive::new(Taped(tape.clone()));
    let mut chunk = vec![0; CHUNK];
    let mut names = super::names::TarNames::default();
    for (i, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
        check(ctx)?;
        let mut e = e.and_then(crate::holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
        let stored = tar_stored(e.raw()).context(crate::tr::tr("Tar girdisi okunamadı"))?;
        // everything in front of the content: the headers with their long names and records. The next ones start at `end`.
        let (head, end) = {
            let t = &mut *tape.borrow_mut();
            t.from = t.at.saturating_add(stored.next_multiple_of(512));
            (std::mem::take(&mut t.kept), t.from)
        };
        let t = e.header().entry_type();
        // (a record of its own, as `git archive` writes one for the whole archive, is no file)
        let record = t.is_pax_global_extensions() || t.is_pax_local_extensions() || t.is_gnu_longname() || t.is_gnu_longlink();
        let old_name = e.path_bytes().into_owned();
        let name = names.name(&old_name);
        let to = if t.is_hard_link() { e.link_name_bytes().map(|to| to.into_owned()) } else { None };
        let of = to.as_ref().and_then(|to| contents.get(&tar_key(to)).cloned());
        // (what the list does not show was not asked about: an added item takes the place of the entry of its name)
        let listed = t.is_file() || t.is_dir() || t.is_contiguous() || t.is_gnu_sparse() || t.is_symlink() || t.is_hard_link();
        let gone = !record && removed(&name, t.is_dir())?;
        if !record && (gone || !listed && added.contains(&*norm(&name))) {
            n_removed += gone as u64;
            if !t.is_dir() {
                contents.insert(tar_key(&old_name), of.unwrap_or_else(|| to.map_or(Content::Left(i), Content::At)));
            }
            continue;
        }
        let new_name = if record { None } else { map(&name).map(|new| tar_renamed(&old_name, &name, &new)) };
        if let Some(Content::Left(from)) = of {
            contents.insert(tar_key(&old_name), Content::Left(from));
            owed.insert(new_name.unwrap_or(old_name), from);
            continue;
        }
        match &new_name {
            Some(new) if !t.is_dir() => _ = contents.insert(tar_key(&old_name), Content::At(new.clone())),
            // (of two entries with one name the later one counts)
            _ if !record && !contents.is_empty() => _ = contents.remove(&tar_key(&old_name)),
            _ => {}
        }
        if !record {
            owed.remove(new_name.as_ref().unwrap_or(&old_name));
        }
        let to = if let Some(Content::At(to)) = of { Some(to) } else { None };
        let failed = || crate::tr::tr("Kopyalanamadı: {name}").replace("{name}", &name);
        if new_name.is_some() || to.is_some() {
            tar_keep(&mut tb, &mut e, new_name.as_ref().unwrap_or(&old_name), to).with_context(failed)?;
        } else {
            tb.get_mut().write_all(&head).with_context(failed)?;
            tape.borrow_mut().from = 0;
            loop {
                check(ctx)?;
                let n = e.raw().read(&mut chunk).with_context(failed)?;
                let t = &mut *tape.borrow_mut();
                tb.get_mut().write_all(&t.kept).with_context(failed)?;
                t.kept.clear();
                if n == 0 {
                    // (more than a block missing: the archive ends here, which the reader says at the next entry)
                    let fill = end.saturating_sub(t.at).min(511) as usize;
                    tb.get_mut().write_all(&[0; 512][..fill]).with_context(failed)?;
                    t.from = end;
                    break;
                }
                ctx.done = counter.get();
                ctx.emit(false);
            }
        }
        ctx.current = name;
        ctx.done = counter.get();
        ctx.emit(false);
    }
    ctx.done = old_len;
    if !owed.is_empty() {
        let mut left: HashMap<usize, Vec<Vec<u8>>> = HashMap::new();
        for (name, from) in owed {
            left.entry(from).or_default().push(name);
        }
        ctx.total = ctx.total.saturating_add(old_len);
        let read = Rc::new(Cell::new(0u64));
        let mut ar = tar::Archive::new(open(read.clone())?);
        for (i, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
            check(ctx)?;
            let mut e = e.and_then(crate::holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
            if let Some(names) = left.remove(&i) {
                let mut h = tar_keep(&mut tb, &mut e, &names[0], None)?;
                h.set_entry_type(tar::EntryType::Link);
                h.set_size(0);
                for name in &names[1..] {
                    tar_names(&mut tb, &mut h, name, Some(&names[0]))?;
                    tb.append(&h, io::empty())?;
                }
                ctx.current = String::from_utf8_lossy(&names[0]).into_owned();
            }
            ctx.done = old_len + read.get();
            ctx.emit(false);
            if left.is_empty() {
                break;
            }
        }
        anyhow::ensure!(left.is_empty(), crate::tr::tr("Tar okunamadı"));
        ctx.done = 2 * old_len;
    }
    for item in items {
        tar_put(&mut tb, item, ctx)?;
    }
    Ok((n_removed, tb.into_inner()?))
}

/// How many bytes of the archive the content of an entry takes. (the size of a file with holes counts the holes)
fn tar_stored<R: Read>(e: &mut tar::Entry<R>) -> io::Result<u64> {
    if !e.header().entry_type().is_gnu_sparse() {
        return Ok(e.size());
    }
    let record = e.pax_extensions()?.and_then(|mut all| all.find_map(|r| r.ok().filter(|r| r.key_bytes() == b"size")));
    match record.and_then(|r| r.value().ok()?.parse().ok()) {
        Some(size) => Ok(size),
        None => e.header().entry_size(),
    }
}

/// `new` as bytes: the parts of the path the edit left alone are taken from the old name, whose bytes its `text` does not have.
fn tar_renamed(old: &[u8], text: &str, new: &str) -> Vec<u8> {
    let old: Vec<&[u8]> = old.split(|b| *b == b'/').filter(|c| !c.is_empty() && *c != b".").collect();
    let parts: Vec<&str> = new.split('/').filter(|c| !c.is_empty()).collect();
    let text: Vec<&str> = text.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
    if old.len() != parts.len() || old.len() != text.len() {
        return new.as_bytes().to_vec();
    }
    let same = old.iter().zip(text).zip(&parts).map(|((old, text), new)| if text == *new { *old } else { new.as_bytes() });
    let mut name = same.collect::<Vec<_>>().join(&b'/');
    if new.ends_with('/') {
        name.push(b'/');
    }
    name
}

/// Puts a name, and what a link leads to, into `h`, the way [`tar::Builder`] does it. That one takes a `Path`, which on Windows cannot
/// hold a name that is not UTF-8.
pub(crate) fn tar_names<W: Write>(tb: &mut tar::Builder<W>, h: &mut tar::Header, name: &[u8], to: Option<&[u8]>) -> io::Result<()> {
    if let Some(u) = h.as_ustar_mut() {
        u.prefix = [0; 155];
    }
    let old = h.as_old_mut();
    let name = (&mut old.name, tar::EntryType::GNULongName, name);
    let to = to.map(|to| (&mut old.linkname, tar::EntryType::GNULongLink, to));
    for (field, long, value) in [Some(name), to].into_iter().flatten() {
        let fits = value.len().min(field.len());
        field.fill(0);
        field[..fits].copy_from_slice(&value[..fits]);
        if fits < value.len() {
            let mut l = tar::Header::new_gnu();
            l.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
            l.set_mode(0o644);
            l.set_uid(0);
            l.set_gid(0);
            l.set_mtime(0);
            l.set_size(value.len() as u64 + 1);
            l.set_entry_type(long);
            l.set_cksum();
            tb.append(&l, value.chain(&[0u8][..]))?;
        }
    }
    h.set_cksum();
    Ok(())
}

/// Writes an entry of the old tar under another name, a link with another target if there is one; the header it got.
fn tar_keep<W: Write, R: Read>(tb: &mut tar::Builder<W>, e: &mut crate::holes::Entry<R>, name: &[u8], to: Option<Vec<u8>>) -> Result<tar::Header> {
    let t = e.header().entry_type();
    let mut h = e.header().clone();
    let link = t.is_symlink() || t.is_hard_link();
    let to = to.or_else(|| if link { e.link_name_bytes().map(|to| to.into_owned()) } else { None });
    // the data is read whole, holes filled in, so the header has to say that size: the old one may hold another, or none
    // (a file over 8 GB has it in a record beside the header)
    if t.is_gnu_sparse() {
        h.set_entry_type(tar::EntryType::Regular);
        if let Some(g) = h.as_gnu_mut() {
            g.sparse.iter_mut().for_each(|s| (s.offset, s.numbytes) = ([0; 12], [0; 12]));
            (g.isextended, g.realsize) = ([0], [0; 12]);
        }
    }
    let size = if t.is_dir() || link { 0 } else { e.size() };
    h.set_size(size);
    tar_names(tb, &mut h, name, to.as_deref())?;
    tb.append(&h, e.take(size))?;
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use crate::{CompressOptions, Format, compress_with, extract_with, list_with, part_path};
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-edit2-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn opts(p: Option<&str>) -> Options {
        Options { password: p.map(|s| s.to_owned().into()), ..Default::default() }
    }

    /// proje/{a.txt, sub/b.txt, sub/deep/c.txt, empty/}
    fn build(format: Option<Format>, name: &str, pw: Option<&str>) -> (PathBuf, PathBuf) {
        let out = tmp("b");
        let root = out.join("proje");
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("a.txt"), b"merhaba").unwrap();
        fs::write(root.join("sub/b.txt"), b"ikinci").unwrap();
        fs::write(root.join("sub/deep/c.txt"), b"ucuncu").unwrap();
        let arch = out.join(name);
        match format {
            Some(format) => {
                let co = CompressOptions { password: pw.map(String::from), ..Default::default() };
                compress_with(&[root], &arch, format, 5, &co, &mut |_| {}, &|| false).unwrap();
            }
            None => {
                // tar.gz has no writer in the public API; build it directly
                let enc = flate2::write::GzEncoder::new(File::create(&arch).unwrap(), flate2::Compression::new(6));
                let mut tb = tar::Builder::new(enc);
                tb.append_dir_all("proje", &root).unwrap();
                tb.into_inner().unwrap().finish().unwrap();
            }
        }
        (out, arch)
    }

    /// A saved copy takes the place of the member it was taken from, again and again, and of nothing else: not of a member of
    /// another archive at the same path, and not where two members share the name.
    #[test]
    fn a_copy_goes_back_only_to_its_own_member() {
        let (out, arch) = build(Some(Format::Zip), "a.zip", None);
        let copy = out.join("b.txt");
        fs::write(&copy, b"first save, longer").unwrap();
        let was = std::sync::Mutex::new(member(&arch, "proje/sub/b.txt", &opts(None)).unwrap().expect("one file is there"));
        let put = |was: &std::sync::Mutex<Member>| put_back(&arch, &copy, was, &opts(None), &mut |_| {}, &|| false);
        let before = names(&arch, &opts(None));
        put(&was).unwrap();
        assert_eq!(names(&arch, &opts(None)).len(), before.len());
        assert_eq!(member(&arch, "proje/sub/b.txt", &opts(None)).unwrap().unwrap().size(), 18);
        fs::write(&copy, b"second").unwrap();
        put(&was).expect("the member it wrote itself is known");
        // another archive takes the path
        let (out2, other) = build(Some(Format::Zip), "a.zip", None);
        fs::write(out2.join("proje/sub/b.txt"), b"someone else's report").unwrap();
        fs::remove_file(&other).unwrap();
        compress_with(&[out2.join("proje")], &other, Format::Zip, 5, &CompressOptions::default(), &mut |_| {}, &|| false).unwrap();
        fs::copy(&other, &arch).unwrap();
        let bytes = fs::read(&arch).unwrap();
        let e = put(&was).unwrap_err();
        assert!(e.downcast_ref::<MemberChanged>().is_some(), "{e:#}");
        assert_eq!(fs::read(&arch).unwrap(), bytes, "nothing was written");
        // names that are not one file's alone
        let entry = |path: &str, is_dir| crate::ArchiveEntry { path: path.into(), size: 1, packed: 1, is_dir, modified_ms: 0, encrypted: false, is_link: false };
        assert!(member_among(&[entry("note.txt", false), entry("x", false)], "note.txt").is_some());
        assert!(member_among(&[entry("note.txt", false), entry("NOTE.TXT", false)], "note.txt").is_none());
        assert!(member_among(&[entry("note.txt", false), entry("note.txt/a", false)], "note.txt").is_none());
        assert!(member_among(&[entry("note.txt", true)], "note.txt").is_none());
        assert!(member_among(&[], "note.txt").is_none());
        let _ = fs::remove_dir_all(&out);
        let _ = fs::remove_dir_all(&out2);
    }

    /// The copy of `app 10:30.log` is `app 10_30.log` on Windows: a save of it takes the member's place and leaves its name.
    #[test]
    fn a_copy_with_another_name_goes_back_under_the_members_name() {
        let out = tmp("renamed-copy");
        let copy = out.join("app 10_30.log");
        let listed = ["logs/app 10:30.log", "logs/b.txt"];
        let zip = out.join("logs.zip");
        let mut w = zip::ZipWriter::new(File::create(&zip).unwrap());
        for name in listed {
            w.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"one").unwrap();
        }
        w.finish().unwrap();
        let tar = out.join("logs.tar.gz");
        let mut tb = tar::Builder::new(flate2::write::GzEncoder::new(File::create(&tar).unwrap(), flate2::Compression::new(6)));
        for name in listed {
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o644);
            tb.append_data(&mut h, name, &b"one"[..]).unwrap();
        }
        tb.into_inner().unwrap().finish().unwrap();
        for arch in [zip, tar] {
            let was = std::sync::Mutex::new(member(&arch, listed[0], &opts(None)).unwrap().expect("one file is there"));
            for text in ["first save", "the second one"] {
                fs::write(&copy, text).unwrap();
                put_back(&arch, &copy, &was, &opts(None), &mut |_| {}, &|| false).unwrap();
                assert_eq!(names(&arch, &opts(None)), listed, "{}", arch.display());
                assert_eq!(member(&arch, listed[0], &opts(None)).unwrap().unwrap().size(), text.len() as u64);
            }
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// `work.zip.part` beside `work.zip` is somebody's (a browser names an unfinished download so): an edit that works and one that
    /// fails both leave it.
    #[test]
    fn a_part_file_of_someone_else_stays() {
        let (out, arch) = build(Some(Format::Zip), "work.zip", None);
        let theirs = out.join("work.zip.part");
        fs::write(&theirs, b"a download").unwrap();
        delete(&arch, &["proje/a.txt".to_string()], &opts(None), &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(&theirs).unwrap(), b"a download");
        fs::write(&arch, b"not an archive").unwrap();
        assert!(delete(&arch, &["proje/sub/b.txt".to_string()], &opts(None), &mut |_| {}, &|| false).is_err());
        assert_eq!(fs::read(&theirs).unwrap(), b"a download");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 3, "nothing of ours is left");
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn an_edit_leaves_a_part_that_someone_else_is_still_writing() {
        for (format, name) in [(Some(Format::Zip), "a.zip"), (Some(Format::SevenZ), "a.7z"), (None, "a.tar.gz")] {
            let (out, arch) = build(format, name, None);
            let part = part_path(&arch);
            fs::write(&part, b"the other edit").unwrap();
            run_rename(&arch, "proje/a.txt", "done.txt", &opts(None)).unwrap();
            assert!(names(&arch, &opts(None)).contains(&"proje/done.txt".to_string()));
            assert_eq!(fs::read(&part).unwrap(), b"the other edit");
            assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
            let _ = fs::remove_dir_all(out);
        }
    }

    #[test]
    fn an_edit_keeps_the_original_archive_if_its_part_was_replaced() {
        let (out, arch) = build(Some(Format::Zip), "a.zip", None);
        let before = fs::read(&arch).unwrap();
        let part = part_path(&arch);
        // An older version takes the part for a leftover and starts another one at the same path.
        let mut changed = false;
        let edit = rename(&arch, "proje/a.txt", "done.txt", &opts(None), &mut |_| {
            if !changed {
                fs::rename(&part, out.join("first")).unwrap();
                fs::write(&part, b"second edit").unwrap();
                changed = true;
            }
        }, &|| false);
        assert!(changed && edit.is_err());
        assert_eq!(fs::read(&arch).unwrap(), before);
        assert_eq!(fs::read(&part).unwrap(), b"second edit");
        let _ = fs::remove_dir_all(out);
    }

    fn names(arch: &Path, o: &Options) -> Vec<String> {
        let mut v: Vec<String> = list_with(arch, o).unwrap().iter().map(|e| norm(&e.path).into_owned()).collect();
        v.sort();
        v
    }

    fn run_rename(arch: &Path, from: &str, to: &str, o: &Options) -> Result<EditStats> {
        rename(arch, from, to, o, &mut |_| {}, &|| false)
    }

    fn err(r: Result<EditStats>) -> String {
        format!("{:#}", r.unwrap_err())
    }

    #[test]
    fn an_edit_leaves_a_new_archive_at_the_same_path_alone() {
        let out = tmp("replaced");
        let arch = out.join("work.zip");
        let incoming = out.join("incoming.zip");
        for (path, data) in [(&arch, b"old"), (&incoming, b"new")] {
            let mut zw = zip::ZipWriter::new(File::create(path).unwrap());
            let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zw.start_file("a.txt", stored).unwrap();
            zw.write_all(data).unwrap();
            zw.finish().unwrap();
        }
        // A sync can keep the length and time of the file it replaces.
        let before = fs::metadata(&arch).unwrap();
        let newer = fs::read(&incoming).unwrap();
        assert_eq!(newer.len() as u64, before.len());
        File::options().write(true).open(&incoming).unwrap().set_modified(before.modified().unwrap()).unwrap();
        let part = part_path(&arch);
        let edit = rename(&arch, "a.txt", "b.txt", &opts(None), &mut |_| {
            if incoming.exists() {
                assert!(part.exists());
                fs::rename(&incoming, &arch).unwrap();
            }
        }, &|| false);
        assert!(!incoming.exists());
        assert!(edit.is_err(), "{edit:?}");
        assert_eq!(fs::read(&arch).unwrap(), newer);
        assert!(!part.exists());
        let _ = fs::remove_dir_all(out);
    }

    /// A second edit of the same archive waits for the first. Cancelling it leaves what the
    /// first one wrote. The archive keeps its old entries and gains the first file.
    #[test]
    fn two_edits_of_one_archive_do_not_mix() {
        let (out, arch) = build(Some(Format::Zip), "two.zip", None);
        let part = part_path(&arch);
        // Each edit stops once after its part file exists until the test lets it go on.
        let edit = |name: &'static str, cancel: bool| {
            let file = out.join(name);
            fs::write(&file, vec![b'x'; 200_000]).unwrap();
            let (arch, part) = (arch.clone(), part.clone());
            let ((started, has_started), (go, may_go)) = (mpsc::channel(), mpsc::channel::<()>());
            let t = std::thread::spawn(move || {
                let stopped = Cell::new(false);
                add(&arch, &[file], "", &opts(None), &mut |_| {}, &|| {
                    if !stopped.get() && part.exists() {
                        stopped.set(true);
                        let _ = started.send(());
                        let _ = may_go.recv();
                    }
                    cancel && stopped.get()
                })
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
            });
            (has_started, go, t)
        };
        let (a_started, a_go, a) = edit("a.bin", false);
        a_started.recv().unwrap();
        let (b_started, b_go, b) = edit("b.bin", true);
        let _ = b_started.recv_timeout(std::time::Duration::from_secs(3));
        a_go.send(()).unwrap();
        let a = a.join().unwrap();
        let _ = b_go.send(());
        let b = b.join().unwrap();
        assert_eq!(a, Ok(()));
        assert!(b.is_err(), "{b:?}");
        let n = names(&arch, &opts(None));
        assert!(n.contains(&"a.bin".to_string()), "{n:?}");
        assert!(n.contains(&"proje/a.txt".to_string()), "{n:?}");
        assert!(!n.contains(&"b.bin".to_string()), "{n:?}");
        let _ = fs::remove_dir_all(&out);
    }

    /// Waiting edits of one archive run in the order they came in. The third edit must not
    /// pass the second edit. A cancelled waiting edit leaves the queue and frees the next edit.
    #[test]
    fn waiting_edits_of_one_archive_keep_their_order() {
        let out = tmp("order");
        let arch = out.join("order.zip");
        fs::write(&arch, b"zip").unwrap();
        let key = fs::canonicalize(&arch).unwrap();
        #[cfg(windows)]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        let queued = |want: usize| {
            for _ in 0..200 {
                let queue = EDITING.lock().unwrap_or_else(|e| e.into_inner());
                let count = queue.iter().filter(|(path, _)| *path == key).count();
                drop(queue);
                if count == want {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("queue did not reach {want}");
        };
        let holder = Editing::wait(&arch, &|| false).unwrap();
        let (order_tx, order_rx) = mpsc::channel::<&'static str>();
        let waiter = |name: &'static str, cancel: std::sync::Arc<AtomicBool>| {
            let arch = arch.clone();
            let order_tx = order_tx.clone();
            std::thread::spawn(move || {
                let edit = Editing::wait(&arch, &move || cancel.load(Ordering::Relaxed));
                if edit.is_ok() {
                    let _ = order_tx.send(name);
                }
                edit.map(|_| ()).map_err(|e| format!("{e:#}"))
            })
        };
        let never = || std::sync::Arc::new(AtomicBool::new(false));
        let second = waiter("second", never());
        queued(2);
        let third = waiter("third", never());
        queued(3);
        drop(holder);
        assert_eq!(order_rx.recv().unwrap(), "second");
        assert_eq!(order_rx.recv().unwrap(), "third");
        assert_eq!(second.join().unwrap(), Ok(()));
        assert_eq!(third.join().unwrap(), Ok(()));

        let holder = Editing::wait(&arch, &|| false).unwrap();
        let cancel = never();
        let cancelled = waiter("cancelled", cancel.clone());
        queued(2);
        let next = waiter("next", never());
        queued(3);
        cancel.store(true, Ordering::Relaxed);
        queued(2);
        drop(holder);
        assert_eq!(order_rx.recv().unwrap(), "next");
        assert!(cancelled.join().unwrap().is_err());
        assert_eq!(next.join().unwrap(), Ok(()));
        let _ = fs::remove_dir_all(&out);
    }

    fn check_format(format: Option<Format>, name: &str) {
        let (out, arch) = build(format, name, None);
        let o = opts(None);
        // file
        let st = run_rename(&arch, "proje/a.txt", "z.txt", &o).unwrap();
        assert_eq!(st.renamed, 1);
        let n = names(&arch, &o);
        assert!(n.contains(&"proje/z.txt".to_string()) && !n.contains(&"proje/a.txt".to_string()), "{n:?}");
        // folder (with explicit dir entry and children)
        let st = run_rename(&arch, "proje/sub", "yeni", &o).unwrap();
        assert!(st.renamed >= 3, "{st:?}");
        let n = names(&arch, &o);
        assert!(n.contains(&"proje/yeni/deep/c.txt".to_string()), "{n:?}");
        assert!(!n.iter().any(|x| x.starts_with("proje/sub")), "{n:?}");
        // content intact after extraction
        let dest = out.join("x");
        extract_with(&arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("proje/yeni/deep/c.txt")).unwrap(), b"ucuncu");
        assert_eq!(fs::read(dest.join("proje/z.txt")).unwrap(), b"merhaba");
        // errors
        assert!(err(run_rename(&arch, "proje/z.txt", "YENI", &o)).contains("zaten var"));
        assert!(err(run_rename(&arch, "proje/yok.txt", "q", &o)).contains("Öğe bulunamadı"));
        for bad in ["", ".", "..", "a/b", r"a\b", "a:b", "a*", "a?", "a\"", "a<", "a>", "a|"] {
            assert!(err(run_rename(&arch, "proje/z.txt", bad, &o)).contains("Geçersiz ad"), "{bad}");
        }
        // case-only change is allowed
        run_rename(&arch, "proje/z.txt", "Z.txt", &o).unwrap();
        assert!(names(&arch, &o).contains(&"proje/Z.txt".to_string()));
        assert!(!part_path(&arch).exists());

        // create_dir
        create_dir(&arch, "proje", "klasor", &o, &mut |_| {}, &|| false).unwrap();
        create_dir(&arch, "proje/klasor", "ic", &o, &mut |_| {}, &|| false).unwrap();
        let n = names(&arch, &o);
        assert!(n.contains(&"proje/klasor".to_string()) && n.contains(&"proje/klasor/ic".to_string()), "{n:?}");
        let e = err(create_dir(&arch, "proje", "KLASOR", &o, &mut |_| {}, &|| false));
        assert!(e.contains("zaten var"), "{e}");
        let e = err(create_dir(&arch, "proje", "a/b", &o, &mut |_| {}, &|| false));
        assert!(e.contains("Geçersiz ad"), "{e}");
        let dest = out.join("y");
        extract_with(&arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
        assert!(dest.join("proje/klasor/ic").is_dir());
        let _ = fs::remove_dir_all(&out);
    }

    /// A ZIP may hold two files under one name (a tool that appends writes them), and both are listed: an edit kept one of them.
    #[test]
    fn an_edit_never_drops_one_of_two_files_of_the_same_name_in_a_zip() {
        let out = tmp("same-name");
        let arch = out.join("twice.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for name in ["log1.txt", "log2.txt", "other.txt"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(name.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        // (the writer refuses a name twice, so the second is renamed in its two headers)
        let mut bytes = fs::read(&arch).unwrap();
        let at: Vec<usize> = bytes.windows(8).enumerate().filter(|(_, w)| *w == b"log2.txt").map(|(i, _)| i).collect();
        for i in [at[0], at[at.len() - 1]] {
            bytes[i..i + 8].copy_from_slice(b"log1.txt");
        }
        fs::write(&arch, &bytes).unwrap();
        let all = ["log1.txt", "log1.txt", "other.txt"];
        assert_eq!(names(&arch, &opts(None)), all);
        let deleted = delete(&arch, &["other.txt".to_string()], &opts(None), &mut |_| {}, &|| false);
        assert_eq!((names(&arch, &opts(None)), deleted.is_err()), (all.map(String::from).to_vec(), true));
        assert!(run_rename(&arch, "other.txt", "else.txt", &opts(None)).is_err());
        assert_eq!(fs::read(&arch).unwrap(), bytes, "nothing was written");
        // the two can still be taken out, which leaves an archive that can be edited
        delete(&arch, &["log1.txt".to_string()], &opts(None), &mut |_| {}, &|| false).unwrap();
        run_rename(&arch, "other.txt", "else.txt", &opts(None)).unwrap();
        assert_eq!(names(&arch, &opts(None)), ["else.txt"]);
        let _ = fs::remove_dir_all(&out);
    }

    /// The comment of a ZIP is not part of any entry: every edit dropped it.
    #[test]
    fn an_edit_keeps_the_comment_of_a_zip() {
        let (out, arch) = build(None, "c.tar.gz", None);
        fs::remove_file(&arch).unwrap();
        let arch = out.join("c.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for name in ["a.txt", "b.txt"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(b"x").unwrap();
        }
        zw.set_comment("Licence: see a.txt").unwrap();
        zw.finish().unwrap();
        let comment = || zip::ZipArchive::new(File::open(&arch).unwrap()).unwrap().comment().to_vec();
        run_rename(&arch, "a.txt", "c.txt", &opts(None)).unwrap();
        assert_eq!(comment(), b"Licence: see a.txt");
        delete(&arch, &["b.txt".to_string()], &opts(None), &mut |_| {}, &|| false).unwrap();
        assert_eq!(comment(), b"Licence: see a.txt");
        assert_eq!(names(&arch, &opts(None)), ["c.txt"]);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn replace_keeps_archive_members_that_differ_only_in_case() {
        let out = tmp("replace-case");
        let arch = out.join("both.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for (name, data) in [("README.txt", "first"), ("Readme.txt", "replace"), ("docs/old", "keep"), ("Docs/old", "stays"), ("docs/fresh", "keep too"), ("Docs/fresh", "replace")] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(data.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        let sources = [out.join("Readme.txt"), out.join("Docs")];
        fs::write(&sources[0], b"new").unwrap();
        fs::create_dir(&sources[1]).unwrap();
        fs::write(sources[1].join("fresh"), b"added").unwrap();
        let o = opts(None);
        let clashes = add_clashes(&arch, &sources, "", &o).unwrap();
        assert_eq!(clashes[0].1.size, 7, "the exact file is shown in the question");
        assert_eq!(clashes[1].1.path, "Docs");
        let st = add_with(&arch, &sources, "", &o, &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.removed, 2);
        let mut za = zip::ZipArchive::new(File::open(&arch).unwrap()).unwrap();
        for (name, data) in [("README.txt", "first"), ("Readme.txt", "new"), ("docs/old", "keep"), ("Docs/old", "stays"), ("docs/fresh", "keep too"), ("Docs/fresh", "added")] {
            let mut text = String::new();
            za.by_name(name).unwrap().read_to_string(&mut text).unwrap();
            assert_eq!(text, data, "{name}");
        }
        drop(za);
        let _ = fs::remove_dir_all(&out);
    }

    /// PowerShell 5.1's Compress-Archive and older .NET write `\` in names, an empty folder's `\` at its end.
    #[test]
    fn a_renamed_folder_entry_written_with_backslashes_stays_a_folder() {
        let out = tmp("backslash");
        let arch = out.join("windows.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for name in ["work\\report.txt", "work\\drafts_"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        }
        zw.finish().unwrap();
        // (the writer turns a `\` at the end into a folder of its own, so it is put into the two headers afterwards)
        let mut bytes = fs::read(&arch).unwrap();
        let at: Vec<usize> = bytes.windows(12).enumerate().filter(|(_, w)| *w == b"work\\drafts_").map(|(i, _)| i).collect();
        for i in at {
            bytes[i + 11] = b'\\';
        }
        fs::write(&arch, &bytes).unwrap();
        let folders = || -> Vec<(String, bool)> {
            let mut v: Vec<_> = list_with(&arch, &opts(None)).unwrap().into_iter().map(|e| (norm(&e.path).into_owned(), e.is_dir)).collect();
            v.sort();
            v
        };
        assert_eq!(folders(), [("work/drafts".to_string(), true), ("work/report.txt".to_string(), false)]);
        run_rename(&arch, "work", "done", &opts(None)).unwrap();
        assert_eq!(folders(), [("done/drafts".to_string(), true), ("done/report.txt".to_string(), false)]);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn replacing_a_file_keeps_the_folder_of_the_same_name() {
        let out = tmp("replace-file");
        let arch = out.join("both.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        zw.add_directory("Photos/", zip::write::SimpleFileOptions::default()).unwrap();
        for (name, data) in [("Photos", "old"), ("Photos/one.jpg", "keep"), ("Photos/Trip/two.jpg", "keep too")] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(data.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        let sources = [out.join("Photos")];
        fs::write(&sources[0], b"new").unwrap();
        let o = opts(None);
        let clashes = add_clashes(&arch, &sources, "", &o).unwrap();
        assert!(!clashes[0].1.is_dir);
        let st = add_with(&arch, &sources, "", &o, &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.removed, 1);
        let mut za = zip::ZipArchive::new(File::open(&arch).unwrap()).unwrap();
        assert!(za.by_name("Photos/").unwrap().is_dir());
        for (name, data) in [("Photos", "new"), ("Photos/one.jpg", "keep"), ("Photos/Trip/two.jpg", "keep too")] {
            let mut text = String::new();
            za.by_name(name).unwrap().read_to_string(&mut text).unwrap();
            assert_eq!(text, data, "{name}");
        }
        drop(za);
        let _ = fs::remove_dir_all(&out);
    }

    fn archives_with_shared_names(out: &Path) {
        let files = ["Photos", "Photos/Trip/one.jpg", "Empty", "Notes", "notes/keep.txt", "Old/remove.txt"];
        let mut zw = zip::ZipWriter::new(File::create(out.join("both.zip")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zw.add_directory("Empty/", options).unwrap();
        let mut sw = sevenz_rust2::ArchiveWriter::create(out.join("both.7z")).unwrap();
        let empty = sevenz_rust2::ArchiveEntry::from_path(out, "Empty".to_string());
        sw.push_archive_entry::<&[u8]>(empty, None).unwrap();
        let mut tar = tar_entry(tar::Header::new_gnu(), tar::EntryType::Directory, b"Empty", b"");
        for name in files {
            zw.start_file(name, options).unwrap();
            zw.write_all(name.as_bytes()).unwrap();
            sw.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(name), Some(name.as_bytes())).unwrap();
            tar.extend(tar_entry(tar::Header::new_gnu(), tar::EntryType::Regular, name.as_bytes(), name.as_bytes()));
        }
        zw.finish().unwrap();
        sw.finish().unwrap();
        tar.extend([0; 1024]);
        fs::write(out.join("both.tar"), tar).unwrap();
    }

    #[test]
    fn deleting_a_name_shared_by_a_file_and_folder_leaves_the_archive_alone() {
        let out = tmp("delete-shared-name");
        archives_with_shared_names(&out);
        for ext in ["zip", "7z", "tar"] {
            let arch = out.join(format!("both.{ext}"));
            let before = fs::read(&arch).unwrap();
            for name in ["Photos", "Empty"] {
                let paths = ["Notes".to_owned(), name.to_owned()];
                let error = err(delete(&arch, &paths, &opts(None), &mut |_| {}, &|| false));
                assert!(error.contains(name), "{ext}: {error}");
                assert_eq!(fs::read(&arch).unwrap(), before);
                assert!(!part_path(&arch).exists());
            }
            assert_eq!(run_delete(&arch, &["Notes", "Old"]).removed, 2);
            let kept = list_with(&arch, &opts(None)).unwrap();
            assert!(kept.iter().any(|e| e.path == "notes/keep.txt"));
            assert!(kept.iter().any(|e| e.path == "Photos/Trip/one.jpg"));
        }
        let _ = fs::remove_dir_all(out);
    }

    #[test]
    fn renaming_a_name_shared_by_a_file_and_folder_leaves_the_archive_alone() {
        let out = tmp("rename-shared-name");
        archives_with_shared_names(&out);
        for ext in ["zip", "7z", "tar"] {
            let arch = out.join(format!("both.{ext}"));
            let before = fs::read(&arch).unwrap();
            for name in ["Photos", "Empty"] {
                let error = err(run_rename(&arch, name, "Saved", &opts(None)));
                assert!(error.contains(name), "{ext}: {error}");
                assert_eq!(fs::read(&arch).unwrap(), before);
                assert!(!part_path(&arch).exists());
            }
            assert_eq!(run_rename(&arch, "Notes", "Draft", &opts(None)).unwrap().renamed, 1);
            let kept = list_with(&arch, &opts(None)).unwrap();
            assert!(kept.iter().any(|e| e.path == "Draft"));
            assert!(kept.iter().any(|e| e.path == "notes/keep.txt"));
            assert!(kept.iter().any(|e| e.path == "Photos/Trip/one.jpg"));
        }
        let _ = fs::remove_dir_all(out);
    }

    /// "Replace" for a folder took everything out of the archive that the old folder held.
    #[test]
    fn a_folder_that_replaces_one_in_an_archive_goes_into_it() {
        for ext in ["zip", "7z", "tar", "tar.gz"] {
            let out = tmp(&format!("replace-folder-{}", ext.replace('.', "-")));
            let arch = out.join(format!("backup.{ext}"));
            let write = |rel: &str, text: &str| {
                let p = out.join(rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, text).unwrap();
            };
            let o = opts(None);
            let read = || -> Vec<(String, String)> {
                let dest = tmp("replace-folder-out");
                extract_with(&arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
                let mut all: Vec<_> = collect(&[dest.join("Photos")], &[]).unwrap().into_iter()
                    .filter(|i| !i.is_dir)
                    .map(|i| (i.name.strip_prefix("Photos/").unwrap().to_string(), fs::read_to_string(&i.path).unwrap()))
                    .collect();
                all.sort();
                let _ = fs::remove_dir_all(&dest);
                all
            };
            let is = |want: &[(&str, &str)]| {
                let want: Vec<(String, String)> = want.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect();
                assert_eq!(read(), want, "{ext}");
            };
            // what the archive has: "note" is a file there, "pic.txt" and "thing" are folders
            for (rel, text) in [("1.jpg", "old"), ("2.jpg", "old"), ("Edited/1.jpg", "old"), ("Edited/3.jpg", "old"), ("note", "old"), ("pic.txt/x", "old"), ("thing/x", "old")] {
                write(&format!("old/Photos/{rel}"), text);
            }
            if let Some(tar) = ext.strip_prefix("tar") {
                // (folders with no entries of their own, as many programs write them)
                let f = File::create(&arch).unwrap();
                let w: Box<dyn Write> = if tar.is_empty() { Box::new(f) } else { Box::new(flate2::write::GzEncoder::new(f, flate2::Compression::new(3))) };
                let mut tb = tar::Builder::new(w);
                for i in collect(&[out.join("old/Photos")], &[]).unwrap().iter().filter(|i| !i.is_dir) {
                    tb.append_path_with_name(&i.path, &i.name).unwrap();
                }
                tb.into_inner().unwrap().flush().unwrap();
            } else {
                let format = if ext == "7z" { Format::SevenZ } else { Format::Zip };
                crate::compress(&[out.join("old/Photos")], &arch, format, 5, &mut |_| {}, &|| false).unwrap();
            }
            for (rel, text) in [("2.JPG", "new"), ("4.jpg", "new"), ("EDITED/3.jpg", "new"), ("EDITED/More/5.jpg", "new"), ("note/y", "new"), ("pic.txt", "new"), ("thing", "new")] {
                write(&format!("new/Photos/{rel}"), text);
            }
            // the first free number is the name of another added one, which comes later ("thing") or came before ("pic.txt")
            for rel in ["note (2)/z", "pic (2).txt", "thing (2)"] {
                write(&format!("new/Photos/{rel}"), "new 2");
            }
            let src = [out.join("new/Photos")];
            let put = |taken: crate::Taken, stop_at: u32| {
                let asked = Cell::new(0);
                add_with(&arch, &src, "", &o, &|_| taken.clone(), &mut |_| {}, &|| asked.replace(asked.get() + 1) >= stop_at)
            };
            let before = fs::read(&arch).unwrap();
            // skipped, or stopped on the way: the archive stays as it was
            put(crate::Taken::Skip, u32::MAX).unwrap();
            assert!(put(crate::Taken::Replace, 4).unwrap_err().is::<Cancelled>());
            assert_eq!(fs::read(&arch).unwrap(), before, "{ext}");
            let st = put(crate::Taken::Replace, u32::MAX).unwrap();
            assert_eq!((st.removed, st.renamed), (2, 3), "{ext}: {st:?}");
            is(&[
                ("1.jpg", "old"), ("2.JPG", "new"), ("4.jpg", "new"), ("Edited/1.jpg", "old"), ("Edited/3.jpg", "new"), ("Edited/More/5.jpg", "new"),
                ("note", "old"), ("note (2)/z", "new 2"), ("note (3)/y", "new"), ("pic (2).txt", "new 2"), ("pic (3).txt", "new"), ("pic.txt/x", "old"),
                ("thing (2)", "new 2"), ("thing (3)", "new"), ("thing/x", "old"),
            ]);
            // an archive's own spelling of a folder is kept, so there are not two of them
            assert!(list_with(&arch, &o).unwrap().iter().all(|e| !e.path.contains("EDITED")), "{ext}");
            // both kept: beside it, as before
            assert_eq!(put(crate::Taken::KeepBoth, u32::MAX).unwrap().renamed, 1);
            assert_eq!(read().len(), 15, "{ext}");
            assert!(list_with(&arch, &o).unwrap().iter().any(|e| norm(&e.path) == "Photos (2)/EDITED/3.jpg"), "{ext}");
            // a file never takes a folder's place, nor a folder a file's
            write("list", "old");
            write("odd/Photos", "new");
            write("odd/list/z", "new");
            add(&arch, &[out.join("list")], "", &o, &mut |_| {}, &|| false).unwrap();
            let odd = [out.join("odd/Photos"), out.join("odd/list")];
            let st = add_with(&arch, &odd, "", &o, &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
            assert_eq!((st.removed, st.renamed), (0, 2), "{ext}: {st:?}");
            assert_eq!(read().len(), 15, "{ext}");
            let now: Vec<String> = list_with(&arch, &o).unwrap().iter().map(|e| norm(&e.path).into_owned()).collect();
            assert!(["Photos (3)", "list", "list (2)/z"].iter().all(|p| now.iter().any(|n| n == p)), "{ext}: {now:?}");
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn edit_zip() {
        check_format(Some(Format::Zip), "t.zip");
    }
    /// The archive is written anew by every edit: one only its owner could read was readable by everyone after the first.
    #[cfg(unix)]
    #[test]
    fn an_edit_keeps_who_may_read_the_archive() {
        use std::os::unix::fs::PermissionsExt;
        for (format, name) in [(Format::Zip, "p.zip"), (Format::SevenZ, "p.7z"), (Format::TarZst, "p.tar.zst")] {
            let (out, arch) = build(Some(format), name, None);
            for mode in [0o600, 0o640] {
                fs::set_permissions(&arch, fs::Permissions::from_mode(mode)).unwrap();
                create_dir(&arch, "", &format!("new{mode}"), &opts(None), &mut |_| {}, &|| false).unwrap();
                assert_eq!(fs::metadata(&arch).unwrap().permissions().mode() & 0o777, mode, "{name}");
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn edit_7z() {
        check_format(Some(Format::SevenZ), "t.7z");
    }
    /// `link.zip` on the desktop leads to an archive elsewhere: the edit changes that archive, and the link stays one.
    #[cfg(unix)]
    #[test]
    fn an_edit_through_a_link_changes_the_real_archive() {
        let (out, arch) = build(Some(Format::Zip), "real.zip", None);
        fs::create_dir(out.join("desk")).unwrap();
        let link = out.join("desk/link.zip");
        std::os::unix::fs::symlink("../real.zip", &link).unwrap();
        run_rename(&link, "proje/a.txt", "z.txt", &opts(None)).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(names(&arch, &opts(None)).contains(&"proje/z.txt".to_string()));
        assert_eq!(names(&link, &opts(None)), names(&arch, &opts(None)));
        assert!(!part_path(&arch).exists() && !part_path(&link).exists());
        let _ = fs::remove_dir_all(&out);
    }

    /// The archive `name` with this tar in it.
    fn tar_file(name: &str, raw: &[u8]) -> PathBuf {
        let arch = tmp("tar").join(name);
        let bytes = match kind_of(&arch).unwrap() {
            Kind::Tar => raw.to_vec(),
            Kind::TarGz => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
                e.write_all(raw).unwrap();
                e.finish().unwrap()
            }
            Kind::TarZst => zstd::encode_all(raw, 3).unwrap(),
            Kind::TarXz => {
                let mut e = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(5)).unwrap();
                e.write_all(raw).unwrap();
                e.finish().unwrap()
            }
            _ => {
                let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::new(6));
                e.write_all(raw).unwrap();
                e.finish().unwrap()
            }
        };
        fs::write(&arch, bytes).unwrap();
        arch
    }

    fn tar_bytes(arch: &Path) -> Vec<u8> {
        let mut raw = Vec::new();
        open_stream(kind_of(arch).unwrap(), arch, Rc::default()).unwrap().read_to_end(&mut raw).unwrap();
        raw
    }

    fn run_delete(arch: &Path, paths: &[&str]) -> EditStats {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        delete(arch, &paths, &opts(None), &mut |_| {}, &|| false).unwrap()
    }

    /// One entry of a tar as it lies in the archive. The name goes into the header as these bytes.
    fn tar_entry(mut h: tar::Header, t: tar::EntryType, name: &[u8], data: &[u8]) -> Vec<u8> {
        h.set_entry_type(t);
        h.as_old_mut().name[..name.len()].copy_from_slice(name);
        h.set_mode(0o640);
        h.set_mtime(1_600_000_000);
        h.set_size(data.len() as u64);
        h.set_cksum();
        let mut raw = [&h.as_bytes()[..], data].concat();
        raw.resize(raw.len().next_multiple_of(512), 0);
        raw
    }

    /// The names of old Linux archives are not UTF-8. Any edit wrote "\u{fffd}" for their letters, in entries it had nothing to do with:
    /// the names were lost, and two of them could become one, of which only the last file came out.
    #[test]
    fn an_edit_of_a_tar_leaves_the_other_entries_byte_for_byte() {
        use tar::EntryType as T;
        let (gnu, ustar) = (tar::Header::new_gnu, tar::Header::new_ustar);
        let old_name = |n: usize| [&b"long/".repeat(n)[..], b"\xb1.txt"].concat();
        let mut link = gnu();
        link.as_old_mut().linkname[..5].copy_from_slice(b"to\xea/x");
        let mut owner = ustar();
        owner.set_uid(1000);
        owner.set_username("someone").unwrap();
        // four parts in the header, one in a block of its own, holes between them
        let mut sparse = gnu();
        let part = |offset: usize, len: usize| [format!("{offset:011o}\0"), format!("{len:011o}\0")].concat().into_bytes();
        let g = sparse.as_gnu_mut().unwrap();
        for (i, s) in g.sparse.iter_mut().enumerate() {
            s.offset.copy_from_slice(&part(i * 1024, 512)[..12]);
            s.numbytes.copy_from_slice(&part(0, 512)[12..]);
        }
        g.isextended = [1];
        g.realsize.copy_from_slice(&part(4101, 0)[..12]);
        let mut holes = tar_entry(sparse, T::GNUSparse, b"holes.bin", &[7; 2053]);
        let mut more = part(4096, 5);
        more.resize(512, 0);
        holes.splice(512..512, more);
        let entries: Vec<(&str, Vec<u8>)> = vec![
            ("", tar_entry(ustar(), T::XGlobalHeader, b"pax_global_header", b"19 comment=abcdefg\n")),
            ("a.txt", tar_entry(gnu(), T::Regular, b"a.txt", b"other")),
            ("picture", tar_entry(gnu(), T::Regular, b"zdj\xeacie.txt", b"first")),
            ("folder", tar_entry(gnu(), T::Directory, b"d\xb1/", b"")),
            (
                "long",
                [
                    tar_entry(gnu(), T::GNULongName, b"././@LongLink", &[&old_name(30)[..], b"\0"].concat()),
                    tar_entry(gnu(), T::Regular, &old_name(30)[..100], b"long"),
                ]
                .concat(),
            ),
            ("link", tar_entry(link, T::Symlink, b"link", b"")),
            ("holes.bin", holes),
            (
                "pax",
                [
                    tar_entry(ustar(), T::XHeader, b"PaxHeaders/p", b"14 path=pax/\xb1\n22 mtime=1600000000.5\n25 SCHILY.xattr.user.a=b\n"),
                    tar_entry(owner, T::Regular, b"p", &[b'p'; 600]),
                ]
                .concat(),
            ),
            // the holes of a pax tar: the pieces, with a list of them in front, and the name in a record
            (
                "disk.img",
                [
                    tar_entry(
                        ustar(),
                        T::XHeader,
                        b"PaxHeaders/d",
                        b"22 GNU.sparse.major=1\n22 GNU.sparse.minor=0\n28 GNU.sparse.name=disk.img\n28 GNU.sparse.realsize=6000\n",
                    ),
                    tar_entry(ustar(), T::Regular, b"GNUSparseFile.1/disk.img", &[&b"1\n0\n5\n"[..], &[0; 506], b"piece"].concat()),
                ]
                .concat(),
            ),
            ("pipe", tar_entry(gnu(), T::Fifo, b"pipe", b"")),
        ];
        let shown = |raw: &[u8]| super::super::names::TarNames::default().name(raw);
        let (picture, folder) = (shown(b"zdj\xeacie.txt"), shown(b"d\xb1/"));
        let tar_of = |entries: &[&[u8]]| [&entries.concat()[..], &[0; 1024]].concat();
        let all: Vec<&[u8]> = entries.iter().map(|(_, e)| &e[..]).collect();
        for ext in ["tar", "tar.gz", "tar.zst", "tar.xz", "tar.bz2"] {
            let arch = tar_file(&format!("a.{ext}"), &tar_of(&all));
            run_rename(&arch, "a.txt", "b.txt", &opts(None)).unwrap();
            let renamed = tar_entry(gnu(), T::Regular, b"b.txt", b"other");
            let mut now = all.clone();
            now[1] = &renamed;
            assert!(tar_bytes(&arch) == tar_of(&now), "{ext} rename");
            // each of them goes alone
            for (i, (name, _)) in entries.iter().enumerate().skip(1) {
                let arch = tar_file(&format!("a.{ext}"), &tar_of(&all));
                let path = match *name {
                    "picture" => picture.as_str(),
                    "folder" => folder.as_str(),
                    name => name,
                };
                assert_eq!(run_delete(&arch, &[path]).removed, 1, "{ext} {name}");
                let mut now = all.clone();
                now.remove(i);
                assert!(tar_bytes(&arch) == tar_of(&now), "{ext} delete {name}");
            }
            let arch = tar_file(&format!("a.{ext}"), &tar_of(&all));
            let new = arch.with_file_name("new.txt");
            fs::write(&new, "new").unwrap();
            add(&arch, &[new], "", &opts(None), &mut |_| {}, &|| false).unwrap();
            let (raw, old) = (tar_bytes(&arch), all.concat());
            assert!(raw.starts_with(&old) && raw.len() == old.len() + 1024 + 1024, "{ext} add");
        }
        // the list does not show a pipe: the file added under its name takes its place
        let arch = tar_file("a.tar", &tar_of(&all));
        let new = arch.with_file_name("pipe");
        fs::write(&new, "new").unwrap();
        assert_eq!(add(&arch, &[new], "", &opts(None), &mut |_| {}, &|| false).unwrap().renamed, 0);
        assert_eq!(tar_bytes(&arch).len(), tar_of(&all).len() - 512 + 1024);
        // a file with holes under another name is the whole file
        for name in ["holes.bin", "disk.img"] {
            let was = list_with(&arch, &opts(None)).unwrap().iter().find(|e| e.path == name).unwrap().size;
            run_rename(&arch, name, "whole", &opts(None)).unwrap();
            let raw = tar_bytes(&arch);
            let mut ar = tar::Archive::new(&raw[..]);
            let mut e = ar.entries().unwrap().map(|e| e.unwrap()).find(|e| &*e.path_bytes() == b"whole").unwrap();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            assert!(e.header().entry_type().is_file() && data.len() as u64 == was, "{name}: {} of {was}", data.len());
            run_delete(&arch, &["whole"]);
        }
    }

    /// Of a renamed folder only its own name changes, whatever letters the names in it have.
    #[test]
    fn renaming_a_folder_of_a_tar_keeps_the_names_in_it() {
        use tar::EntryType as T;
        let gnu = tar::Header::new_gnu;
        let long = [&b"l\xf3/".repeat(40)[..], b"x"].concat();
        let raw = [
            tar_entry(gnu(), T::Directory, b"./p\xb1/", b""),
            tar_entry(gnu(), T::Regular, b"./p\xb1/zdj\xeacie", b"first"),
            tar_entry(gnu(), T::Regular, b"./p\xb1/zdj\xb1cie", b"second"),
            tar_entry(gnu(), T::GNULongName, b"././@LongLink", &[&b"p\xb1/"[..], &long[..], b"\0"].concat()),
            tar_entry(gnu(), T::Regular, b"cut", b"long"),
            vec![0; 1024],
        ]
        .concat();
        let arch = tar_file("a.tar", &raw);
        run_rename(&arch, &super::super::names::TarNames::default().name(b"p\xb1"), "ż", &opts(None)).unwrap();
        let raw = tar_bytes(&arch);
        let mut ar = tar::Archive::new(&raw[..]);
        let names: Vec<Vec<u8>> = ar.entries().unwrap().map(|e| e.unwrap().path_bytes().into_owned()).collect();
        let name = |rest: &[u8]| ["ż/".as_bytes(), rest].concat();
        assert_eq!(names, [name(b""), name(b"zdj\xeacie"), name(b"zdj\xb1cie"), name(&long)]);
    }

    /// Two names that are not UTF-8 were one in the list ("M\u{fffd}ller"), and deleting that one deleted both files.
    #[test]
    fn two_old_names_of_a_tar_are_two_files() {
        use tar::EntryType as T;
        let gnu = tar::Header::new_gnu;
        let raw = [
            tar_entry(gnu(), T::Regular, b"M\xf6ller", b"one"),
            tar_entry(gnu(), T::Regular, b"M\xfcller", b"two"),
            tar_entry(gnu(), T::Regular, "Müller".as_bytes(), b"three"),
            tar_entry(gnu(), T::Regular, b"\xf6/x", b"four"),
            tar_entry(gnu(), T::Regular, b"\xfc/x", b"five"),
            vec![0; 1024],
        ]
        .concat();
        let o = opts(None);
        let list = |arch: &Path| -> Vec<String> { list_with(arch, &o).unwrap().into_iter().map(|e| e.path).collect() };
        let read = |arch: &Path, only: Option<&str>| -> Vec<String> {
            let dest = tmp("old-names");
            let o = Options { only: only.map(|n| vec![n.to_string()]).unwrap_or_default(), ..Default::default() };
            extract_with(arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
            let files = collect(&[dest.clone()], &[]).unwrap();
            let mut all: Vec<String> = files.iter().filter(|i| !i.is_dir).map(|i| fs::read_to_string(&i.path).unwrap()).collect();
            all.sort();
            let _ = fs::remove_dir_all(&dest);
            all
        };
        for ext in ["tar", "tar.gz"] {
            let arch = tar_file(&format!("a.{ext}"), &raw);
            let names = list(&arch);
            assert_eq!(names.iter().collect::<HashSet<_>>().len(), 5, "{names:?}");
            assert_eq!(read(&arch, None), ["five", "four", "one", "three", "two"]);
            // each one alone comes out, and goes
            for (name, text) in names.iter().zip(["one", "two", "three", "four", "five"]) {
                assert_eq!(read(&arch, Some(name)), [text]);
                let copy = arch.with_file_name(format!("b.{ext}"));
                fs::copy(&arch, &copy).unwrap();
                assert_eq!(run_delete(&copy, &[name]).removed, 1, "{name}");
                let left = read(&copy, None);
                assert!(left.len() == 4 && !left.iter().any(|t| t == text), "{name}: {left:?}");
            }
            // a new name for one leaves the bytes of the others
            run_rename(&arch, &names[1], "new", &o).unwrap();
            let raw = tar_bytes(&arch);
            let mut ar = tar::Archive::new(&raw[..]);
            let now: Vec<Vec<u8>> = ar.entries().unwrap().map(|e| e.unwrap().path_bytes().into_owned()).collect();
            assert_eq!(now, [&b"M\xf6ller"[..], b"new", "Müller".as_bytes(), b"\xf6/x", b"\xfc/x"]);
        }
    }

    /// A tar as Linux writes it: a member is `name=content`, or `name>target` for a hard link (one more name of that file).
    fn tar_with(name: &str, members: &[&str]) -> PathBuf {
        let mut tb = tar::Builder::new(Vec::new());
        for m in members {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_mtime(1_600_000_000);
            if let Some((name, to)) = m.split_once('>') {
                h.set_entry_type(tar::EntryType::Link);
                h.set_size(0);
                tb.append_link(&mut h, name, to).unwrap();
            } else {
                let (name, data) = m.split_once('=').unwrap();
                h.set_size(data.len() as u64);
                if name.starts_with("./") {
                    // (the builder leaves the "./" out)
                    h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
                    h.set_cksum();
                    tb.append(&h, data.as_bytes()).unwrap();
                } else {
                    tb.append_data(&mut h, name, data.as_bytes()).unwrap();
                }
            }
        }
        tar_file(name, &tb.into_inner().unwrap())
    }

    /// The members of a tar in the words of [`tar_with`].
    fn tar_members(arch: &Path) -> Vec<String> {
        let mut ar = tar::Archive::new(open_stream(kind_of(arch).unwrap(), arch, Rc::default()).unwrap());
        ar.entries()
            .unwrap()
            .map(|e| {
                let mut e = e.unwrap();
                let name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
                if e.header().entry_type().is_hard_link() {
                    return format!("{name}>{}", String::from_utf8_lossy(&e.link_name_bytes().unwrap()));
                }
                let mut data = String::new();
                e.read_to_string(&mut data).unwrap();
                format!("{name}={data}")
            })
            .collect()
    }

    /// The other name of a renamed file went on leading to the old one, which is not there any more, and did not come out.
    #[test]
    fn a_renamed_file_in_a_tar_keeps_its_other_names() {
        for ext in ["tar", "tar.gz", "tar.zst", "tar.xz", "tar.bz2"] {
            let arch = tar_with(&format!("a.{ext}"), &["x.txt=one", "y.txt>x.txt", "z.txt>y.txt"]);
            run_rename(&arch, "x.txt", "new.txt", &opts(None)).unwrap();
            assert_eq!(tar_members(&arch), ["new.txt=one", "y.txt>new.txt", "z.txt>y.txt"], "{ext}");
            let _ = fs::remove_dir_all(arch.parent().unwrap());
        }
        // a folder: the names in it and the names outside; a name of the same start is another folder's
        let arch = tar_with("a.tar", &["p/x=one", "p/y>p/x", "q/z>p/x", "p2/x=two", "q/w>p2/x", "q/v>p/y", "q/a=three"]);
        run_rename(&arch, "p", "new", &opts(None)).unwrap();
        assert_eq!(tar_members(&arch), ["new/x=one", "new/y>new/x", "q/z>new/x", "p2/x=two", "q/w>p2/x", "q/v>new/y", "q/a=three"]);
        // the folder of the other name only
        run_rename(&arch, "q", "r", &opts(None)).unwrap();
        assert_eq!(tar_members(&arch), ["new/x=one", "new/y>new/x", "r/z>new/x", "p2/x=two", "r/w>p2/x", "r/v>new/y", "r/a=three"]);
        let _ = fs::remove_dir_all(arch.parent().unwrap());
    }

    /// A tar holds a file with two names once. With its first name went the content, though the other name stayed in the archive.
    #[test]
    fn a_file_deleted_from_a_tar_stays_under_its_other_names() {
        for ext in ["tar", "tar.gz", "tar.zst", "tar.xz", "tar.bz2"] {
            let arch = tar_with(&format!("a.{ext}"), &["p/x=one", "b=two", "y>p/x", "z>p/x", "w>y", "c>b"]);
            assert_eq!(run_delete(&arch, &["p/x"]).removed, 1);
            assert_eq!(tar_members(&arch), ["b=two", "c>b", "w=one", "y>w", "z>w"], "{ext}");
            let out = arch.with_file_name("out");
            let st = extract_with(&arch, &out, &opts(None), &mut |_| {}, &|| false).unwrap();
            assert_eq!((st.files, st.skipped), (5, 0));
            for (name, data) in [("b", "two"), ("c", "two"), ("w", "one"), ("y", "one"), ("z", "one")] {
                assert_eq!(fs::read_to_string(out.join(name)).unwrap(), data, "{ext} {name}");
            }
            let _ = fs::remove_dir_all(arch.parent().unwrap());
        }
        // its folder, with one of the other names in it
        let arch = tar_with("a.tar", &["p/x=one", "p/y>p/x", "q/z>p/y", "q/a=two"]);
        run_delete(&arch, &["p"]);
        assert_eq!(tar_members(&arch), ["q/a=two", "q/z=one"]);
        // only the name in the middle: the last one leads to the file itself
        let arch = tar_with("a.tar", &["x=one", "p/y>x", "p/a=two", "z>p/y"]);
        run_delete(&arch, &["p"]);
        assert_eq!(tar_members(&arch), ["x=one", "z>x"]);
        // every name of it
        let arch = tar_with("a.tar", &["p/x=one", "p/y>p/x", "b=two"]);
        run_delete(&arch, &["p"]);
        assert_eq!(tar_members(&arch), ["b=two"]);
    }

    /// The same when a new file takes the first name: the other name keeps the old content.
    #[test]
    fn a_file_replaced_in_a_tar_keeps_its_old_content_under_its_other_name() {
        let arch = tar_with("a.tar", &["x.txt=old", "y.txt>x.txt"]);
        let new = arch.with_file_name("x.txt");
        fs::write(&new, "new").unwrap();
        add_with(&arch, &[new], "", &opts(None), &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(tar_members(&arch), ["y.txt=old", "x.txt=new"]);
        // the new file takes the other name
        let arch = tar_with("a.tar", &["x=old", "y>x", "z>y"]);
        let new = arch.with_file_name("y");
        fs::write(&new, "new").unwrap();
        add_with(&arch, &[new.clone()], "", &opts(None), &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(tar_members(&arch), ["x=old", "z>x", "y=new"]);
        // both stay when nobody is asked, as beside any file of the list
        let arch = tar_with("a.tar", &["x=old", "y>x"]);
        add(&arch, &[new], "", &opts(None), &mut |_| {}, &|| false).unwrap();
        assert_eq!(tar_members(&arch), ["x=old", "y>x", "y (2)=new"]);
    }

    /// However the target is written, and what was broken before is left as it was.
    #[test]
    fn hard_links_of_a_tar_are_found_by_every_spelling_of_their_target() {
        let arch = tar_with("a.tar", &["./x=one", "y>x", "z>./x"]);
        assert_eq!(tar_members(&arch), ["./x=one", "y>x", "z>./x"]);
        run_rename(&arch, "x", "new", &opts(None)).unwrap();
        assert_eq!(tar_members(&arch), ["new=one", "y>new", "z>new"]);
        // longer than the field of the header, before and after
        let long = "long/".repeat(40);
        let arch = tar_with("a.tar", &[&format!("{long}x=one"), &format!("y>{long}x")]);
        run_rename(&arch, &format!("{long}x"), "new", &opts(None)).unwrap();
        assert_eq!(tar_members(&arch), [format!("{long}new=one"), format!("y>{long}new")]);
        run_rename(&arch, "long", "p", &opts(None)).unwrap();
        run_delete(&arch, &["p"]);
        assert_eq!(tar_members(&arch), ["y=one"]);
        // nothing had that name
        let arch = tar_with("a.tar", &["p/a=one", "y>p/lost", "b=two"]);
        run_rename(&arch, "p", "q", &opts(None)).unwrap();
        run_delete(&arch, &["b"]);
        assert_eq!(tar_members(&arch), ["q/a=one", "y>p/lost"]);
        // a later file of the same name is the one that counts
        let arch = tar_with("a.tar", &["p/x=one", "y>p/x", "z>p/x", "y=two"]);
        run_delete(&arch, &["p"]);
        assert_eq!(tar_members(&arch), ["y=two", "z=one"]);
    }

    /// The targets a PAX archive keeps in a record of their own.
    #[test]
    fn hard_links_of_a_pax_tar_follow_too() {
        let long = "ğ/".repeat(80);
        let mut tb = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(3);
        h.set_path("short").unwrap();
        h.set_cksum();
        tb.append_pax_extensions([("path", format!("{long}x").as_bytes())]).unwrap();
        tb.append(&h, &b"one"[..]).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Link);
        h.set_size(0);
        h.set_path("y").unwrap();
        h.set_link_name("short").unwrap();
        h.set_cksum();
        tb.append_pax_extensions([("linkpath", format!("{long}x").as_bytes())]).unwrap();
        tb.append(&h, io::empty()).unwrap();
        let arch = tmp("pax").join("a.tar");
        fs::write(&arch, tb.into_inner().unwrap()).unwrap();
        assert_eq!(tar_members(&arch), [format!("{long}x=one"), format!("y>{long}x")]);
        run_rename(&arch, &format!("{long}x"), "new", &opts(None)).unwrap();
        assert_eq!(tar_members(&arch), [format!("{long}new=one"), format!("y>{long}new")]);
        run_delete(&arch, &["ğ"]);
        assert_eq!(tar_members(&arch), ["y=one"]);
    }

    /// An edit that has to read the archive twice can be stopped in the second reading as well.
    #[test]
    fn a_cancelled_edit_of_a_tar_with_hard_links_changes_nothing() {
        let arch = tar_with("a.tar", &["x=one", "y>x", "b=two"]);
        let bytes = fs::read(&arch).unwrap();
        let mut stopped = 0;
        for after in 0.. {
            let asked = Cell::new(0);
            let r = delete(&arch, &["x".into()], &opts(None), &mut |_| {}, &|| asked.replace(asked.get() + 1) >= after);
            if r.is_ok() {
                break;
            }
            stopped += 1;
            assert_eq!(fs::read(&arch).unwrap(), bytes);
            assert!(!part_path(&arch).exists());
        }
        assert!(stopped > 3, "{stopped}");
        assert_eq!(tar_members(&arch), ["b=two", "y=one"]);
    }

    #[test]
    fn edit_tar_zst() {
        check_format(Some(Format::TarZst), "t.tar.zst");
    }
    #[test]
    fn edit_tar_gz() {
        check_format(None, "t.tar.gz");
    }

    fn check_encrypted(format: Option<Format>, name: &str) {
        let (out, arch) = build(format, name, Some("gizli"));
        let o = opts(Some("gizli"));
        run_rename(&arch, "proje/sub", "yeni", &o).unwrap();
        create_dir(&arch, "proje", "kl", &o, &mut |_| {}, &|| false).unwrap();
        assert!(crate::needs_password(&arch).unwrap());
        let dest = out.join("d");
        let e = extract_with(&arch, &dest, &opts(None), &mut |_| {}, &|| false).unwrap_err();
        assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Required), "{e:?}");
        extract_with(&arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("proje/yeni/b.txt")).unwrap(), b"ikinci");
        assert!(dest.join("proje/kl").is_dir());
        let _ = fs::remove_dir_all(&out);
    }

    /// A private security report: into a protected zip a file went unprotected without the password, and with another password when
    /// a wrong one was given. A folder has nothing to protect.
    #[test]
    fn a_file_goes_into_a_protected_zip_with_its_password_only() {
        let (out, arch) = build(Some(Format::Zip), "locked.zip", Some("gizli"));
        let new = out.join("yeni.txt");
        fs::write(&new, b"yeni").unwrap();
        let before = fs::read(&arch).unwrap();
        for (pw, want) in [(None, PasswordError::Required), (Some(""), PasswordError::Required), (Some("baska"), PasswordError::Wrong)] {
            let e = add(&arch, &[new.clone()], "", &opts(pw), &mut |_| {}, &|| false).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&want), "{pw:?}: {e:#}");
        }
        assert_eq!(fs::read(&arch).unwrap(), before, "a refused add leaves the archive as it was");
        create_dir(&arch, "", "bos", &opts(None), &mut |_| {}, &|| false).unwrap();
        add(&arch, &[new], "", &opts(Some("gizli")), &mut |_| {}, &|| false).unwrap();
        let list = crate::list_with(&arch, &opts(None)).unwrap();
        assert!(list.iter().any(|e| e.path == "yeni.txt" && e.encrypted), "{list:?}");
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn a_name_of_dots_and_spaces_is_refused() {
        for bad in ["", ".", "..", ".. ", ". ", "...", " "] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
        for ok in ["a", ".git", "..a", "a b"] {
            assert!(valid_name(ok).is_ok(), "{ok:?}");
        }
    }

    /// Issue 6454: the saved copy of a file opened from a protected archive takes its place there, still protected.
    #[test]
    fn a_saved_file_takes_its_place_in_a_protected_archive() {
        for (format, name) in [(Format::Zip, "p.zip"), (Format::SevenZ, "p.7z")] {
            let (out, arch) = build(Some(format), name, Some("gizli"));
            let o = opts(Some("gizli"));
            let before = names(&arch, &o);
            let copy = out.join("copy").join("b.txt");
            fs::create_dir_all(copy.parent().unwrap()).unwrap();
            fs::write(&copy, b"degisti").unwrap();
            add_with(&arch, &[copy], "proje/sub", &o, &|_| crate::Taken::Replace, &mut |_| {}, &|| false).unwrap();
            let sorted = |mut v: Vec<String>| { v.sort(); v };
            assert_eq!(sorted(names(&arch, &o)), sorted(before), "{name}");
            let to = out.join("to");
            extract_with(&arch, &to, &o, &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(to.join("proje/sub/b.txt")).unwrap(), b"degisti");
            assert_eq!(fs::read(to.join("proje/a.txt")).unwrap(), b"merhaba");
            assert!(extract_with(&arch, &out.join("no"), &opts(None), &mut |_| {}, &|| false).is_err(), "{name} is still protected");
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn changing_case_inside_a_zip_does_not_merge_two_folders() {
        let out = tmp("case");
        let arch = out.join("case.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for name in ["Docs/a", "docs/b", "Readme", "README"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(name.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        let o = opts(None);
        let before = fs::read(&arch).unwrap();
        for (from, to) in [("Docs", "docs"), ("Readme", "README")] {
            assert!(err(run_rename(&arch, from, to, &o)).contains("zaten var"));
            assert_eq!(fs::read(&arch).unwrap(), before);
        }
        run_rename(&arch, "Docs", "DOCS", &o).unwrap();
        assert_eq!(names(&arch, &o), ["DOCS/a", "README", "Readme", "docs/b"]);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn rename_keeps_zip_encryption() {
        check_encrypted(Some(Format::Zip), "e.zip");
    }
    #[test]
    fn rename_keeps_7z_encryption() {
        check_encrypted(Some(Format::SevenZ), "e.7z");
    }

    #[test]
    fn cancel_keeps_original() {
        let (out, arch) = build(Some(Format::Zip), "c.zip", None);
        let before = fs::read(&arch).unwrap();
        let e = rename(&arch, "proje/a.txt", "q.txt", &opts(None), &mut |_| {}, &|| true).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some());
        assert_eq!(fs::read(&arch).unwrap(), before);
        assert!(!part_path(&arch).exists());
        let _ = fs::remove_dir_all(&out);
    }

    use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader};
    use std::collections::BTreeMap;

    #[derive(Clone, Copy, Debug)]
    enum Blocks {
        Solid,
        NonSolid,
        /// a.txt + sub/b.txt, then sub/deep/c.txt
        Two,
    }

    const SZ_FILES: [(&str, &str); 3] = [("a.txt", "merhaba "), ("sub/b.txt", "ikinci "), ("sub/deep/c.txt", "ucuncu ")];

    /// A `proje` tree in LZMA + BCJ (or AES + LZMA) blocks: coders an edit never writes itself.
    fn build_7z(blocks: Blocks, pw: Option<&str>, encrypt_header: bool) -> (PathBuf, PathBuf) {
        let out = tmp("sz");
        let root = out.join("proje");
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        for (n, text) in SZ_FILES {
            fs::write(root.join(n), text.repeat(300)).unwrap();
        }
        fs::write(root.join("bos.txt"), b"").unwrap();
        let arch = out.join("t.7z");
        let mut w = ArchiveWriter::create(&arch).unwrap();
        w.set_content_methods(match pw {
            Some(p) => vec![sevenz_rust2::encoder_options::AesEncoderOptions::new(p.into()).into(), EncoderConfiguration::new(EncoderMethod::LZMA)],
            None => vec![EncoderConfiguration::new(EncoderMethod::LZMA), EncoderConfiguration::new(EncoderMethod::BCJ_X86_FILTER)],
        });
        w.set_encrypt_header(encrypt_header);
        for n in ["", "/sub", "/sub/deep", "/empty", "/bos.txt"] {
            w.push_archive_entry::<&[u8]>(SzEntry::from_path(out.join(format!("proje{n}")), format!("proje{n}")), None).unwrap();
        }
        let entry = |n: &str| SzEntry::from_path(root.join(n), format!("proje/{n}"));
        let group = |r: std::ops::Range<usize>| -> (Vec<SzEntry>, Vec<SourceReader<File>>) {
            SZ_FILES[r].iter().map(|(n, _)| (entry(n), SourceReader::new(File::open(root.join(n)).unwrap()))).unzip()
        };
        match blocks {
            Blocks::Solid => {
                let (e, r) = group(0..3);
                w.push_archive_entries(e, r).unwrap();
            }
            Blocks::Two => {
                for range in [0..2, 2..3] {
                    let (e, r) = group(range);
                    w.push_archive_entries(e, r).unwrap();
                }
            }
            Blocks::NonSolid => {
                for (n, _) in SZ_FILES {
                    w.push_archive_entry(entry(n), Some(File::open(root.join(n)).unwrap())).unwrap();
                }
            }
        }
        w.finish().unwrap();
        (out, arch)
    }

    fn sz_read(arch: &Path, pw: Option<&str>) -> sevenz_rust2::Archive {
        let pass = pw.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
        sevenz_rust2::Archive::read(&mut BufReader::new(File::open(arch).unwrap()), &pass).unwrap()
    }

    /// Each block's coders and packed bytes.
    fn blocks_of(arch: &Path, pw: Option<&str>) -> Vec<(Vec<Vec<u8>>, Vec<u8>)> {
        let ar = sz_read(arch, pw);
        let bytes = fs::read(arch).unwrap();
        let (firsts, sizes) = (ar.stream_map.block_first_pack_stream_index(), ar.pack_sizes());
        (0..ar.blocks.len())
            .map(|b| {
                let mut packed = Vec::new();
                for s in firsts[b]..firsts.get(b + 1).copied().unwrap_or(sizes.len()) {
                    let at = (32 + ar.pack_pos() + ar.stream_map.pack_stream_offsets()[s]) as usize;
                    packed.extend_from_slice(&bytes[at..at + sizes[s] as usize]);
                }
                (ar.blocks[b].coders.iter().map(|c| c.encoder_method_id().to_vec()).collect(), packed)
            })
            .collect()
    }

    /// Every entry's metadata but the packed size.
    fn metas(arch: &Path, pw: Option<&str>) -> BTreeMap<String, String> {
        let t = |has: bool, v: sevenz_rust2::NtTime| has.then(|| u64::from(v));
        sz_read(arch, pw)
            .files
            .iter()
            .map(|e| {
                let crc = e.has_crc.then_some(e.crc);
                let attrs = e.has_windows_attributes.then_some(e.windows_attributes);
                let times = (t(e.has_last_modified_date, e.last_modified_date), t(e.has_creation_date, e.creation_date), t(e.has_access_date, e.access_date));
                (e.name.clone(), format!("data {} dir {} size {} crc {crc:?} attrs {attrs:?} times {times:?}", e.has_stream, e.is_directory, e.size))
            })
            .collect()
    }

    /// The files' contents through sevenz-rust2 and through rarchive; both must agree.
    fn contents(arch: &Path, pw: Option<&str>) -> BTreeMap<String, Vec<u8>> {
        let pass = pw.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
        let mut sz = BTreeMap::new();
        let mut r = sevenz_rust2::ArchiveReader::new(File::open(arch).unwrap(), pass).unwrap();
        r.for_each_entries(|e, rd| {
            if !e.is_directory {
                let mut v = Vec::new();
                rd.read_to_end(&mut v)?;
                sz.insert(e.name.clone(), v);
            }
            Ok(true)
        })
        .unwrap();
        let dest = tmp("szx");
        extract_with(arch, &dest, &opts(pw), &mut |_| {}, &|| false).unwrap();
        fn walk(d: &Path, base: &Path, m: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    walk(&e.path(), base, m);
                } else {
                    m.insert(e.path().strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"), fs::read(e.path()).unwrap());
                }
            }
        }
        let mut app = BTreeMap::new();
        walk(&dest, &dest, &mut app);
        assert!(dest.join("proje/empty").is_dir(), "empty folder extracted");
        let _ = fs::remove_dir_all(&dest);
        assert_eq!(sz, app, "sevenz-rust2 and the app's reader agree");
        sz
    }

    fn renamed_keys<V: Clone>(m: &BTreeMap<String, V>, from: &str, to: &str) -> BTreeMap<String, V> {
        m.iter()
            .map(|(k, v)| match k.strip_prefix(from).filter(|r| r.is_empty() || r.starts_with('/')) {
                Some(rest) => (format!("{to}{rest}"), v.clone()),
                None => (k.clone(), v.clone()),
            })
            .collect()
    }

    #[test]
    fn sz_rename_copies_every_block_as_it_is() {
        for blocks in [Blocks::Solid, Blocks::NonSolid, Blocks::Two] {
            let (out, arch) = build_7z(blocks, None, false);
            let (before, meta, data) = (blocks_of(&arch, None), metas(&arch, None), contents(&arch, None));
            let st = run_rename(&arch, "proje/sub", "yeni", &opts(None)).unwrap();
            assert_eq!(st.renamed, 4, "{blocks:?}");
            assert_eq!(blocks_of(&arch, None), before, "{blocks:?}: blocks copied byte for byte, coders kept");
            assert_eq!(metas(&arch, None), renamed_keys(&meta, "proje/sub", "proje/yeni"), "{blocks:?}");
            assert_eq!(contents(&arch, None), renamed_keys(&data, "proje/sub", "proje/yeni"), "{blocks:?}");
            assert_eq!(data["proje/bos.txt"], b"");
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn sz_delete_encodes_again_only_the_blocks_it_cuts() {
        let lzma2 = vec![EncoderMethod::ID_LZMA2.to_vec()];
        let del = |arch: &Path, p: &[&str]| delete(arch, &p.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &opts(None), &mut |_| {}, &|| false).unwrap();
        for (blocks, gone, kept_blocks) in [
            // one block per file: the file's block goes, the others are copied
            (Blocks::NonSolid, vec!["proje/sub/b.txt"], vec![0, 2]),
            // a.txt + b.txt lose b.txt and are encoded again; c.txt's block is copied
            (Blocks::Two, vec!["proje/sub/b.txt"], vec![1]),
            // a whole block's entries: the block goes, nothing is encoded again
            (Blocks::Two, vec!["proje/a.txt", "proje/sub/b.txt"], vec![1]),
            (Blocks::Solid, vec!["proje/sub/deep/c.txt"], vec![]),
        ] {
            let (out, arch) = build_7z(blocks, None, false);
            let (before, mut meta, mut data) = (blocks_of(&arch, None), metas(&arch, None), contents(&arch, None));
            let st = del(&arch, &gone);
            assert_eq!(st.removed, gone.len() as u64);
            for g in &gone {
                meta.remove(*g);
                data.remove(*g);
            }
            let after = blocks_of(&arch, None);
            let copied: Vec<_> = after.iter().filter(|b| b.0 != lzma2).cloned().collect();
            assert_eq!(copied, kept_blocks.iter().map(|&i| before[i].clone()).collect::<Vec<_>>(), "{blocks:?} {gone:?}");
            let encoded = after.len() - copied.len();
            assert_eq!(encoded, matches!((blocks, gone.len()), (Blocks::Two, 1) | (Blocks::Solid, _)) as usize, "{blocks:?} {gone:?}");
            assert_eq!(metas(&arch, None), meta, "{blocks:?} {gone:?}");
            assert_eq!(contents(&arch, None), data, "{blocks:?} {gone:?}");
            let _ = fs::remove_dir_all(&out);
        }
        // the app's own solid archive stays one solid block
        let (out, arch) = build(Some(Format::SevenZ), "s.7z", None);
        del(&arch, &["proje/a.txt"]);
        let ar = sz_read(&arch, None);
        assert!(ar.blocks.len() == 1 && ar.is_solid, "{} blocks", ar.blocks.len());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn sz_add_appends_blocks_after_the_copied_ones() {
        for blocks in [Blocks::Solid, Blocks::NonSolid] {
            let (out, arch) = build_7z(blocks, None, false);
            let (before, meta, mut data) = (blocks_of(&arch, None), metas(&arch, None), contents(&arch, None));
            let src = out.join("src");
            fs::create_dir_all(src.join("klasor")).unwrap();
            fs::write(src.join("yeni.txt"), b"yeni dosya").unwrap();
            fs::write(src.join("klasor/bos"), b"").unwrap();
            let st = add(&arch, &[src.join("yeni.txt"), src.join("klasor")], "proje/sub", &opts(None), &mut |_| {}, &|| false).unwrap();
            assert_eq!((st.added_files, st.added_dirs), (2, 1));
            let after = blocks_of(&arch, None);
            assert_eq!(after[..before.len()], before[..], "{blocks:?}: old blocks copied first");
            let meta_after = metas(&arch, None);
            assert!(meta.iter().all(|(k, v)| meta_after.get(k) == Some(v)), "{blocks:?}");
            data.insert("proje/sub/yeni.txt".into(), b"yeni dosya".to_vec());
            data.insert("proje/sub/klasor/bos".into(), Vec::new());
            assert_eq!(contents(&arch, None), data, "{blocks:?}");
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn sz_edits_keep_the_password() {
        let aes = EncoderMethod::ID_AES256_SHA256.to_vec();
        // hidden names (the app's own), then names in the clear (7-Zip's default)
        for (blocks, header) in [(Blocks::Solid, true), (Blocks::Two, false)] {
            let (out, arch) = build_7z(blocks, Some("gizli"), header);
            let o = opts(Some("gizli"));
            let bytes = fs::read(&arch).unwrap();
            let e = run_rename(&arch, "proje/a.txt", "z.txt", &opts(Some("yanlis"))).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Wrong), "{blocks:?}: {e:#}");
            assert_eq!(fs::read(&arch).unwrap(), bytes);
            assert!(!part_path(&arch).exists());

            let (before, mut data) = (blocks_of(&arch, Some("gizli")), contents(&arch, Some("gizli")));
            run_rename(&arch, "proje/a.txt", "z.txt", &o).unwrap();
            assert_eq!(blocks_of(&arch, Some("gizli")), before, "{blocks:?}");
            let e = list_with(&arch, &opts(None)).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Required), "{blocks:?}: {e:#}");
            data = renamed_keys(&data, "proje/a.txt", "proje/z.txt");
            assert_eq!(contents(&arch, Some("gizli")), data, "{blocks:?}");

            // a cut block is encoded again, encrypted
            delete(&arch, &["proje/sub/b.txt".to_string()], &o, &mut |_| {}, &|| false).unwrap();
            data.remove("proje/sub/b.txt");
            assert!(blocks_of(&arch, Some("gizli")).iter().all(|b| b.0.contains(&aes)), "{blocks:?}");
            assert_eq!(contents(&arch, Some("gizli")), data, "{blocks:?}");
            assert!(crate::needs_password(&arch).unwrap());
            let _ = fs::remove_dir_all(&out);
        }
    }

    /// Issue 9011: the finished part file is synced before it takes the archive's place, and
    /// syncing it does not change its bytes.
    #[test]
    fn syncing_the_part_file_keeps_its_bytes() {
        let out = tmp("sync");
        let part = out.join("a.zip.part");
        fs::write(&part, b"finished archive").unwrap();
        sync_part(&part).unwrap();
        assert_eq!(fs::read(&part).unwrap(), b"finished archive");
        sync_folder(&out.join("a.zip"));
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn sz_cancel_keeps_original() {
        let (out, arch) = build_7z(Blocks::Two, None, false);
        let before = fs::read(&arch).unwrap();
        let e = rename(&arch, "proje/a.txt", "q.txt", &opts(None), &mut |_| {}, &|| true).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some());
        let e = delete(&arch, &["proje/a.txt".to_string()], &opts(None), &mut |_| {}, &|| true).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some());
        assert_eq!(fs::read(&arch).unwrap(), before);
        assert!(!part_path(&arch).exists());
        let _ = fs::remove_dir_all(&out);
    }
}
