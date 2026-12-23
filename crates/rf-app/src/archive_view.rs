//! Browsing inside archives like folders (Files' "browsable archives"): a path such as
//! `C:\x\photos.zip\2024\summer` lists the archive's `2024/summer` entries. Listings are cached
//! per archive version; opening or copying an item extracts just that item into a new temp
//! folder and uses the real file from there.
//!
//! Every function here touches the disk: call them off the UI thread.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rf_core::{Entry, EntryKind};

use crate::t;

/// Archive types that open like folders (single-stream .gz/.xz/.zst files open normally).
pub fn is_browsable(p: &Path) -> bool {
    let n = lower_name(p);
    ends_with_archive_suffix(&n)
        // first part of a split archive (name.7z.001, name.zip.001…); a bare `name.001` is told by its first bytes (disk access)
        || (n.ends_with(".001") && rf_archive::is_supported(p))
}

const ARCHIVE_SUFFIXES: [&str; 18] =
    [".zip", ".7z", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar.bz2", ".tbz2", ".tbz", ".jar", ".apk", ".nupkg", ".vsix", ".rar", ".iso"];

fn lower_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn ends_with_archive_suffix(n: &str) -> bool {
    ARCHIVE_SUFFIXES.iter().any(|s| n.ends_with(s)) || rf_archive::is_numbered_tar_name(n)
}

/// An archive that is also a program, which a double click starts with its own program as in Explorer (a .jar with Java, a
/// .vsix with Visual Studio's installer) instead of opening it like a folder: Burp Suite's .jar "did not open" (Discord,
/// 2026-12-14). Open as archive still lists it.
pub fn runs_as_program(p: &Path) -> bool {
    let n = lower_name(p);
    n.ends_with(".jar") || n.ends_with(".vsix")
}

/// [`is_browsable`] from the name alone, for the UI thread: it never opens the file. A bare `name.001` (a split set whose format only
/// the first bytes tell) counts as not browsable here; `name.7z.001` is told by its name.
pub fn is_browsable_by_name(p: &Path) -> bool {
    let n = lower_name(p);
    ends_with_archive_suffix(&n) || n.strip_suffix(".001").is_some_and(ends_with_archive_suffix)
}

/// Whether the name of `p` MAY be that of an archive: [`is_browsable_by_name`] and any `.001`, which only the first bytes can tell.
/// Never opens the file.
pub fn may_be_archive_name(p: &Path) -> bool {
    is_browsable_by_name(p) || lower_name(p).ends_with(".001")
}

/// For a part of a split archive (`x.zip.004`, `x.tar.gz.002`), the archive's extension ("zip", "tar.gz") and the part's number.
/// By the name alone.
pub fn split_part(name: &str) -> Option<(&'static str, u32)> {
    let (base, digits) = name.rsplit_once('.')?;
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let base = base.to_lowercase();
    let ext: &'static str = ARCHIVE_SUFFIXES.iter().copied().find(|s| base.len() > s.len() && base.ends_with(s))?;
    Some((&ext[1..], digits.parse().ok()?))
}

/// The first part of the split archive that `p` is a later part of (`x.zip.004`: `x.zip.001`). By the name alone.
pub fn first_part(p: &Path) -> Option<PathBuf> {
    let name = p.file_name()?.to_str()?;
    let (_, n) = split_part(name)?;
    let (base, digits) = name.rsplit_once('.')?;
    (n > 1).then(|| p.with_file_name(format!("{base}.{:0w$}", 1, w = digits.len())))
}

/// Whether a change to `name` (a file in the archive's own folder) can have changed the contents of `archive`: the archive file
/// itself, or any volume of a split set (`backup.7z.001`, `backup.7z.002`, …: the first one names the set, the others carry its
/// parts). Pure: the folder view's watcher asks it for every changed name.
pub fn is_change_of(archive: &Path, name: &str) -> bool {
    let a = lower_name(archive);
    let n = name.to_lowercase();
    if n == a {
        return true;
    }
    match a.strip_suffix("001").filter(|p| p.ends_with('.')) {
        Some(prefix) => n.len() == prefix.len() + 3 && n.starts_with(prefix) && n[prefix.len()..].bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// WinRAR's Rar.exe (looked up once; RAR creation needs it).
pub fn winrar() -> Option<PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(rf_archive::rar_exe).clone()
}

// ---------- passwords (remembered for this session only, never written to disk) ----------

static PASSWORDS: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);
/// Whether encrypted archive passwords stay in memory for the session (issue 3484).
static REMEMBER_PASSWORDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Updates session password retention; turning it off wipes any passwords kept in memory right away (issue 3484).
pub fn set_remember_passwords(remember: bool) {
    REMEMBER_PASSWORDS.store(remember, std::sync::atomic::Ordering::Relaxed);
    if !remember {
        clear_passwords();
    }
}

pub fn remember_passwords() -> bool {
    REMEMBER_PASSWORDS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn clear_passwords() {
    if let Some(m) = PASSWORDS.lock().unwrap().as_mut() {
        m.clear();
    }
}

/// Drops the password for `archive` once an operation has read it when session retention is off (issue 3484).
pub fn forget_if_not_remembered(archive: &Path) {
    if !remember_passwords() {
        if let Some(m) = PASSWORDS.lock().unwrap().as_mut() {
            m.remove(archive);
        }
    }
}

pub fn set_password(archive: &Path, pw: Option<String>) {
    {
        let mut g = PASSWORDS.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        match pw {
            Some(p) => {
                m.insert(archive.to_path_buf(), p);
            }
            None => {
                m.remove(archive);
            }
        }
    }
    // a listing made without the password may be incomplete (7z hides even names)
    if let Some(c) = LISTINGS.lock().unwrap().as_mut() {
        c.remove(archive);
    }
}

pub fn options(archive: &Path) -> rf_archive::Options {
    let direct = PASSWORDS.lock().unwrap().as_ref().and_then(|m| m.get(archive).cloned());
    // the copy of an archive inside another archive (issue 2973) also answers to the password
    // remembered for its place inside the outer archive: the extract menu asks by that place
    let password = direct.or_else(|| {
        let member = NESTED_COPIES.lock().unwrap().as_ref().and_then(|m| {
            m.iter().find(|(_, real)| real.as_path() == archive).map(|((outer, _, inner), _)| outer.join(inner))
        })?;
        PASSWORDS.lock().unwrap().as_ref().and_then(|m| m.get(&member).cloned())
    });
    rf_archive::Options { password, ..Default::default() }
}

/// Prefix of a listing error that asks for the archive's password.
pub const PASSWORD_MARK: &str = "\u{1}pw:";

/// `Some(true)` = a password was given but is wrong, `Some(false)` = one is needed.
pub fn password_problem(e: &anyhow::Error) -> Option<bool> {
    e.chain().find_map(|c| c.downcast_ref::<rf_archive::PasswordError>()).map(|p| matches!(p, rf_archive::PasswordError::Wrong))
}

/// Before browsing a protected archive: `Some(false)` = a password is needed, `Some(true)` =
/// the remembered one is wrong (and is forgotten), `None` = go ahead. Disk access.
pub fn password_gate(archive: &Path) -> Option<bool> {
    if !needs_password_kept(archive) {
        return None;
    }
    let opts = options(archive);
    if opts.password.is_none() {
        return Some(false);
    }
    match rf_archive::check_password(archive, &opts) {
        Err(e) if password_problem(&e).is_some() => {
            set_password(archive, None);
            Some(true)
        }
        _ => None,
    }
}

/// [`rf_archive::needs_password`] kept by the archive's date, as its listing is: every click inside the archive asks it.
fn needs_password_kept(archive: &Path) -> bool {
    let m = mtime_ms(archive);
    if let Some(&(t, b)) = PROBES.lock().unwrap().as_ref().and_then(|c| c.get(archive)) {
        if t == m {
            return b;
        }
    }
    let Ok(b) = rf_archive::needs_password(archive) else { return false };
    let mut g = PROBES.lock().unwrap();
    let c = g.get_or_insert_with(HashMap::new);
    if c.len() > 32 {
        c.clear();
    }
    c.insert(archive.to_path_buf(), (m, b));
    b
}

/// Needs a password that we don't have yet? Disk access. An archive inside another archive
/// (issue 2973) is first taken out to its copy so that its own protection can be asked about.
pub fn needs_password_now(archive: &Path) -> bool {
    if options(archive).password.is_some() {
        return false;
    }
    let real = if archive.exists() { None } else { member_file(archive) };
    let archive = real.as_deref().unwrap_or(archive);
    options(archive).password.is_none() && rf_archive::needs_password(archive).unwrap_or(false)
}

/// An operation of ours is rewriting `archive` right now (how many: a paste and a delete of one archive can run at once). A change
/// notice in the middle of one says nothing about what the archive will hold — the file can even be unreadable while it is written —
/// so the folder view's watcher waits for the end of it: [`finish_write`] reads the panes again itself.
static WRITING: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

fn writing(archive: &Path, on: bool) {
    let mut g = WRITING.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if on {
        *m.entry(archive.to_path_buf()).or_insert(0) += 1;
    } else if let Some(n) = m.get_mut(archive) {
        *n -= 1;
        if *n == 0 {
            m.remove(archive);
        }
    }
}

/// Whether one of our operations is writing `archive` (the folder view's watcher asks before it reads a change notice as a change).
pub fn is_writing(archive: &Path) -> bool {
    WRITING.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(archive))
}

/// The end of an operation that rewrote `archive`, on the UI thread and however it ended (a cancelled rewrite has changed some of
/// it): the caches are forgotten and every pane showing the archive or a folder in it is read again. No change notice can be waited
/// for there — the panes' path is the archive file's — and the archive's date may not even move.
fn finish_write(archive: &Path, cx: &mut gpui::App) {
    writing(archive, false);
    forget(archive);
    crate::workspace::reread_archive(archive, cx);
}

/// Whether an edit at `place` inside `archive` must be refused: the place is inside an archive
/// that is itself a member of `archive` (issue 2973). Browsing such an archive reads a copy of
/// it and writing the copy back into the outer archive is not done. The edit is refused
/// with a notice instead of quietly landing in the outer archive at the wrong place. The nested
/// archive itself can still be renamed or deleted: its place is the outer archive.
fn nested_refusal(cx: &mut gpui::App, archive: &Path, place: &Path) -> bool {
    if !nested_place(archive, place) {
        return false;
    }
    crate::status_center::start(cx, t!("İç içe arşiv salt okunur").to_string(), |_| {
        Err(anyhow::anyhow!(t!("İç içe arşiv salt okunur")))
    });
    true
}

/// Paste / drop into an archive's folder view: adds `sources` under `inner`.
pub fn add_into(cx: &mut gpui::App, archive: PathBuf, inner: PathBuf, sources: Vec<PathBuf>) {
    if nested_refusal(cx, &archive, &inner) {
        return;
    }
    let title = format!("{} {} → {}", t!("Arşive ekleniyor:"), crate::i18n::items(sources.len()), rf_core::history::display_name(&archive));
    let inner_dir = inner.to_string_lossy().replace('\\', "/").trim_matches('/').to_string();
    let (started, done) = (archive.clone(), archive);
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            writing(&started, true);
            let cancel = t.cancel.clone();
            let opts = options(&started);
            let mut prog = crate::status_center::archive_progress_pub(&t);
            match rf_archive::add(&started, &sources, &inner_dir, &opts, &mut prog, &|| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
                Ok(_) => Ok(true),
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
                Err(e) => Err(e),
            }
        },
        Some(Box::new(move |_, cx| finish_write(&done, cx))),
    );
}

/// F2 inside an archive: renames the entry (a folder renames everything below it).
pub fn rename_inside(cx: &mut gpui::App, archive: PathBuf, inner: String, new_name: String) {
    if nested_refusal(cx, &archive, Path::new(&inner).parent().unwrap_or(Path::new(""))) {
        return;
    }
    let title = format!("{} {} → {new_name}", t!("Arşivde yeniden adlandırılıyor:"), inner.rsplit('/').next().unwrap_or_default());
    let (started, done) = (archive.clone(), archive);
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            writing(&started, true);
            let cancel = t.cancel.clone();
            let opts = options(&started);
            let mut prog = crate::status_center::archive_progress_pub(&t);
            match rf_archive::rename(&started, &inner, &new_name, &opts, &mut prog, &|| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
                Ok(_) => Ok(true),
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
                Err(e) => Err(e),
            }
        },
        Some(Box::new(move |_, cx| finish_write(&done, cx))),
    );
}

/// "New folder" inside an archive.
pub fn mkdir_inside(cx: &mut gpui::App, archive: PathBuf, inner_dir: String, name: String) {
    if nested_refusal(cx, &archive, Path::new(&inner_dir)) {
        return;
    }
    let title = format!("{} {name}", t!("Arşivde klasör oluşturuluyor:"));
    let (started, done) = (archive.clone(), archive);
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            writing(&started, true);
            let cancel = t.cancel.clone();
            let opts = options(&started);
            let mut prog = crate::status_center::archive_progress_pub(&t);
            match rf_archive::create_dir(&started, &inner_dir, &name, &opts, &mut prog, &|| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
                Ok(_) => Ok(true),
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
                Err(e) => Err(e),
            }
        },
        Some(Box::new(move |_, cx| finish_write(&done, cx))),
    );
}

/// `name`, `name (2)`, … — the first one not among `taken` (case-insensitive).
pub fn unique_name(base: &str, ext: &str, taken: &[String]) -> String {
    let lower: Vec<String> = taken.iter().map(|t| t.to_lowercase()).collect();
    let mut n = 1;
    loop {
        let cand = if n == 1 { format!("{base}{ext}") } else { format!("{base} ({n}){ext}") };
        if !lower.contains(&cand.to_lowercase()) {
            return cand;
        }
        n += 1;
    }
}

/// Delete inside an archive (selection of an archive's folder view).
pub fn delete_inside(cx: &mut gpui::App, archive: PathBuf, inners: Vec<String>) {
    if inners.iter().any(|i| nested_refusal(cx, &archive, Path::new(i).parent().unwrap_or(Path::new("")))) {
        return;
    }
    let title = format!("{} {} ← {}", t!("Arşivden siliniyor:"), crate::i18n::items(inners.len()), rf_core::history::display_name(&archive));
    let (started, done) = (archive.clone(), archive);
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            writing(&started, true);
            let cancel = t.cancel.clone();
            let opts = options(&started);
            let mut prog = crate::status_center::archive_progress_pub(&t);
            match rf_archive::delete(&started, &inners, &opts, &mut prog, &|| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
                Ok(_) => Ok(true),
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
                Err(e) => Err(e),
            }
        },
        Some(Box::new(move |_, cx| finish_write(&done, cx))),
    );
}

/// Asks for an archive's password; `then` runs once one was entered.
pub fn ask_password(archive: PathBuf, wrong: bool, window: &mut gpui::Window, cx: &mut gpui::App, then: impl Fn(&mut gpui::App) + 'static) {
    use crate::prompt::{Button, Kind};
    let msg = if wrong { t!("Parola yanlış. Tekrar deneyin.") } else { t!("Bu arşiv parola ile korunuyor.") };
    let name = rf_core::history::display_name(&archive);
    crate::prompt::show_secret(
        format!("{} — {name}", t!("Parola")),
        Some(msg.to_string()),
        t!("Parola").to_string(),
        vec![
            Button::new(t!("Tamam"), Kind::Primary, move |text, _, cx| {
                let pw = text.unwrap_or_default();
                if pw.is_empty() {
                    return Err(t!("Parola boş olamaz").to_string());
                }
                set_password(&archive, Some(pw));
                then(cx);
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Whether some component of `p` is named like an archive (no disk access, except the first bytes of a `.001` file: use
/// [`is_browsable_path_by_name`] on the UI thread).
pub fn is_browsable_path(p: &Path) -> bool {
    p.ancestors().any(is_browsable)
}

/// [`is_browsable_path`] from the names alone: it never opens a file.
pub fn is_browsable_path_by_name(p: &Path) -> bool {
    p.ancestors().any(is_browsable_by_name)
}

/// The archive file a place inside an archive is in, from the names alone (the command bar asks it on every frame): the Extract
/// button extracts that archive while it is open like a folder, as Explorer's "Extract all" does. `None` for a plain folder, and for
/// an archive inside another one, which has no file of its own on the disk to extract.
pub fn open_archive_by_name(place: &Path) -> Option<PathBuf> {
    let mut archives = place.ancestors().filter(|a| is_browsable_by_name(a));
    let archive = archives.next()?;
    archives.next().is_none().then(|| archive.to_path_buf())
}

/// Splits a path into (archive file, path inside it) when some ancestor is an archive file.
/// A plain folder (or a non-existent path outside any archive) gives `None`.
pub fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    // (the disk is asked only when a name in the path looks like an archive: see nav_touch)
    crate::nav_touch::archive_split(&crate::nav_touch::RealDisk, path)
}

/// [`split`] for an item somewhere inside an archive: None for the archive file itself (which
/// splits as its own root, with an empty inner path).
pub fn split_inside(path: &Path) -> Option<(PathBuf, PathBuf)> {
    split(path).filter(|(_, inner)| !inner.as_os_str().is_empty())
}

/// Whether `place` is `archive` itself or a folder inside it, told by the text of the paths (no disk access): the panes showing the
/// archive and its folders are the ones that must be read again when it is rewritten.
pub fn holds(archive: &Path, place: &Path) -> bool {
    let a = rf_core::navtree::norm(archive);
    let p = rf_core::navtree::norm(place);
    p == a || (p.len() > a.len() && p.starts_with(&a) && p.as_bytes()[a.len()] == b'\\')
}

/// For a place inside an archive: the folder whose change notices matter and the archive file itself. A folder inside an archive has
/// no directory handle of its own (its path exists only in the listing), so its own folder watches the archive file instead; a
/// rewrite of that file is what changes what is in it. `None` for a plain folder. Asks the disk: call it off the UI thread.
pub fn watch_plan(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let (archive, _) = split(path)?;
    Some((archive.parent()?.to_path_buf(), archive))
}

type Listing = Arc<Vec<rf_archive::ArchiveEntry>>;

static LISTINGS: Mutex<Option<HashMap<PathBuf, (i64, Listing)>>> = Mutex::new(None);
static PROBES: Mutex<Option<HashMap<PathBuf, (i64, bool)>>> = Mutex::new(None);

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn listing(archive: &Path) -> anyhow::Result<Listing> {
    let m = mtime_ms(archive);
    {
        let g = LISTINGS.lock().unwrap();
        if let Some((t, l)) = g.as_ref().and_then(|c| c.get(archive)) {
            if *t == m {
                return Ok(l.clone());
            }
        }
    }
    let opts = options(archive);
    forget_if_not_remembered(archive);
    let l: Listing = Arc::new(rf_archive::list_with(archive, &opts)?);
    let mut g = LISTINGS.lock().unwrap();
    let c = g.get_or_insert_with(HashMap::new);
    if c.len() > 32 {
        c.clear();
    }
    c.insert(archive.to_path_buf(), (m, l.clone()));
    Ok(l)
}

/// The copies of archives that live inside other archives (issue 2973). The key is the outer
/// archive and its date and the member. The value is the real file the member was taken out
/// to. Browsing `A.zip\B.zip` reads the copy of B.zip so B.zip opens like an archive on disk.
/// Before this the place split as B.zip inside A.zip and its listing was empty. A command on
/// B.zip itself such as extracting it tried to open `A.zip\B.zip` as a file and failed.
static NESTED_COPIES: Mutex<Option<HashMap<(PathBuf, i64, PathBuf), PathBuf>>> = Mutex::new(None);

/// Whether `inner` is a file member of `archive` told by its listing. A folder inside the
/// archive that is merely named like an archive is not one: it has no file entry of its own.
fn is_file_member(archive: &Path, inner: &Path) -> bool {
    let want = inner.to_string_lossy().replace('\\', "/");
    let want = want.trim_matches('/');
    listing(archive).is_ok_and(|es| es.iter().any(|e| !e.is_dir && e.path.replace('\\', "/").trim_matches('/') == want))
}

/// The first part of `inner` that is an archive file member of `archive` with what is left
/// after it. `B.zip\sub` in A.zip gives B.zip and sub. None when no part of `inner` is one.
fn nested_at(archive: &Path, inner: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut prefix = PathBuf::new();
    let mut rest = inner.components();
    for comp in inner.components() {
        rest.next();
        prefix.push(comp.as_os_str());
        if is_browsable_by_name(&prefix) && is_file_member(archive, &prefix) {
            return Some((prefix, rest.collect()));
        }
    }
    None
}

/// Whether `place` inside `archive` lies inside an archive that is a member of `archive`.
fn nested_place(archive: &Path, place: &Path) -> bool {
    nested_at(archive, place).is_some()
}

/// The real file a nested archive member was taken out to. It is kept while the outer
/// archive is unchanged. None when it cannot be taken out for example without its password.
fn nested_copy(archive: &Path, inner: &Path, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let key = (archive.to_path_buf(), mtime_ms(archive), inner.to_path_buf());
    if let Some(p) = NESTED_COPIES.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()).filter(|p| p.exists()) {
        return Some(p);
    }
    clean_temp();
    static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let stem = archive.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let n = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = temp_root().join(format!("{stem}-nested-{stamp:x}{n}"));
    let mut opts = options(archive);
    opts.only = vec![inner.to_string_lossy().replace('\\', "/")];
    // WHY (issue 3173): this copy was made with no way to stop it, so a Cancel pressed while a big archive inside an archive was
    // being taken out did nothing until the whole copy was done. A stopped copy is removed, never kept for the next time.
    if rf_archive::extract_with(archive, &dir, &opts, &mut |_| {}, cancelled).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let real = dir.join(inner);
    if !real.exists() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let mut g = NESTED_COPIES.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 64 {
        m.clear();
    }
    m.insert(key, real.clone());
    Some(real)
}

/// Where a place inside `archive` is really read from: the archive itself or the copy of a
/// nested archive member with the rest of the place inside it. Nested archives inside nested
/// archives resolve the same way one level at a time. Disk access: call it off the UI thread.
pub(crate) fn resolved(archive: PathBuf, inner: PathBuf) -> (PathBuf, PathBuf) {
    resolved_with(archive, inner, &|| false)
}

/// [`resolved`] that stops taking a nested archive out when `cancelled` says so (the place is then left as it was given).
pub(crate) fn resolved_with(archive: PathBuf, inner: PathBuf, cancelled: &dyn Fn() -> bool) -> (PathBuf, PathBuf) {
    match nested_at(&archive, &inner) {
        Some((member, rest)) => match nested_copy(&archive, &member, cancelled) {
            Some(real) => resolved_with(real, rest, cancelled),
            None => (archive, inner),
        },
        None => (archive, inner),
    }
}

/// The real file for a path that is itself an archive inside another archive (`A.zip\B.zip`)
/// so that a command on it works on a file. None for anything else. Disk access.
pub fn member_file(path: &Path) -> Option<PathBuf> {
    member_file_with(path, &|| false)
}

/// [`member_file`] that can be stopped (issue 3173): None then, like for a copy that cannot be made.
pub fn member_file_with(path: &Path, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let (archive, inner) = split_inside(path)?;
    let (real, rest) = resolved_with(archive.clone(), inner, cancelled);
    (real != archive && rest.as_os_str().is_empty()).then_some(real)
}

/// Drops what is cached for `archive`: its listing, whether it needs a password, and the copies of its members extracted for
/// DirectLook and the preview pane. A rewrite of the archive must be read again even when its date did not move (a FAT drive keeps
/// dates to two seconds, and a split set's volumes bring their own), and a copy kept by the old date shows the old bytes.
pub fn forget(archive: &Path) {
    if let Some(c) = LISTINGS.lock().unwrap().as_mut() {
        c.remove(archive);
    }
    if let Some(c) = PROBES.lock().unwrap().as_mut() {
        c.remove(archive);
    }
    if let Some(c) = LOOK_COPIES.lock().unwrap().as_mut() {
        c.retain(|(a, _, _), _| a != archive);
    }
    if let Some(c) = NESTED_COPIES.lock().unwrap().as_mut() {
        c.retain(|(a, _, _), _| a != archive);
    }
}

/// A nonempty folder prefix ends at a path separator, so it does not match similarly named siblings.
fn member_prefix(inner: &Path) -> String {
    let path = inner.to_string_lossy().replace('\\', "/");
    let mut prefix = path.trim_matches('/').to_string();
    if !prefix.is_empty() {
        prefix.push('/');
    }
    prefix
}

/// Directory properties come from the cached member listing (issue 1271).
pub(crate) fn folder_size(archive: &Path, inner: &Path, cancelled: &dyn Fn() -> bool) -> Option<rf_win::foldersize::FolderSize> {
    let (archive, inner) = resolved(archive.to_path_buf(), inner.to_path_buf());
    let entries = listing(&archive).ok()?;
    folder_size_from_members(&entries, &inner, cancelled)
}

fn folder_size_from_members(
    entries: &[rf_archive::ArchiveEntry],
    inner: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Option<rf_win::foldersize::FolderSize> {
    let prefix = member_prefix(inner);
    let mut size = rf_win::foldersize::FolderSize::default();
    let mut dirs = HashMap::new();
    for entry in entries {
        if cancelled() {
            return None;
        }
        let path = entry.path.replace('\\', "/");
        let Some(relative) = path.trim_matches('/').strip_prefix(&prefix).filter(|rest| !rest.is_empty()) else { continue };
        let directory = if entry.is_dir {
            relative
        } else {
            size.files += 1;
            size.bytes = size.bytes.saturating_add(entry.size);
            relative.rsplit_once('/').map_or("", |(parent, _)| parent)
        };
        // Include implied directories. Parent IDs let us store each component without copying whole ancestor paths.
        let mut parent = 0;
        for name in directory.split('/').filter(|name| !name.is_empty()) {
            let next_id = dirs.len() + 1;
            parent = *dirs.entry((parent, name.to_string())).or_insert(next_id);
        }
    }
    size.dirs = dirs.len() as u64;
    Some(size)
}

/// The entries directly inside `inner` (folders implied by deeper paths included).
pub fn list_inside(archive: &Path, inner: &Path) -> anyhow::Result<Vec<Entry>> {
    let l = listing(archive)?;
    let prefix = member_prefix(inner);
    let mut out: BTreeMap<String, Entry> = BTreeMap::new();
    for e in l.iter() {
        let p = e.path.replace('\\', "/");
        let Some(rest) = p.trim_matches('/').strip_prefix(&prefix).filter(|rest| !rest.is_empty()) else { continue };
        match rest.split_once('/') {
            // a deeper entry: its first component is a folder here
            Some((dir, _)) => {
                out.entry(dir.to_lowercase()).or_insert_with(|| Entry::new(dir, EntryKind::Dir, 0, e.modified_ms, 0, 0x10));
            }
            None => {
                let kind = if e.is_dir { EntryKind::Dir } else { EntryKind::File };
                // read-only; encrypted members carry the Windows "encrypted" bit (a lock in the list)
                let attrs = if e.is_dir { 0x10 } else { 0x01 | if e.encrypted { rf_core::attrs::ENCRYPTED } else { 0 } };
                out.insert(rest.to_lowercase(), Entry::new(rest, kind, e.size, e.modified_ms, 0, attrs));
            }
        }
    }
    Ok(out.into_values().collect())
}

/// Where items opened or copied out of archives are extracted.
pub(crate) fn temp_root() -> PathBuf {
    std::env::temp_dir().join("rustyfiles-arsiv")
}

/// The copies the last drag out of an archive was made of, each with the member it was extracted from. A drop only sees the
/// copies in TEMP; let go in the archive's folder they came from they were added to it again as "x (2)".
static DRAGGED: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());

/// Remembers that `copies` were extracted from `members` (in order) for a drag out of an archive.
pub(crate) fn note_dragged(members: &[PathBuf], copies: &[PathBuf]) {
    if let Ok(mut d) = DRAGGED.lock() {
        *d = copies.iter().cloned().zip(members.iter().cloned()).collect();
    }
}

/// The archive members a drop's `sources` were extracted from, when every one of them is a copy made for the last drag out of an
/// archive; None for anything else.
pub(crate) fn dragged_members(sources: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let d = DRAGGED.lock().ok()?;
    sources.iter().map(|s| d.iter().find(|(copy, _)| copy == s).map(|(_, m)| m.clone())).collect()
}

/// Extracts the given items (paths inside archives) into a new temp folder per archive and
/// returns where each one landed, in order. Only the selected members are decoded; paths that
/// exist on disk pass through unchanged.
pub fn extract_items(paths: &[PathBuf], cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> anyhow::Result<Vec<PathBuf>> {
    extract_items_max(paths, None, cancelled, progress)
}

/// The most a copy made without the user asking for it (the preview pane, DirectLook following the selection) may write: a member
/// whose stream is far bigger than its header says is stopped there (a private security report: such a copy could fill TEMP).
const AUTO_COPY_MAX: u64 = PREVIEW_EXTRACT_RESTED_MAX + (64 << 20);

/// [`extract_items`] with a limit on the bytes written (see `rf_archive::Options::max_bytes`).
pub fn extract_items_max(paths: &[PathBuf], max_bytes: Option<u64>, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> anyhow::Result<Vec<PathBuf>> {
    clean_temp();
    let mut out: Vec<PathBuf> = paths.to_vec();
    // archive → (indexes into `paths`, inner paths)
    let mut groups: Vec<(PathBuf, Vec<usize>, Vec<PathBuf>)> = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        if p.exists() {
            continue;
        }
        let Some((a, inner)) = split(p) else { continue };
        // an item inside a nested archive comes out of the nested archive copy (issue 2973).
        // The nested archive itself still comes out of the outer one as the file it is.
        let (ra, rinner) = resolved_with(a.clone(), inner.clone(), cancelled);
        if cancelled() {
            return Err(rf_archive::Cancelled.into());
        }
        let (a, inner) = if rinner.as_os_str().is_empty() { (a, inner) } else { (ra, rinner) };
        match groups.iter_mut().find(|g| g.0 == a) {
            Some(g) => {
                g.1.push(i);
                g.2.push(inner);
            }
            None => groups.push((a, vec![i], vec![inner])),
        }
    }
    static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    for (archive, idx, inners) in groups {
        let stem = archive.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let n = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = temp_root().join(format!("{stem}-{stamp:x}{n}"));
        let mut opts = options(&archive);
        opts.only = inners.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
        opts.max_bytes = max_bytes;
        if let Err(e) = rf_archive::extract_with(&archive, &dir, &opts, progress, cancelled) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        for (i, inner) in idx.into_iter().zip(inners) {
            let p = dir.join(&inner);
            if !p.exists() {
                let _ = std::fs::remove_dir_all(&dir);
                anyhow::bail!("{}: {}", t!("Arşivde bulunamadı"), inner.display());
            }
            out[i] = p;
        }
    }
    Ok(out)
}

/// The most room extraction folders may keep between extractions (issue 2352). Age alone let repeated opens fill a small drive
/// inside two days. The newest extraction may take the total past this until the next extraction cleans again.
const TEMP_MAX_BYTES: u64 = 2 << 30;

fn folder_bytes(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else { return 0 };
    let mut total = 0u64;
    for e in rd.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            total = total.saturating_add(folder_bytes(&e.path()));
        } else if kind.is_file() {
            if let Ok(m) = e.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

/// Deletes extraction folders older than two days and then the oldest folders until the rest fit the size limit. A folder an app
/// still holds open may refuse removal on Windows and is left for a later clean.
pub fn clean_temp() {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    if now.saturating_sub(last) < 60_000 || LAST.compare_exchange(last, now, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed).is_err() {
        return;
    }
    clean_temp_in(&temp_root(), TEMP_MAX_BYTES);
}

fn clean_temp_in(root: &Path, max_bytes: u64) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let old = std::time::Duration::from_secs(2 * 24 * 3600);
    let mut folders: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if !m.is_dir() {
            continue;
        }
        let made = m.created().or_else(|_| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if made.elapsed().is_ok_and(|a| a > old) {
            let _ = std::fs::remove_dir_all(e.path());
        } else {
            folders.push((made, e.path(), folder_bytes(&e.path())));
        }
    }
    folders.sort_by_key(|f| f.0);
    let mut total: u64 = folders.iter().map(|f| f.2).fold(0, u64::saturating_add);
    for (_, path, bytes) in folders {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
}

/// Opens items inside archives: extracts just them (Status Center shows progress and errors),
/// then opens each with its default app.
pub fn open_items(cx: &mut gpui::App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let title = format!("{} {}", t!("Arşivden açılıyor:"), names(&paths));
    crate::status_center::start(cx, title, move |t| {
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let real = match extract_items(&paths, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        for p in real {
            rf_win::openrules::open(&p)?;
        }
        Ok(true)
    });
}

/// Whether any of `paths` is an item inside an archive with no file of its own on disk.
pub(crate) fn needs_extract(paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| !p.exists() && split_inside(p).is_some())
}

/// Runs `action` on real files for `paths`: an item inside an archive is extracted first with
/// progress in the Status Center and the copy is handed over. A double click already did this
/// through [`open_items`]. Open with gave the chosen program the path inside the archive and no
/// such file exists on disk (issue 2995). Paths already on disk go to `action` at once on this
/// thread so `action` must not block there.
pub fn with_real_items(cx: &mut gpui::App, paths: Vec<PathBuf>, action: impl FnOnce(Vec<PathBuf>) -> anyhow::Result<()> + Send + 'static) {
    if paths.is_empty() {
        return;
    }
    if !needs_extract(&paths) {
        if let Err(e) = action(paths) {
            log::warn!("open: {e:#}");
        }
        return;
    }
    let title = format!("{} {}", t!("Arşivden açılıyor:"), names(&paths));
    crate::status_center::start(cx, title, move |t| {
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let real = match extract_items(&paths, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        action(real)?;
        Ok(true)
    });
}

/// Ctrl+C on items inside an archive: the clipboard is emptied at once (a quick paste must not
/// paste what was there before), the items are extracted, then the copies go on the clipboard
/// unless something else was copied meanwhile. Cut copies: the archive is left as it is.
pub fn copy_items(cx: &mut gpui::App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    rf_win::sta::run(move |owner| {
        if let Err(e) = rf_win::clipboard::clear(owner) {
            log::warn!("clipboard: {e:#}");
        }
        let _ = tx.send(rf_win::clipboard::sequence());
    });
    let title = format!("{} {}", t!("Arşivden kopyalanıyor:"), names(&paths));
    crate::status_center::start(cx, title, move |t| {
        let seq = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0);
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let real = match extract_items(&paths, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        if rf_win::clipboard::sequence() != seq {
            // the user copied something else in the meantime: keep that
            return Ok(true);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::set_files(owner, &real, rf_win::fileops::Transfer::Copy));
        });
        rx.recv().map_err(|_| anyhow::anyhow!("pano"))??;
        Ok(true)
    });
}

/// Copies extracted for DirectLook: (archive, mtime, inner) → file. Moving through an archive
/// with the arrow keys must not extract the same member again and again.
static LOOK_COPIES: Mutex<Option<HashMap<(PathBuf, i64, PathBuf), PathBuf>>> = Mutex::new(None);

/// Members bigger than this are not extracted just because the selection passed over them.
const LOOK_FOLLOW_MAX: u64 = 64 << 20;

/// Sends a DirectLook message for `path`. An item inside an archive is extracted first (in the
/// background) and DirectLook gets the real file; `follow` (selection moved) skips big members.
pub fn look_send(path: PathBuf, size: u64, follow: bool) {
    use crate::look::ipc::{Msg, send};
    if !follow {
        // Grant foreground permission synchronously before spawning archive extraction so DirectLook
        // can still take focus once the preview opens (issue 4445).
        rf_win::look::win::allow_any_foreground();
    }
    let msg = move |p: PathBuf| if follow { Msg::Follow(p) } else { Msg::Toggle(p) };
    if path.exists() || split(&path).is_none() {
        send(msg(path), !follow);
        return;
    }
    if follow && size > LOOK_FOLLOW_MAX {
        return;
    }
    std::thread::spawn(move || {
        if let Some(real) = real_copy(&path) {
            send(msg(real), !follow);
        }
    });
}

/// A real file for an item inside an archive: extracted once (blocking), then reused while the
/// archive is unchanged. `None` when it isn't in an archive or can't be extracted.
pub fn real_copy(path: &Path) -> Option<PathBuf> {
    real_copy_with(path, &|| false)
}

/// [`real_copy`] that can be given up part way: `cancelled` is asked while the member is decoded (the partial file is removed).
pub fn real_copy_with(path: &Path, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let (archive, inner) = split(path)?;
    let key = (archive.clone(), mtime_ms(&archive), inner);
    if let Some(p) = LOOK_COPIES.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()).filter(|p| p.exists()) {
        return Some(p);
    }
    match extract_items_max(&[path.to_path_buf()], Some(AUTO_COPY_MAX), cancelled, &mut |_| {}) {
        Ok(mut v) => {
            let p = v.pop()?;
            let mut g = LOOK_COPIES.lock().unwrap();
            let m = g.get_or_insert_with(HashMap::new);
            if m.len() > 256 {
                m.clear();
            }
            m.insert(key, p.clone());
            Some(p)
        }
        Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => None,
        Err(e) => {
            log::warn!("archive item {path:?}: {e:#}");
            None
        }
    }
}

/// Members up to this size are extracted for the preview pane as the selection moves.
pub const PREVIEW_EXTRACT_MAX: u64 = LOOK_FOLLOW_MAX;

/// Bigger members, up to this size, are extracted for the pane once the selection has rested on them.
pub const PREVIEW_EXTRACT_RESTED_MAX: u64 = 1 << 30;

/// How long the selection must rest on a big member before the pane extracts it.
pub const PREVIEW_REST: std::time::Duration = std::time::Duration::from_millis(600);

/// When the preview pane extracts a member of an archive to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneCopy {
    /// As soon as it is selected.
    AtOnce,
    /// Once the selection has rested on it for [`PREVIEW_REST`]; given up when the selection moves on.
    Rested,
    /// Only when the user asks for it (Play).
    Asked,
}

/// The rule for a member of `size` bytes.
///
/// WHY (rustyfiles Discord, 2026-11-24: "large image files (>64MB) inside archives" showed in DirectLook and not in the pane): the
/// pane took nothing over 64 MB, so that arrow-keying through an archive did not decode every big member on the way. Resting on
/// one is not passing over it. A very big one is still left alone: its copy would fill the temp folder for a glance.
pub fn pane_copy(size: u64) -> PaneCopy {
    if size <= PREVIEW_EXTRACT_MAX {
        PaneCopy::AtOnce
    } else if size <= PREVIEW_EXTRACT_RESTED_MAX {
        PaneCopy::Rested
    } else {
        PaneCopy::Asked
    }
}

/// "a.txt" or "3 öğe" for a title.
fn names(paths: &[PathBuf]) -> String {
    match paths {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        _ => crate::i18n::items(paths.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jar_or_vsix_starts_its_program_and_other_zips_open_as_folders() {
        assert!(runs_as_program(Path::new(r"C:\Burp\burpsuite_desktop_v2026.11.2.JAR")));
        assert!(runs_as_program(Path::new("ext.vsix")));
        for p in ["a.zip", "app.apk", "pkg.nupkg", "a.jar.zip"] {
            assert!(!runs_as_program(Path::new(p)), "{p}");
            assert!(is_browsable(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn a_split_archives_parts_are_known_by_name() {
        assert_eq!(split_part("AmazingGame.zip.004"), Some(("zip", 4)));
        assert_eq!(split_part("Holiday photos.TAR.GZ.002"), Some(("tar.gz", 2)));
        assert_eq!(split_part("backup.7z.0012"), Some(("7z", 12)));
        assert_eq!(split_part("backup.001"), None);
        assert_eq!(split_part("notes.txt.003"), None);
        assert_eq!(split_part("backup.zip.04"), None);
        assert_eq!(first_part(Path::new(r"C:\d\AmazingGame.zip.004")), Some(PathBuf::from(r"C:\d\AmazingGame.zip.001")));
        assert_eq!(first_part(Path::new("backup.7z.0012")), Some(PathBuf::from("backup.7z.0001")));
        assert_eq!(first_part(Path::new("backup.7z.001")), None);
    }

    #[test]
    fn numbered_tar_downloads_can_be_browsed_by_name() {
        assert!(is_browsable_by_name(Path::new("Project.TAR (1).GZ")));
        assert!(is_browsable_by_name(Path::new("project.tar (12).xz.001")));
        assert!(!is_browsable_by_name(Path::new("notes (1).gz")));
        assert!(!is_browsable_by_name(Path::new("project.tar (draft).gz")));
    }

    #[test]
    fn archived_folder_size_counts_descendants_from_the_listing() {
        let item = |path: &str, size, is_dir| rf_archive::ArchiveEntry {
            path: path.into(), size, is_dir, packed: 0, modified_ms: 0, encrypted: false,
        };
        let entries = [
            item("album/photos/", 0, true),
            item("album/photos/front.jpg", 5, false),
            item("album\\photos\\day\\second.jpg", 11, false),
            item("album/photos/day/", 0, true),
            item("album/photos/empty/", 0, true),
            item("album/photos/nested/sub/note.txt", 13, false),
            item("album/photos-old/large.jpg", 999, false),
        ];
        let inner = Path::new(r"album\photos");
        let size = folder_size_from_members(&entries, inner, &|| false).unwrap();
        assert_eq!(size, rf_win::foldersize::FolderSize { bytes: 29, files: 3, dirs: 4, allocated: None });
        assert_eq!(folder_size_from_members(&entries, Path::new("album/photos/empty"), &|| false), Some(Default::default()));
        assert_eq!(folder_size_from_members(&entries, inner, &|| true), None);
    }

    #[test]
    fn the_pane_extracts_small_members_at_once_big_ones_after_a_rest_and_huge_ones_only_when_asked() {
        assert_eq!(pane_copy(0), PaneCopy::AtOnce);
        assert_eq!(pane_copy(64 << 20), PaneCopy::AtOnce);
        assert_eq!(pane_copy((64 << 20) + 1), PaneCopy::Rested);
        assert_eq!(pane_copy(1 << 30), PaneCopy::Rested);
        assert_eq!(pane_copy((1 << 30) + 1), PaneCopy::Asked);
    }

    /// A pane in the archive or in a folder of it is found again after a rewrite; one on a folder that only begins the same is not.
    #[test]
    fn a_place_in_an_archive_is_told_from_one_that_only_begins_the_same() {
        let zip = Path::new(r"C:\data\paket.zip");
        assert!(holds(zip, zip));
        assert!(holds(zip, Path::new(r"c:\DATA\paket.zip\in\alt")));
        assert!(!holds(zip, Path::new(r"C:\data\paket.zip2")));
        assert!(!holds(zip, Path::new(r"C:\data\paket")));
    }

    /// A change of the archive file, or of any volume of a split set, is a change of its contents; a lookalike name is not.
    #[test]
    fn a_change_of_the_archive_or_any_volume_of_its_split_set_is_told() {
        let zip = Path::new(r"C:\data\p.zip");
        assert!(is_change_of(zip, "P.ZIP"));
        assert!(!is_change_of(zip, "p.zip.part"));
        let set = Path::new(r"C:\data\p.7z.001");
        assert!(is_change_of(set, "p.7z.001"));
        assert!(is_change_of(set, "p.7z.002"));
        assert!(!is_change_of(set, "p.7z.01"));
        assert!(!is_change_of(set, "p.7z.0001"));
        assert!(!is_change_of(set, "p.7z.002.tmp"));
    }

    /// A rewrite that keeps the archive's date (a FAT drive's dates are two seconds coarse) must still be read again: an operation
    /// forgets the cached listing instead of trusting the date.
    #[test]
    fn forgetting_an_archive_drops_the_listing_it_cached() {
        let base = std::env::temp_dir().join(format!("rf-av-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let one = base.join("bir.txt");
        std::fs::write(&one, b"1").unwrap();
        let zip = base.join("p.zip");
        rf_archive::compress(&[one], &zip, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        let names = |es: Vec<Entry>| es.into_iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(list_inside(&zip, Path::new("")).unwrap()), ["bir.txt"]);
        let date = std::fs::metadata(&zip).unwrap().modified().unwrap();
        let two = base.join("iki.txt");
        std::fs::write(&two, b"2").unwrap();
        rf_archive::add(&zip, &[two], "", &rf_archive::Options::default(), &mut |_| {}, &|| false).unwrap();
        // back to the date the first listing was kept by
        std::fs::OpenOptions::new().write(true).open(&zip).unwrap().set_times(std::fs::FileTimes::new().set_modified(date)).unwrap();
        assert_eq!(names(list_inside(&zip, Path::new("")).unwrap()), ["bir.txt"], "the date says nothing has changed");
        forget(&zip);
        assert_eq!(names(list_inside(&zip, Path::new("")).unwrap()), ["bir.txt", "iki.txt"]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_password_probe_is_kept_by_the_date_and_dropped_when_the_archive_is_forgotten() {
        let base = std::env::temp_dir().join(format!("rf-av-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let one = base.join("bir.txt");
        std::fs::write(&one, b"1").unwrap();
        let zip = base.join("p.zip");
        rf_archive::compress(&[one.clone()], &zip, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        assert_eq!(password_gate(&zip), None);
        let date = std::fs::metadata(&zip).unwrap().modified().unwrap();
        let locked = base.join("locked.zip");
        let opts = rf_archive::CompressOptions { password: Some("x".into()), ..Default::default() };
        rf_archive::compress_with(&[one], &locked, rf_archive::Format::Zip, 5, &opts, &mut |_| {}, &|| false).unwrap();
        std::fs::rename(&locked, &zip).unwrap();
        std::fs::OpenOptions::new().write(true).open(&zip).unwrap().set_times(std::fs::FileTimes::new().set_modified(date)).unwrap();
        assert_eq!(password_gate(&zip), None, "the date says nothing has changed");
        forget(&zip);
        assert_eq!(password_gate(&zip), Some(false), "a password is needed");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// #11: a .zip file itself is not an item inside an archive (deleting it asked to delete ""
    /// from inside it); its entries are.
    #[test]
    fn an_archive_is_not_inside_itself() {
        let dir = std::env::temp_dir().join(format!("rf-av-inside-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("paket.zip");
        // an empty ZIP (its end record): the path rules look at the name and that it is a file
        let mut eocd = b"PK".to_vec();
        eocd.resize(22, 0);
        std::fs::write(&zip, eocd).unwrap();
        assert!(split(&zip).is_some_and(|(_, inner)| inner.as_os_str().is_empty()), "the root still splits");
        assert_eq!(split_inside(&zip), None);
        assert_eq!(split_inside(&zip.join("a.txt")), Some((zip.clone(), PathBuf::from("a.txt"))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_extract_button_inside_an_archive_finds_the_archive_file() {
        let zip = PathBuf::from(r"C:\x\Animatronic Eyes.zip");
        assert_eq!(open_archive_by_name(&zip), Some(zip.clone()));
        assert_eq!(open_archive_by_name(&zip.join("parts").join("eye")), Some(zip.clone()));
        assert_eq!(open_archive_by_name(Path::new(r"C:\x\y.tar.gz\a")), Some(PathBuf::from(r"C:\x\y.tar.gz")));
        assert_eq!(open_archive_by_name(Path::new(r"C:\x\parts")), None);
        // (B.zip exists only inside A.zip)
        assert_eq!(open_archive_by_name(&zip.join("B.zip").join("a")), None);
    }

    /// Open with must extract an item inside an archive first (issue 2995). The archive itself
    /// and a real file need no extraction.
    #[test]
    fn only_an_item_inside_an_archive_needs_extracting_before_it_opens() {
        let dir = std::env::temp_dir().join(format!("rf-av-openwith-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("paket.zip");
        let mut eocd = b"PK\x05\x06".to_vec();
        eocd.resize(22, 0);
        std::fs::write(&zip, eocd).unwrap();
        let real = dir.join("a.txt");
        std::fs::write(&real, b"a").unwrap();
        assert!(needs_extract(&[zip.join("a.txt")]));
        assert!(needs_extract(&[real.clone(), zip.join("alt").join("b.txt")]));
        assert!(!needs_extract(&[zip]));
        assert!(!needs_extract(&[real]));
        assert!(!needs_extract(&[dir.join("yok.txt")]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_drag_out_of_an_archive_dropped_back_where_it_came_from_is_known_by_its_members() {
        let zip = PathBuf::from(r"C:\a\paket.zip");
        let members = vec![zip.join("doc.txt"), zip.join("sub").join("pic.png")];
        let copies = vec![PathBuf::from(r"C:\t\paket-1\doc.txt"), PathBuf::from(r"C:\t\paket-1\sub\pic.png")];
        note_dragged(&members, &copies);
        assert_eq!(dragged_members(&copies), Some(members.clone()));
        assert_eq!(dragged_members(&copies[..1]), Some(members[..1].to_vec()));
        // the copy dropped back into the archive's folder it came from is a drop into its own folder; into another folder it is not
        let doc = dragged_members(&copies[..1]).unwrap();
        assert!(rf_win::dnd::is_invalid_drop(&doc, &zip));
        assert!(!rf_win::dnd::is_invalid_drop(&doc, &zip.join("sub")));
        // a drop that has anything else in it is a plain drop
        assert_eq!(dragged_members(&[copies[0].clone(), PathBuf::from(r"C:\other.txt")]), None);
    }

    /// Issue 2973: A.zip holds B.zip. B.zip opens like an archive on disk and an item inside it
    /// copies out. B.zip itself still copies out as the file it is. A folder inside an
    /// archive that is only named like an archive stays a folder.
    #[test]
    fn an_archive_inside_an_archive_opens_like_one_on_disk() {
        let base = std::env::temp_dir().join(format!("rf-av-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let hello = base.join("hello.txt");
        std::fs::write(&hello, b"hello").unwrap();
        let inner = base.join("B.zip");
        rf_archive::compress(&[hello], &inner, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        let top = base.join("top.txt");
        std::fs::write(&top, b"top").unwrap();
        let outer = base.join("A.zip");
        rf_archive::compress(&[inner, top], &outer, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();

        let names = |es: Vec<Entry>| es.into_iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(list_inside(&outer, Path::new("")).unwrap()), ["B.zip", "top.txt"]);
        // the place A.zip\B.zip is read from the copy of B.zip and lists what B.zip holds
        let (real, rest) = resolved(outer.clone(), PathBuf::from("B.zip"));
        assert_ne!(real, outer);
        assert_eq!(rest, PathBuf::new());
        assert_eq!(names(list_inside(&real, &rest).unwrap()), ["hello.txt"]);
        // the copy is kept while the outer archive is unchanged
        assert_eq!(resolved(outer.clone(), PathBuf::from("B.zip")).0, real);
        assert_eq!(member_file(&outer.join("B.zip")), Some(real.clone()));
        // an item inside the nested archive copies out of it
        let got = extract_items(&[outer.join("B.zip").join("hello.txt")], &|| false, &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&got[0]).unwrap(), b"hello");
        // the nested archive itself copies out as a file
        let got = extract_items(&[outer.join("B.zip")], &|| false, &mut |_| {}).unwrap();
        assert_eq!(got[0].file_name().unwrap(), "B.zip");
        assert_eq!(names(list_inside(&got[0], Path::new("")).unwrap()), ["hello.txt"]);
        // edits land in the outer archive only at its own places
        assert!(nested_place(&outer, Path::new("B.zip")));
        assert!(nested_place(&outer, Path::new("B.zip").join("sub").as_path()));
        assert!(!nested_place(&outer, Path::new("")));
        assert!(!nested_place(&outer, Path::new("sub")));

        // a folder named like an archive is a folder of the outer archive
        let named = base.join("x.zip");
        std::fs::create_dir_all(&named).unwrap();
        std::fs::write(named.join("a.txt"), b"a").unwrap();
        let outer2 = base.join("C.zip");
        rf_archive::compress(&[named], &outer2, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        let (real2, rest2) = resolved(outer2.clone(), PathBuf::from("x.zip"));
        assert_eq!((real2, rest2), (outer2.clone(), PathBuf::from("x.zip")));
        assert_eq!(names(list_inside(&outer2, Path::new("x.zip")).unwrap()), ["a.txt"]);
        assert!(!nested_place(&outer2, Path::new("x.zip")));
        assert_eq!(member_file(&outer2.join("x.zip")), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3173: Cancel while an archive inside an archive is being taken out stops the copy, keeps no copy and no folder.
    #[test]
    fn cancel_stops_taking_a_nested_archive_out() {
        let base = std::env::temp_dir().join(format!("rf-av-nested-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let data = base.join("data.bin");
        std::fs::write(&data, vec![7u8; 3 << 20]).unwrap();
        let inner = base.join("Cn.zip");
        rf_archive::compress(&[data], &inner, rf_archive::Format::Zip, 0, &mut |_| {}, &|| false).unwrap();
        let outer = base.join("An.zip");
        rf_archive::compress(&[inner], &outer, rf_archive::Format::Zip, 0, &mut |_| {}, &|| false).unwrap();
        // (a copy an earlier run of this test took out stays in TEMP for the session: it is not this run's)
        let ours = || std::fs::read_dir(temp_root()).into_iter().flatten().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("An-nested-")).map(|e| e.path()).collect::<Vec<_>>();
        for old in ours() {
            let _ = std::fs::remove_dir_all(old);
        }
        assert_eq!(member_file_with(&outer.join("Cn.zip"), &|| true), None);
        let err = extract_items(&[outer.join("Cn.zip").join("data.bin")], &|| true, &mut |_| {}).unwrap_err();
        assert!(err.downcast_ref::<rf_archive::Cancelled>().is_some());
        // (no folder of a stopped copy stays in TEMP; "An-nested-" is only ours)
        assert_eq!(ours().len(), 0);
        // the same call without a cancel works: the stopped one left nothing in the way
        assert!(member_file_with(&outer.join("Cn.zip"), &|| false).is_some());
        for made in ours() {
            let _ = std::fs::remove_dir_all(made);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3163 (could not be reproduced here, so this keeps what works): an archive inside an archive inside an archive, and a .tar.gz inside a .zip, open one level at a time.
    #[test]
    fn archives_nested_three_deep_and_a_tar_gz_in_a_zip_open() {
        let base = std::env::temp_dir().join(format!("rf-av-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let names = |es: Vec<Entry>| es.into_iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
        let pack = |files: &[PathBuf], to: &Path, f: rf_archive::Format| rf_archive::compress(files, to, f, 5, &mut |_| {}, &|| false).unwrap();
        let deep = base.join("deep.txt");
        std::fs::write(&deep, b"deep").unwrap();
        let c = base.join("C.zip");
        pack(&[deep], &c, rf_archive::Format::Zip);
        let mid = base.join("mid.txt");
        std::fs::write(&mid, b"mid").unwrap();
        let b = base.join("B.zip");
        pack(&[c, mid], &b, rf_archive::Format::Zip);
        let top = base.join("top.txt");
        std::fs::write(&top, b"top").unwrap();
        let a = base.join("A.zip");
        pack(&[b, top], &a, rf_archive::Format::Zip);
        let _ = std::fs::remove_file(base.join("C.zip"));
        let _ = std::fs::remove_file(base.join("B.zip"));

        // every level lists what it holds
        let place = a.join("B.zip");
        let (arc, inner) = split(&place).unwrap();
        let (real, rest) = resolved(arc, inner);
        assert_eq!(names(list_inside(&real, &rest).unwrap()), ["C.zip", "mid.txt"]);
        let place = a.join("B.zip").join("C.zip");
        let (arc, inner) = split(&place).unwrap();
        let (real, rest) = resolved(arc, inner);
        assert_eq!(names(list_inside(&real, &rest).unwrap()), ["deep.txt"]);
        // and a file at the bottom copies out
        let got = extract_items(&[a.join("B.zip").join("C.zip").join("deep.txt")], &|| false, &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&got[0]).unwrap(), b"deep");

        // a .tar.gz inside a .zip
        let src = base.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("in_tar.txt"), b"t").unwrap();
        let tgz = base.join("T.tar.gz");
        pack(&[src.clone()], &tgz, rf_archive::Format::TarGz);
        let z = base.join("Z.zip");
        pack(&[tgz], &z, rf_archive::Format::Zip);
        let place = z.join("T.tar.gz");
        let (arc, inner) = split(&place).unwrap();
        let (real, rest) = resolved(arc, inner);
        assert_eq!(names(list_inside(&real, &rest).unwrap()), ["src"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn extracts_just_the_items_asked_for() {
        let base = std::env::temp_dir().join(format!("rf-av-items-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("proje");
        std::fs::create_dir_all(src.join("alt")).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::write(src.join("alt").join("b.txt"), b"bbb").unwrap();
        std::fs::write(src.join("buyuk.bin"), vec![7u8; 300_000]).unwrap();
        let zip = base.join("arsiv.zip");
        rf_archive::compress(&[src.clone()], &zip, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();

        let outside = base.join("dis.txt");
        std::fs::write(&outside, b"x").unwrap();
        let asked = vec![zip.join("proje").join("alt").join("b.txt"), outside.clone(), zip.join("proje").join("a.txt")];
        let got = extract_items(&asked, &|| false, &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&got[0]).unwrap(), b"bbb");
        assert_eq!(got[1], outside); // real files pass through
        assert_eq!(std::fs::read(&got[2]).unwrap(), b"a");
        // one folder for the archive, without the member nobody asked for
        let root = got[0].parent().unwrap().parent().unwrap().parent().unwrap();
        assert_eq!(got[2].parent().unwrap().parent().unwrap(), root);
        assert!(!root.join("proje").join("buyuk.bin").exists());

        // asking again gives a fresh copy (the first may be open in an app)
        let again = extract_items(&asked[..1], &|| false, &mut |_| {}).unwrap();
        assert_ne!(again[0], got[0]);
        assert!(extract_items(&[zip.join("yok.txt")], &|| false, &mut |_| {}).is_err());

        for p in [root.to_path_buf(), again[0].parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf()] {
            let _ = std::fs::remove_dir_all(p);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn temp_clean_keeps_only_the_newest_folders_that_fit() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for name in ["oldest", "middle", "newest"] {
            let dir = base.join(name);
            std::fs::create_dir_all(dir.join("inner")).unwrap();
            std::fs::write(dir.join("inner").join("copy.bin"), vec![7u8; 40]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        clean_temp_in(&base, 80);
        assert!(!base.join("oldest").exists());
        assert!(base.join("middle").join("inner").join("copy.bin").exists());
        assert!(base.join("newest").join("inner").join("copy.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn disabling_password_retention_clears_and_forgets_passwords() {
        let p = PathBuf::from("secret_test_3484.zip");
        set_remember_passwords(true);
        set_password(&p, Some("hunter2".into()));
        assert_eq!(options(&p).password.as_deref(), Some("hunter2"));
        forget_if_not_remembered(&p);
        assert_eq!(options(&p).password.as_deref(), Some("hunter2"), "kept while retention is on");

        // turning retention off wipes any cached password immediately
        set_remember_passwords(false);
        assert_eq!(options(&p).password, None);

        // a one-shot password entered for an operation is dropped once consumed
        set_password(&p, Some("once".into()));
        assert_eq!(options(&p).password.as_deref(), Some("once"));
        forget_if_not_remembered(&p);
        assert_eq!(options(&p).password, None);

        // restore default for other tests in the same process
        set_remember_passwords(true);
    }
}
