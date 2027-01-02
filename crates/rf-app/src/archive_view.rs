//! Browsing inside archives like folders (Files' "browsable archives"): a path such as
//! `C:\x\photos.zip\2024\summer` lists the archive's `2024/summer` entries. Listings are cached
//! per archive version; opening or copying an item extracts just that item into a new temp
//! folder and uses the real file from there.
//!
//! Every function here touches the disk: call them off the UI thread.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rf_core::{Entry, EntryKind};
use zeroize::{Zeroize as _, Zeroizing};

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

/// Whether a double click (or the address bar) on `p` hands it to Windows to mount as a drive instead of browsing it like a
/// folder (issue 6693): only when the setting is on, `p` is a disk image (`.iso`, etc.), and Windows currently registers a
/// `"mount"` verb for it. When another program took over `.iso`, `has_verb` is false and it falls back to browsing as a folder.
pub fn mounts_as_disk_image(p: &Path, enabled: bool) -> bool {
    mounts_as_disk_image_with(p, enabled, |p| rf_win::fileactions::has_verb(p, "mount"))
}

pub(crate) fn mounts_as_disk_image_with(p: &Path, enabled: bool, has_mount: impl FnOnce(&Path) -> bool) -> bool {
    enabled && rf_win::fileactions::is_disk_image(p) && has_mount(p)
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

// (`Zeroizing`: a removed password is overwritten, not only freed, issue 6264)
static PASSWORDS: Mutex<Option<HashMap<PathBuf, Zeroizing<String>>>> = Mutex::new(None);
/// Whether encrypted archive passwords stay in memory for the session (issue 3484). When not, one is kept while its archive is open
/// ([`OpenPlace`]).
static REMEMBER_PASSWORDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Updates session password retention; turning it off wipes any passwords kept in memory right away (issue 3484). Only turning it off:
/// this is called again for every other setting that changes.
pub fn set_remember_passwords(remember: bool) {
    let was = REMEMBER_PASSWORDS.swap(remember, std::sync::atomic::Ordering::Relaxed);
    if was && !remember {
        clear_passwords();
        forget_closed(&open_places());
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

/// The path a password is kept by: the archive's own, and for the copy of an archive inside another archive its place in the outer one
/// (`A.zip\B.zip`, issue 2973), whichever level it is on. The copy's own path changes whenever it is taken out again, and the password
/// kept by it was lost then (issue 6211).
fn kept_by(archive: &Path) -> PathBuf {
    let mut path = archive.to_path_buf();
    let mut inside = PathBuf::new();
    let copies = NESTED_COPIES.lock().unwrap();
    // (a copy is always newer than the archive it came out of, so this ends; the limit is for a map that says otherwise)
    for _ in 0..32 {
        let Some(((outer, _, inner), _)) = copies.as_ref().and_then(|m| m.iter().find(|(_, real)| **real == path)) else { break };
        inside = if inside.as_os_str().is_empty() { inner.clone() } else { inner.join(&inside) };
        path = outer.clone();
    }
    if inside.as_os_str().is_empty() { path } else { path.join(inside) }
}

/// What is open now, once for each [`OpenPlace`].
static OPEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn open_places() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    // (also asked while an `OpenPlace` is dropped by a panic: a second one there would end the program)
    OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// A place that is open: shown by a tab or a pane, or used by an operation that is running. An archive is open while one of these is
/// the archive or somewhere inside it.
///
/// WHY (issue 6365): with passwords not remembered, the one typed for an archive was dropped after a single use and asked for again at
/// every file. It is kept as long as the archive is open now, and wiped when the last of these is dropped.
pub struct OpenPlace(PathBuf);

impl OpenPlace {
    pub fn new(place: PathBuf) -> Self {
        open_places().push(place.clone());
        Self(place)
    }

    /// For an operation on `items`, all in the folders shown: one place for each run of items that are side by side.
    pub fn of_items(items: &[PathBuf]) -> Vec<Self> {
        items.chunk_by(|a, b| a.parent() == b.parent()).map(|side_by_side| Self::new(side_by_side[0].clone())).collect()
    }
}

impl Drop for OpenPlace {
    fn drop(&mut self) {
        let mut open = open_places();
        if let Some(i) = open.iter().position(|p| *p == self.0) {
            open.swap_remove(i);
        }
        forget_closed(&open);
    }
}

fn is_open(open: &[PathBuf], kept: &Path) -> bool {
    open.iter().any(|place| holds(kept, place))
}

/// With passwords not remembered: wipes those of the archives that are not open any more, and drops their lists, so that opening one
/// again asks for its password. `open` is what [`OPEN`] holds, locked by the caller: a worker cannot keep a password in between.
fn forget_closed(open: &[PathBuf]) {
    if remember_passwords() {
        return;
    }
    if let Some(m) = PASSWORDS.lock().unwrap().as_mut() {
        m.retain(|kept, _| is_open(open, kept));
    }
    let mut closed: Vec<PathBuf> = PROBES.lock().unwrap().iter().flatten().filter(|(_, (_, protected))| *protected).map(|(a, _)| a.clone()).collect();
    closed.retain(|a| !is_open(open, &kept_by(a)));
    if let Some(c) = LISTINGS.lock().unwrap().as_mut() {
        for a in &closed {
            c.remove(a);
        }
    }
}

/// Keeps a password typed for an operation on `archive`: for the session, or while the archive is open.
fn keep_typed(archive: &Path, pw: &Zeroizing<String>) {
    let open = open_places();
    if remember_passwords() || is_open(&open, &kept_by(archive)) {
        set_password(archive, Some(pw.clone()));
    }
}

/// Drops the password kept for `archive` when it is the one just found wrong. (Another operation may have been given the right one.)
fn forget_wrong(archive: &Path, wrong: Option<&Zeroizing<String>>) {
    let kept = kept_by(archive);
    if let Some(m) = PASSWORDS.lock().unwrap().as_mut()
        && m.get(&kept) == wrong
    {
        m.remove(&kept);
    }
}

pub fn set_password(archive: &Path, pw: Option<Zeroizing<String>>) {
    {
        let kept = kept_by(archive);
        let mut g = PASSWORDS.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        match pw {
            Some(p) => {
                m.insert(kept, p);
            }
            None => {
                m.remove(&kept);
            }
        }
    }
    // a listing made without the password may be incomplete (7z hides even names)
    if let Some(c) = LISTINGS.lock().unwrap().as_mut() {
        c.remove(archive);
    }
}

pub fn options(archive: &Path) -> rf_archive::Options {
    let kept = kept_by(archive);
    let password = PASSWORDS.lock().unwrap().as_ref().and_then(|m| m.get(&kept).cloned());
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

/// Reads a place inside an archive for a folder view; the error is a [`PASSWORD_MARK`] one where a password is to be asked for. Disk
/// access.
///
/// The password typed for it stays for the session, or while the archive is open ([`OpenPlace`]). Where there is none (the setting was
/// just turned off), a folder of an archive whose list is known is shown from the list.
pub fn browse(archive: PathBuf, inner: PathBuf) -> Result<Vec<Entry>, String> {
    let asks = |archive: &Path, wrong: bool| format!("{PASSWORD_MARK}{}{}", wrong as u8, archive.display());
    if let Some(wrong) = browse_gate(&archive) {
        return Err(asks(&archive, wrong));
    }
    // an archive inside the archive is read from its copy (issue 2973) and asks for its own password when it has one
    let (real, rest) = resolved(archive.clone(), inner);
    // (the outer archive's list is known, but taking the inner archive out of it needs the password again)
    if real == archive && needs_password_kept(&archive) && options(&archive).password.is_none() && nested_place(&archive, &rest) {
        return Err(asks(&archive, false));
    }
    if let Some(wrong) = browse_gate(&real) {
        return Err(asks(&real, wrong));
    }
    list_inside(&real, &rest).map_err(|e| match password_problem(&e) {
        Some(wrong) => asks(&real, wrong),
        None => format!("{e:#}"),
    })
}

/// [`password_gate`] for showing a folder: with passwords not remembered, an archive whose list is known needs none.
pub fn browse_gate(archive: &Path) -> Option<bool> {
    let known = || {
        // (the disk is asked before the lists are locked: the interface thread takes that lock too, see `forget_closed`)
        let now = mtime_ms(archive);
        LISTINGS.lock().unwrap().as_ref().and_then(|c| c.get(archive)).is_some_and(|(t, _)| *t == now)
    };
    if !remember_passwords() && known() { None } else { password_gate(archive) }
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

/// Whether a password has to be asked for before `archive` is extracted. Never for an archive inside another archive (issue 4087):
/// telling that takes its copy out, minutes for a big one with nothing on the screen. Its extraction asks itself once the copy is
/// out ([`options_asking`]).
pub fn needs_password_now(archive: &Path) -> bool {
    // Checking whether to ask should not make a copy of the password (#6264).
    let kept = kept_by(archive);
    if PASSWORDS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&kept)) {
        return false;
    }
    archive.exists() && rf_archive::needs_password(archive).unwrap_or(false)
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
    add_into_with(cx, archive, inner, sources, None);
}

/// The saved copy of a file that was opened from `archive` takes its place there (`archive_edits`, issue 6454), as long as `was` is
/// still what the archive holds.
pub(crate) fn put_back(cx: &mut gpui::App, archive: PathBuf, inner: PathBuf, copy: PathBuf, was: Arc<Mutex<rf_archive::Member>>) {
    add_into_with(cx, archive, inner, vec![copy], Some(was));
}

/// [`add_into`]; `back`: the one source goes back to the member it was taken from, and nothing is asked.
fn add_into_with(cx: &mut gpui::App, archive: PathBuf, inner: PathBuf, sources: Vec<PathBuf>, back: Option<Arc<Mutex<rf_archive::Member>>>) {
    if nested_refusal(cx, &archive, &inner) {
        return;
    }
    let title = if back.is_some() {
        format!("{} {} → {}", t!("Arşivde güncelleniyor:"), names(&sources), rf_core::history::display_name(&archive))
    } else {
        format!("{} {} → {}", t!("Arşive ekleniyor:"), crate::i18n::items(sources.len()), rf_core::history::display_name(&archive))
    };
    let inner_dir = inner.to_string_lossy().replace('\\', "/").trim_matches('/').to_string();
    let (started, done) = (archive.clone(), archive);
    // a protected archive takes new files with its password only: it is asked for when it is not known (or was wrong), and the files
    // are added then
    let asks: Arc<Mutex<Option<bool>>> = Arc::default();
    let (asks_done, again, back_again) = (asks.clone(), sources.clone(), back.clone());
    let open = OpenPlace::new(started.clone());
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let _open = open;
            rf_win::fileops::refuse_look_alike(&started)?;
            writing(&started, true);
            let cancel = t.cancel.clone();
            let opts = options(&started);
            // names already inside: asked as a copy into a folder asks (Discord thread 1584951157380485440: a file pasted over one of
            // the same name always came in as "name (2)"); no answer is a cancel
            let added = (|| {
                let cancelled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
                if let (Some(was), [copy]) = (&back, sources.as_slice()) {
                    let mut prog = crate::status_center::archive_progress_pub(&t);
                    // (looked at first: a save made while the archive is written is not in it)
                    let going = std::fs::symlink_metadata(copy).map(|m| state(&m));
                    rf_archive::put_back(&started, copy, was, &opts, &mut prog, &cancelled)?;
                    if let (Ok(going), Some(dir)) = (going, copy_folder(copy)) {
                        note_put_back(&dir, copy, going);
                    }
                    return Ok(true);
                }
                let Some(answers) = ask_clashes(&t, &started, &sources, &inner_dir, &opts)? else { return Ok(false) };
                let taken_as = |top: &str| answers.get(top).cloned().unwrap_or(rf_archive::Taken::KeepBoth);
                let mut prog = crate::status_center::archive_progress_pub(&t);
                rf_archive::add_with(&started, &sources, &inner_dir, &opts, &taken_as, &mut prog, &cancelled).map(|_| true)
            })();
            match added {
                Err(e) if e.downcast_ref::<rf_archive::MemberChanged>().is_some() => {
                    let copy = sources.first().cloned().unwrap_or_default();
                    Err(anyhow::anyhow!(
                        t!("“{name}” arşivde artık açtığınız dosya değil (değişmiş, silinmiş ya da aynı adda birden fazla var), bu yüzden arşive yazılmadı. Kaydettiğiniz dosya burada: {path}")
                            .replace("{name}", &names(&sources))
                            .replace("{path}", &copy.display().to_string())
                    ))
                }
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
                Err(e) if password_problem(&e).is_some() => {
                    set_password(&started, None);
                    *asks.lock().unwrap() = password_problem(&e);
                    Ok(false)
                }
                r => r,
            }
        },
        Some(Box::new(move |_, cx| {
            finish_write(&done, cx);
            let Some(wrong) = asks_done.lock().unwrap().take() else { return };
            let (archive, inner, sources) = (done.clone(), inner.clone(), again.clone());
            crate::status_center::ask_password_in_front(cx, done, wrong, move |cx| add_into_with(cx, archive.clone(), inner.clone(), sources.clone(), back_again.clone()));
        })),
    );
}

/// What becomes of each added item whose name is already in the archive's folder, by its name: asked through the operation's
/// "These items already exist" dialog. `None`: the dialog was closed or the operation cancelled. Nothing taken, nothing asked.
fn ask_clashes(
    t: &rf_win::fileops::Tracker,
    archive: &Path,
    sources: &[PathBuf],
    inner_dir: &str,
    opts: &rf_archive::Options,
) -> anyhow::Result<Option<std::collections::HashMap<String, rf_archive::Taken>>> {
    use rf_win::fastcopy::{Conflict, Resolve};
    let mut answers = std::collections::HashMap::new();
    let clashes = rf_archive::add_clashes(archive, sources, inner_dir, opts)?;
    let Some(ask) = t.ask.as_ref().filter(|_| !clashes.is_empty()) else { return Ok(Some(answers)) };
    let list: Vec<(String, Conflict)> = clashes
        .into_iter()
        .filter_map(|(top, there)| {
            let src = sources.iter().find(|s| s.file_name().is_some_and(|n| n.to_string_lossy() == top))?.clone();
            let m = std::fs::metadata(rf_win::wide::exact(&src)).ok();
            let dst_time = (there.modified_ms > 0).then(|| std::time::UNIX_EPOCH + std::time::Duration::from_millis(there.modified_ms as u64));
            let dst = there.path.split('/').fold(archive.to_path_buf(), |p, c| p.join(c));
            let c = Conflict {
                src,
                dst,
                src_dir: m.as_ref().is_some_and(|m| m.is_dir()),
                dst_dir: there.is_dir,
                src_size: m.as_ref().map_or(0, |m| m.len()),
                dst_size: there.size,
                src_time: m.and_then(|m| m.modified().ok()),
                dst_time,
            };
            Some((top, c))
        })
        .collect();
    let conflicts: Vec<Conflict> = list.iter().map(|(_, c)| c.clone()).collect();
    let Some(resolved) = ask(&conflicts) else { return Ok(None) };
    for ((top, c), r) in list.into_iter().zip(resolved) {
        let taken = match c.settled(r) {
            Resolve::Replace => rf_archive::Taken::Replace,
            Resolve::Skip | Resolve::Newer => rf_archive::Taken::Skip,
            Resolve::KeepBoth => rf_archive::Taken::KeepBoth,
            Resolve::As(name) => rf_archive::Taken::As(name),
        };
        answers.insert(top, taken);
    }
    Ok(Some(answers))
}

/// F2 inside an archive: renames the entry (a folder renames everything below it).
pub fn rename_inside(cx: &mut gpui::App, archive: PathBuf, inner: String, new_name: String) {
    if nested_refusal(cx, &archive, Path::new(&inner).parent().unwrap_or(Path::new(""))) {
        return;
    }
    let title = format!("{} {} → {new_name}", t!("Arşivde yeniden adlandırılıyor:"), inner.rsplit('/').next().unwrap_or_default());
    let (started, done) = (archive.clone(), archive);
    let open = OpenPlace::new(started.clone());
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let _open = open;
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
    let open = OpenPlace::new(started.clone());
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let _open = open;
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
    let open = OpenPlace::new(started.clone());
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let _open = open;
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

// The prompt gives Cancel a copy of the typed password too (#6264).
fn cancel_password(text: &mut Option<String>) {
    text.zeroize();
}

/// Asks for an archive's password; `then` runs once one was entered.
pub fn ask_password(archive: PathBuf, wrong: bool, window: &mut gpui::Window, cx: &mut gpui::App, then: impl Fn(&mut gpui::App) + 'static) {
    let kept = archive.clone();
    ask_secret(archive, wrong, window, cx, move |pw, cx| go_on_with(&kept, pw, || then(cx)));
}

/// Keeps the password just typed for `archive` while `then` starts what it was asked for. After that it stays as long as what was
/// started has the archive open: nothing has when its tab was closed behind the question.
pub(crate) fn go_on_with(archive: &Path, pw: Zeroizing<String>, then: impl FnOnce()) {
    let _open = OpenPlace::new(kept_by(archive));
    set_password(archive, Some(pw));
    then();
}

/// [`ask_password`] that hands the password to `got` and keeps nothing.
pub fn ask_secret(archive: PathBuf, wrong: bool, window: &mut gpui::Window, cx: &mut gpui::App, got: impl Fn(Zeroizing<String>, &mut gpui::App) + 'static) {
    use crate::prompt::{Button, Kind};
    let msg = if wrong { t!("Parola yanlış. Tekrar deneyin.") } else { t!("Bu arşiv parola ile korunuyor.") };
    let name = rf_core::history::display_name(&archive);
    crate::prompt::show_secret(
        format!("{} — {name}", t!("Parola")),
        Some(msg.to_string()),
        t!("Parola").to_string(),
        vec![
            Button::new(t!("Tamam"), Kind::Primary, move |text, _, cx| {
                let pw = Zeroizing::new(text.unwrap_or_default());
                if pw.is_empty() {
                    return Err(t!("Parola boş olamaz").to_string());
                }
                got(pw, cx);
                Ok(())
            }),
            Button::new(t!("İptal"), Kind::Normal, |mut text, _, _| {
                cancel_password(&mut text);
                Ok(())
            }),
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

/// Whether the folder at `p` can be measured by walking it: not a folder inside an archive, and not one on an FTP or SFTP server,
/// which Windows' file calls cannot reach (its "Calculate size" link came back at every click, Discord, 2026-12-27).
pub fn folder_has_size(p: &Path) -> bool {
    !rf_win::ftp::is_remote(p) && !is_browsable_path(p)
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

/// The archive file on the disk that every one of `items` is inside. `None` when there are none, when one is not in an archive, or
/// when they are in different archives (a tag's view can list such): "beside the archive" is one place only then.
pub(crate) fn archive_of_all(items: &[PathBuf]) -> Option<PathBuf> {
    let (first, rest) = items.split_first()?;
    let (archive, _) = split_inside(first)?;
    rest.iter().all(|p| split_inside(p).is_some_and(|(a, _)| a == archive)).then_some(archive)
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
    listing_until(archive, &|| false)
}

fn listing_until(archive: &Path, stop: &dyn Fn() -> bool) -> anyhow::Result<Listing> {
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
    let l: Listing = Arc::new(rf_archive::list_until(archive, &opts, stop)?);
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

/// A member path with backslashes as slashes and no slash at either end, borrowed when it
/// already reads that way: most members do, so comparing one allocates nothing.
fn slashed_trimmed(path: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = path.trim_matches(|c| c == '/' || c == '\\');
    if trimmed.contains('\\') { std::borrow::Cow::Owned(trimmed.replace('\\', "/")) } else { std::borrow::Cow::Borrowed(trimmed) }
}

/// The first part of `inner` that is an archive file member of `archive` with what is left
/// after it. `B.zip\sub` in A.zip gives B.zip and sub. None when no part of `inner` is one.
/// A folder inside the archive that is merely named like an archive is not one: it has no
/// file entry of its own. The listing is read once, however deep the place is.
fn nested_at(archive: &Path, inner: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut candidates: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let mut prefix = PathBuf::new();
    let mut rest = inner.components();
    for comp in inner.components() {
        rest.next();
        prefix.push(comp.as_os_str());
        if is_browsable_by_name(&prefix) {
            let want = prefix.to_string_lossy().replace('\\', "/");
            candidates.push((prefix.clone(), rest.clone().collect(), want.trim_matches('/').to_string()));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let entries = listing(archive).ok()?;
    let mut found = vec![false; candidates.len()];
    for e in entries.iter() {
        if e.is_dir {
            continue;
        }
        let path = slashed_trimmed(&e.path);
        for (i, (_, _, want)) in candidates.iter().enumerate() {
            if !found[i] && path.as_ref() == want.as_str() {
                found[i] = true;
            }
        }
        if found[0] {
            break;
        }
    }
    let at = found.iter().position(|f| *f)?;
    let (member, rest, _) = candidates.into_iter().nth(at)?;
    Some((member, rest))
}

/// Whether `place` inside `archive` lies inside an archive that is a member of `archive`.
pub(crate) fn nested_place(archive: &Path, place: &Path) -> bool {
    nested_at(archive, place).is_some()
}

/// Where the member `inner` of an archive is under `dir`, the folder it was taken out to. `None` for a place that is not under it: a
/// member may be called `C:/Windows/x` or `../x`, and joined to the folder that is another file of this computer, which would then
/// have been opened as the archive's (a private security report).
fn taken_out(dir: &Path, inner: &Path) -> Option<PathBuf> {
    use std::path::Component;
    inner.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)).then(|| dir.join(inner))
}

/// The path `inner` is taken out under. The extractor renames what Windows cannot call a file (`10:00.log` to `10_00.log`,
/// `con.txt` to `con_.txt`), and both its selection and the copy looked for afterwards go by that name. When another member is
/// written under the same name, `inner` is left as listed, so that the other one's file is never handed over for it.
fn written_inside(archive: &Path, inner: &Path) -> PathBuf {
    written_insides(archive, &[inner]).into_iter().next().unwrap_or_else(|| inner.to_path_buf())
}

/// [`written_inside`] for a batch taken out together: the listing is scanned once for the
/// whole batch, and each member's path is rewritten once, not once per inner path.
fn written_insides(archive: &Path, inners: &[&Path]) -> Vec<PathBuf> {
    struct Ask {
        listed: String,
        written: Option<PathBuf>,
        taken: String,
        another: bool,
    }
    let slashed = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let under = |path: &str, dir: &str| path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    let mut asks: Vec<Ask> = inners
        .iter()
        .map(|inner| {
            let listed = inner.to_string_lossy().replace('\\', "/");
            let listed = listed.trim_matches('/').to_string();
            let written = rf_archive::written_as(&listed).filter(|w| w != Path::new(&listed));
            let taken = written.as_ref().map(|w| slashed(w)).unwrap_or_default();
            Ask { listed, written, taken, another: false }
        })
        .collect();
    if asks.iter().any(|a| a.written.is_some())
        && let Ok(entries) = listing(archive)
    {
        for e in entries.iter() {
            if asks.iter().all(|a| a.written.is_none() || a.another) {
                break;
            }
            let path = slashed_trimmed(&e.path);
            let Some(w) = rf_archive::written_as(&path) else { continue };
            let written = slashed(&w);
            for ask in asks.iter_mut() {
                if ask.written.is_some() && !ask.another && !under(&path, &ask.listed) && under(&written, &ask.taken) {
                    ask.another = true;
                }
            }
        }
    }
    inners
        .iter()
        .zip(asks)
        .map(|(inner, ask)| match ask.written {
            Some(written) if !ask.another => written,
            _ => inner.to_path_buf(),
        })
        .collect()
}

/// The real file a nested archive member was taken out to. It is kept while the outer
/// archive is unchanged. None when it cannot be taken out for example without its password.
fn nested_copy(archive: &Path, inner: &Path, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> Option<PathBuf> {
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
    let written = written_inside(archive, inner);
    opts.only = vec![written.to_string_lossy().replace('\\', "/")];
    opts.only_case_sensitive = true;
    // WHY (issue 3173): this copy was made with no way to stop it, so a Cancel pressed while a big archive inside an archive was
    // being taken out did nothing until the whole copy was done. A stopped copy is removed, never kept for the next time.
    if rf_archive::extract_with(archive, &dir, &opts, progress, cancelled).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let Some(real) = taken_out(&dir, &written).filter(|p| p.exists()) else {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    };
    note_as_made(&dir);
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
    resolved_with(archive, inner, &|| false, &mut |_| {})
}

/// [`resolved`] that stops taking a nested archive out when `cancelled` says so (the place is then left as it was given), and tells
/// how far it is: each level counts from the start.
pub(crate) fn resolved_with(archive: PathBuf, inner: PathBuf, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> (PathBuf, PathBuf) {
    match nested_at(&archive, &inner) {
        Some((member, rest)) => match nested_copy(&archive, &member, cancelled, progress) {
            Some(real) => resolved_with(real, rest, cancelled, progress),
            None => (archive, inner),
        },
        None => (archive, inner),
    }
}

/// The real file for a path that is itself an archive inside another archive (`A.zip\B.zip`)
/// so that a command on it works on a file. None for anything else, and when it was stopped (issue 3173), like for a copy that
/// cannot be made. Disk access: a big one takes minutes, so `progress` goes to the operation's card (issue 4087).
pub fn member_file(path: &Path, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> Option<PathBuf> {
    let (archive, inner) = split_inside(path)?;
    let (real, rest) = resolved_with(archive.clone(), inner, cancelled, progress);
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
    list_inside_until(archive, inner, &|| false)
}

/// [`list_inside`], given up once `stop` says so (issue 8945).
pub fn list_inside_until(archive: &Path, inner: &Path, stop: &dyn Fn() -> bool) -> anyhow::Result<Vec<Entry>> {
    let l = listing_until(archive, stop)?;
    let prefix = member_prefix(inner);
    // Sort without regard to case, but keep both spellings when the archive has both (#5103).
    let mut out: BTreeMap<(String, String), Entry> = BTreeMap::new();
    for e in l.iter() {
        let p = e.path.replace('\\', "/");
        let Some(rest) = p.trim_matches('/').strip_prefix(&prefix).filter(|rest| !rest.is_empty()) else { continue };
        match rest.split_once('/') {
            // a deeper entry: its first component is a folder here
            Some((dir, _)) => {
                out.entry((dir.to_lowercase(), dir.to_string())).or_insert_with(|| Entry::new(dir, EntryKind::Dir, 0, e.modified_ms, 0, 0x10));
            }
            None => {
                let kind = if e.is_dir { EntryKind::Dir } else { EntryKind::File };
                // read-only; encrypted members carry the Windows "encrypted" bit (a lock in the list)
                let attrs = if e.is_dir { 0x10 } else { 0x01 | if e.encrypted { rf_core::attrs::ENCRYPTED } else { 0 } };
                out.insert((rest.to_lowercase(), rest.to_string()), Entry::new(rest, kind, e.size, e.modified_ms, 0, attrs));
            }
        }
    }
    Ok(out.into_values().collect())
}

/// The items anywhere below `inner` whose name `is_match` takes, at most `max`, each with the folder it is in, written below `root`
/// (the place searched, as the window shows it). Enter in the search box inside an archive (issue 2993: it went to the disk walk,
/// which answered "folder not found" for the archive file). Disk access.
pub fn search_inside(archive: &Path, inner: &Path, root: &Path, is_match: &dyn Fn(&str) -> bool, max: usize) -> anyhow::Result<Vec<(Entry, PathBuf)>> {
    Ok(matching(&listing(archive)?, &member_prefix(inner), root, is_match, max))
}

fn matching(list: &[rf_archive::ArchiveEntry], prefix: &str, root: &Path, is_match: &dyn Fn(&str) -> bool, max: usize) -> Vec<(Entry, PathBuf)> {
    let mut out = Vec::new();
    // (many archives have no entry for a folder: folders are told by the paths of what is in them, and listed once)
    let mut folders = std::collections::HashSet::new();
    for e in list {
        let p = e.path.replace('\\', "/");
        let Some(rest) = p.trim_matches('/').strip_prefix(prefix).filter(|rest| !rest.is_empty()) else { continue };
        let parts: Vec<&str> = rest.split('/').collect();
        let mut at = root.to_path_buf();
        for (i, name) in parts.iter().enumerate() {
            if out.len() >= max {
                return out;
            }
            let is_dir = i + 1 < parts.len() || e.is_dir;
            let here = at.join(name);
            if (!is_dir || folders.insert(here.clone())) && is_match(name) {
                // as `list_inside` shows them: read-only, encrypted members with the lock
                let attrs = if is_dir { 0x10 } else { 0x01 | if e.encrypted { rf_core::attrs::ENCRYPTED } else { 0 } };
                let (kind, size) = if is_dir { (EntryKind::Dir, 0) } else { (EntryKind::File, e.size) };
                out.push((Entry::new(name, kind, size, e.modified_ms, 0, attrs), at.clone()));
            }
            at = here;
        }
    }
    out
}

/// Where items opened or copied out of archives are extracted.
pub(crate) fn temp_root() -> PathBuf {
    std::env::temp_dir().join("rustyfiles-arsiv")
}

/// The copies the last drag out of an archive was made of, each with the member it was extracted from, and the stamp (change
/// time and size) of each archive they came from. A drop only sees the copies in TEMP; let go in the archive's folder they came
/// from they were added to it again as "x (2)".
struct DraggedCopies {
    pairs: Vec<(PathBuf, PathBuf)>,
    archives: Vec<(PathBuf, i64, u64)>,
    stamps: Vec<Option<Vec<(PathBuf, i64, u64)>>>,
}

static DRAGGED: Mutex<Option<DraggedCopies>> = Mutex::new(None);

/// An archive's stamp for [`DraggedCopies`]: when it last changed and how big it is.
fn archive_stamp(p: &Path) -> (i64, u64) {
    (mtime_ms(p), std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
}

/// The stamp of a copy right after extraction: its change time and size and for a folder the same for everything inside it.
/// None when any part cannot be read. A copy edited or thinned out after extraction stamps differently and is not reused.
fn copy_stamp(root: &Path) -> Option<Vec<(PathBuf, i64, u64)>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let meta = std::fs::symlink_metadata(&path).ok()?;
        let changed = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        out.push((path.clone(), changed, if meta.is_dir() { 0 } else { meta.len() }));
        if meta.is_dir() {
            let mut kids: Vec<PathBuf> = std::fs::read_dir(&path).ok()?.map(|e| e.map(|e| e.path())).collect::<Result<_, _>>().ok()?;
            kids.sort();
            stack.extend(kids);
        }
    }
    out.sort();
    Some(out)
}

/// Remembers that `copies` were extracted from `members` (in order) for a drag out of an archive.
pub(crate) fn note_dragged(members: &[PathBuf], copies: &[PathBuf]) {
    let mut archives: Vec<(PathBuf, i64, u64)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for m in members {
        if let Some((archive, _)) = split(m)
            && seen.insert(archive.clone())
        {
            let (changed, size) = archive_stamp(&archive);
            archives.push((archive, changed, size));
        }
    }
    let stamps = copies.iter().map(|c| copy_stamp(c)).collect();
    if let Ok(mut d) = DRAGGED.lock() {
        *d = Some(DraggedCopies { pairs: copies.iter().cloned().zip(members.iter().cloned()).collect(), archives, stamps });
    }
}

/// The archive members a drop's `sources` were extracted from, when every one of them is a copy made for the last drag out of an
/// archive; None for anything else.
pub(crate) fn dragged_members(sources: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let d = DRAGGED.lock().ok()?;
    let pairs = &d.as_ref()?.pairs;
    if sources.len() <= 32 {
        return sources.iter().map(|s| pairs.iter().find(|(copy, _)| copy == s).map(|(_, m)| m.clone())).collect();
    }
    let mut by_copy: HashMap<&Path, &PathBuf> = HashMap::with_capacity(pairs.len());
    for (copy, member) in pairs {
        by_copy.entry(copy.as_path()).or_insert(member);
    }
    sources.iter().map(|s| by_copy.get(s.as_path()).map(|m| (*m).clone())).collect()
}

/// The copies in `pairs` (copy, member) for `items`, in the items' order; None when an item is not among the members. Pure.
fn copies_for(pairs: &[(PathBuf, PathBuf)], items: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if items.len() <= 32 {
        return items.iter().map(|i| pairs.iter().find(|(_, m)| m == i).map(|(copy, _)| copy.clone())).collect();
    }
    let mut by_member: HashMap<&Path, &PathBuf> = HashMap::with_capacity(pairs.len());
    for (copy, member) in pairs {
        by_member.entry(member.as_path()).or_insert(copy);
    }
    items.iter().map(|i| by_member.get(i.as_path()).map(|c| (*c).clone())).collect()
}

/// The copies of the last drag out of an archive, for dragging the same members again (issue 7116): a drag that was let go
/// without a drop extracted them into a new temp folder, and the next drag of the same selection extracted them all again into
/// another one. The copies stand while every archive they came from is unchanged and every copy still stamps as it did right
/// after extraction; None when anything has moved so the drag extracts afresh.
pub(crate) fn dragged_copies(items: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let d = DRAGGED.lock().ok()?;
    let d = d.as_ref()?;
    if d.archives.iter().any(|(archive, changed, size)| archive_stamp(archive) != (*changed, *size)) {
        return None;
    }
    let copies = copies_for(&d.pairs, items)?;
    let mut first_at: HashMap<&Path, usize> = HashMap::new();
    if copies.len() > 32 {
        first_at.reserve(d.pairs.len());
        for (i, (copy, _)) in d.pairs.iter().enumerate() {
            first_at.entry(copy.as_path()).or_insert(i);
        }
    }
    let unchanged = copies.iter().all(|c| {
        let at = if copies.len() > 32 { first_at.get(c.as_path()).copied() } else { d.pairs.iter().position(|(copy, _)| copy == c) };
        at.and_then(|i| d.stamps.get(i))
            .and_then(|stamp| stamp.as_ref())
            .is_some_and(|stamp| copy_stamp(c).as_ref() == Some(stamp))
    });
    unchanged.then_some(copies)
}

/// Extracts the given items (paths inside archives) into a new temp folder per archive and
/// returns where each one landed, in order. Only the selected members are decoded; paths that
/// exist on disk pass through unchanged.
pub fn extract_items(paths: &[PathBuf], cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> anyhow::Result<Vec<PathBuf>> {
    extract_items_max(paths, None, cancelled, progress)
}

/// What became of asking for an archive's password.
pub enum Asked {
    Password(Zeroizing<String>),
    /// The question was closed, or the operation cancelled.
    Closed,
    /// There is no window to ask in.
    NoWindow,
}

/// Asks for an archive's password (`true`: the last one was wrong) and waits for the answer, or for the operation to be cancelled.
pub type AskPassword<'a> = &'a dyn Fn(&Path, bool, &dyn Fn() -> bool) -> Asked;

/// [`extract_items`] for something the user asked for: a password that is needed is asked for, and the work goes on with it.
///
/// WHY (issue 6365): with passwords not remembered the one typed to look into the archive is gone once its list is read, and opening
/// or copying anything out of it ended with "This archive is password protected".
pub fn extract_items_asking(paths: &[PathBuf], ask: AskPassword, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> anyhow::Result<Vec<PathBuf>> {
    extract_items_with(paths, None, None, Some(ask), cancelled, progress)
}

/// [`extract_items_asking`], unpacking under `base_dir` when given so free-space checks run on the destination drive
/// instead of `%TEMP%` (issue 6749).
pub fn extract_items_into_asking(
    paths: &[PathBuf],
    base_dir: Option<&Path>,
    ask: AskPassword,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(rf_archive::Progress),
) -> anyhow::Result<Vec<PathBuf>> {
    extract_items_with(paths, base_dir, None, Some(ask), cancelled, progress)
}

/// Creates a temporary staging folder inside `dest` for unpacking archive items onto the destination drive (issue 6749).
/// Returns `None` if `dest` is not a local writable directory, or is on the drive of the usual temporary folder: nothing is gained
/// there, and the folder of the user (one a cloud program follows, say) stays free of ours. The folder is hidden while it is there.
pub fn staging_dir_on(dest: &Path) -> Option<PathBuf> {
    if !dest.is_dir() || on_one_drive(dest, &std::env::temp_dir()) {
        return None;
    }
    staging_dir_in(dest)
}

/// By the drive letter or `\\server\share` alone: a mounted folder that leads to another disk is unpacked in the usual place.
#[cfg(windows)]
fn on_one_drive(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().trim_start_matches(r"\\?\").to_lowercase());
    root(a) == root(b)
}

#[cfg(not(windows))]
fn on_one_drive(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let drive = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    drive(a) == drive(b)
}

fn staging_dir_in(dest: &Path) -> Option<PathBuf> {
    static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let n = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = dest.join(format!(".rustyfiles-unpack-{}-{stamp:x}{n}", std::process::id()));
    std::fs::create_dir(&dir).ok()?;
    // (elsewhere the dot in front of the name hides it)
    #[cfg(windows)]
    let _ = rf_win::fileinfo::set_flags(&dir, None, Some(true));
    Some(dir)
}

/// [`options`] for extracting `archive`, asking for its password when it needs one that is not known. `None` when the question was
/// closed. For an archive inside another archive, once its copy is out: [`needs_password_now`] does not ask about those.
pub fn options_asking(archive: &Path, ask: AskPassword, cancelled: &dyn Fn() -> bool) -> Option<rf_archive::Options> {
    let mut opts = options(archive);
    if opts.password.is_none() && rf_archive::needs_password(archive).unwrap_or(false) {
        match ask(archive, false, cancelled) {
            Asked::Password(pw) => {
                keep_typed(archive, &pw);
                opts.password = Some(pw);
            }
            Asked::Closed => return None,
            // (the extraction then says that a password is needed)
            Asked::NoWindow => {}
        }
    }
    Some(opts)
}

/// The question of [`extract_items_asking`] for a worker thread: shown in a main window, waited for on the worker.
pub fn password_asker(cx: &mut gpui::App) -> impl Fn(&Path, bool, &dyn Fn() -> bool) -> Asked + Send + 'static {
    use futures::StreamExt as _;
    use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<(PathBuf, bool, Sender<Asked>)>();
    cx.spawn(async move |cx| {
        while let Some((archive, wrong, reply)) = rx.next().await {
            // (closing the question drops its buttons and `got` with them: the worker sees the reply's end)
            let got = reply.clone();
            let shown = cx.update(|cx| {
                crate::status_center::ask_secret_in_front(cx, archive, wrong, move |pw, _| {
                    let _ = got.send(Asked::Password(pw));
                })
            });
            if !shown {
                let _ = reply.send(Asked::NoWindow);
            }
        }
    })
    .detach();
    move |archive: &Path, wrong: bool, cancelled: &dyn Fn() -> bool| {
        // One question at a time: a second one takes the place of the first in the window, and the first one's operation then ended
        // as if its question had been closed (several protected archives inside one archive, extracted together).
        static ASKING: Mutex<()> = Mutex::new(());
        let _turn = loop {
            match ASKING.try_lock() {
                Ok(turn) => break turn,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) if cancelled() => return Asked::Closed,
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        };
        let (reply, answer) = channel();
        if tx.unbounded_send((archive.to_path_buf(), wrong, reply)).is_err() {
            return Asked::NoWindow;
        }
        loop {
            match answer.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(a) => return a,
                Err(RecvTimeoutError::Timeout) if !cancelled() => {}
                Err(_) => return Asked::Closed,
            }
        }
    }
}

/// The most a copy made without the user asking for it (the preview pane, DirectLook following the selection) may write: a member
/// whose stream is far bigger than its header says is stopped there (a private security report: such a copy could fill TEMP).
const AUTO_COPY_MAX: u64 = PREVIEW_EXTRACT_RESTED_MAX + (64 << 20);

/// [`extract_items`] with a limit on the bytes written (see `rf_archive::Options::max_bytes`).
pub fn extract_items_max(paths: &[PathBuf], max_bytes: Option<u64>, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(rf_archive::Progress)) -> anyhow::Result<Vec<PathBuf>> {
    extract_items_with(paths, None, max_bytes, None, cancelled, progress)
}

fn extract_items_with(
    paths: &[PathBuf],
    base_dir: Option<&Path>,
    max_bytes: Option<u64>,
    ask: Option<AskPassword>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(rf_archive::Progress),
) -> anyhow::Result<Vec<PathBuf>> {
    if base_dir.is_none() {
        clean_temp();
    }
    let mut out: Vec<PathBuf> = paths.to_vec();
    // A.zip can hold both a.txt and A.txt (#5103). Give each spelling a separate temp folder
    // on Windows, otherwise the two returned paths can both read the first file's contents.
    let mut counts = HashMap::new();
    let mut groups: BTreeMap<(PathBuf, usize), (Vec<usize>, Vec<PathBuf>)> = BTreeMap::new();
    for (i, p) in paths.iter().enumerate() {
        if p.exists() {
            continue;
        }
        let Some((a, inner)) = split(p) else { continue };
        // Resolve only the containing folder (issue 2973). In A.zip/B.zip/C.zip, C.zip is a file
        // to copy out of B.zip. Entering C.zip too lost its parent and left us looking in A.zip.
        let (a, inner) = match (inner.parent(), inner.file_name()) {
            (Some(parent), Some(name)) => {
                let (archive, folder) = resolved_with(a, parent.to_path_buf(), cancelled, progress);
                (archive, folder.join(name))
            }
            _ => (a, inner),
        };
        if cancelled() {
            return Err(rf_archive::Cancelled.into());
        }
        let batch = if cfg!(windows) {
            let key = (a.clone(), inner.to_string_lossy().replace('\\', "/").to_lowercase());
            let count = counts.entry(key).or_insert(0);
            *count += 1;
            *count
        } else { 0 };
        let (idx, inners) = groups.entry((a, batch)).or_default();
        idx.push(i);
        inners.push(inner);
    }
    static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    for ((archive, _), (idx, inners)) in groups {
        let stem = archive.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let n = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = base_dir.map_or_else(temp_root, Path::to_path_buf).join(format!("{stem}-{stamp:x}{n}"));
        let mut opts = options(&archive);
        let written: Vec<PathBuf> = written_insides(&archive, &inners.iter().map(|p| p.as_path()).collect::<Vec<_>>());
        opts.only = written.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
        opts.only_case_sensitive = true;
        opts.max_bytes = max_bytes;
        while let Err(e) = rf_archive::extract_with(&archive, &dir, &opts, progress, cancelled) {
            let _ = std::fs::remove_dir_all(&dir);
            let (Some(wrong), Some(ask)) = (password_problem(&e), ask) else { return Err(e) };
            if wrong {
                forget_wrong(&archive, opts.password.as_ref());
            }
            match ask(&archive, wrong, cancelled) {
                Asked::Password(pw) => {
                    keep_typed(&archive, &pw);
                    opts.password = Some(pw);
                }
                Asked::Closed => return Err(rf_archive::Cancelled.into()),
                Asked::NoWindow => return Err(e),
            }
        }
        for ((i, inner), at) in idx.into_iter().zip(inners).zip(written) {
            let Some(p) = taken_out(&dir, &at).filter(|p| p.exists()) else {
                let _ = std::fs::remove_dir_all(&dir);
                anyhow::bail!("{}: {}", t!("Arşivde bulunamadı"), inner.display());
            };
            out[i] = p;
        }
        if base_dir.is_none() {
            note_as_made(&dir);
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
/// still holds open may refuse removal on Windows and is left for a later clean. One with a file that was saved since is kept, and
/// is not counted ([`keeps`]).
pub fn clean_temp() {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    if now.saturating_sub(last) < 60_000 || LAST.compare_exchange(last, now, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed).is_err() {
        return;
    }
    clean_temp_in(&temp_root(), TEMP_MAX_BYTES);
}

/// A file beside the temp copies of a cut that waits for its paste (`shell_view::delete_once_moved`). The size limit leaves such a
/// folder alone, whichever running rustyfiles cleans. The age limit does not: a mark left by a crash must not keep it for ever.
pub(crate) const CUT_WAITS: &str = ".rustyfiles-cut-waits";

/// Whether `sources` are the temp copies of a cut from a server or a phone that waits for its paste.
///
/// WHY (found by Leonardottavi, PR 5327): the originals are deleted once a paste has moved these copies away. Undo of that paste would
/// move the only copy there is back into the temp folder, which is cleaned after two days, so such a paste gets no Undo.
pub(crate) fn of_a_waiting_cut(sources: &[PathBuf]) -> bool {
    sources.iter().filter_map(|p| p.parent()).any(|dir| dir.join(CUT_WAITS).exists())
}

/// A file beside the temp copies that were put on the clipboard, holding the clipboard's sequence number at that moment. While the
/// number is still the same they can be pasted, and the size limit leaves them alone, whichever running rustyfiles cleans.
///
/// WHY (issue 5138): with more than the limit copied out of an archive, the next extraction (the preview pane showing another member
/// is one) deleted the copies before they were pasted.
const ON_CLIPBOARD: &str = ".rustyfiles-on-clipboard";

/// Marks the temp folders of `copies`, just put on the clipboard (see [`ON_CLIPBOARD`]).
pub(crate) fn mark_on_clipboard(copies: &[PathBuf]) {
    let sequence = rf_win::clipboard::sequence().to_string();
    let root = temp_root();
    let folders: std::collections::HashSet<_> = copies.iter().filter_map(|p| p.strip_prefix(&root).ok()?.components().next()).collect();
    for folder in folders {
        // (a new file only: a member copied out of the archive can have this name)
        let marked = std::fs::File::create_new(root.join(folder).join(ON_CLIPBOARD)).and_then(|mut f| f.write_all(sequence.as_bytes()));
        if let Err(e) = marked {
            log::warn!("clipboard: the copies could not be marked: {e}");
        }
    }
}

fn on_clipboard(folder: &Path) -> bool {
    let mark = folder.join(ON_CLIPBOARD);
    // (a member of the archive with this name can be a link or any size: only a plain file is read, and no more than a number needs)
    if !std::fs::symlink_metadata(&mark).is_ok_and(|m| m.is_file() && m.len() <= 10) {
        return false;
    }
    let mut text = String::new();
    std::fs::File::open(&mark).is_ok_and(|f| f.take(10).read_to_string(&mut text).is_ok()) && text == rf_win::clipboard::sequence().to_string()
}

/// The end of the name of the file beside a folder of temp copies, with the size and the time each copy was made with (JSON). It tells
/// a copy that was saved since from an untouched one. Beside the folder, so that it is never among the copies.
///
/// WHY: a file opened from an archive is saved to its temp copy, and that copy is the only place with the change until it goes into
/// the archive (never, for one that cannot be written). The next extraction deleted it: after two days, or at once when the copies
/// were over the size limit.
const AS_MADE: &str = ".as-made";

/// The size of a file and its modified time in milliseconds.
type State = (u64, u64);

fn unix_ms(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn state(m: &std::fs::Metadata) -> State {
    (m.len(), m.modified().map_or(0, unix_ms))
}

/// The metadata of a file that could be deleted now: an error for one a program holds open. The file itself is asked, as its folder's
/// listing can be behind while it is written.
fn free_metadata(path: &Path) -> std::io::Result<std::fs::Metadata> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // DELETE | FILE_READ_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT: a link itself, not its target
        std::fs::File::options().access_mode(0x1_0080).custom_flags(0x0220_0000).open(path)?.metadata()
    }
    #[cfg(not(windows))]
    std::fs::symlink_metadata(path)
}

/// Every file under `dir` by its path there, without our own marks. `free`: see [`free_metadata`]. `None`: not all could be read.
fn states(dir: &Path, free: bool) -> Option<HashMap<String, State>> {
    let mut all = HashMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        for e in std::fs::read_dir(&at).ok()? {
            let e = e.ok()?;
            let path = e.path();
            if e.file_type().ok()?.is_dir() {
                left.push(path);
                continue;
            }
            if at == dir && [CUT_WAITS, ON_CLIPBOARD].iter().any(|mark| e.file_name() == *mark) {
                continue;
            }
            match if free { free_metadata(&path) } else { e.metadata() } {
                Ok(m) => all.insert(path.strip_prefix(dir).ok()?.to_string_lossy().into_owned(), state(&m)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
        }
    }
    Some(all)
}

fn as_made_file(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(AS_MADE);
    name.into()
}

/// How the copies in `dir` were made. `Ok(None)`: it was never written down.
fn as_made(dir: &Path) -> std::io::Result<Option<HashMap<String, State>>> {
    match std::fs::read(as_made_file(dir)) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes down how the copies in `dir`, a new folder under [`temp_root`], were made (see [`AS_MADE`]): before anyone is given them.
pub(crate) fn note_as_made(dir: &Path) {
    let Some(made) = states(dir, false) else { return };
    if let Err(e) = serde_json::to_vec(&made).map_err(Into::into).and_then(|text| std::fs::write(as_made_file(dir), text)) {
        log::warn!("archive: how the copies were made could not be written down: {e}");
    }
}

/// The folder under [`temp_root`] that `copy` is in.
fn copy_folder(copy: &Path) -> Option<PathBuf> {
    let root = temp_root();
    let folder = copy.strip_prefix(&root).ok()?.components().next()?;
    Some(root.join(folder))
}

/// `copy` in `dir` is in its archive as it was at `went`: it is cleaned like an untouched one again, unless it was saved since.
fn note_put_back(dir: &Path, copy: &Path, went: State) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (Ok(Some(mut made)), Ok(name)) = (as_made(dir), copy.strip_prefix(dir)) else { return };
    made.insert(name.to_string_lossy().into_owned(), went);
    // (cut short, it cannot be read, and the folder is kept)
    if let Err(e) = serde_json::to_vec(&made).map_err(Into::into).and_then(|text| std::fs::write(as_made_file(dir), text)) {
        log::warn!("archive: the saved copy could not be noted: {e}");
    }
}

/// Whether the clean leaves `dir`, a folder of copies, alone: a file in it was saved or added since, is open in a
/// program, or that cannot be told. A file that is gone is no change.
fn keeps(dir: &Path) -> bool {
    let (Some(now), Ok(then)) = (states(dir, true), as_made(dir)) else { return true };
    if let Some(then) = then {
        return now.iter().any(|(name, state)| then.get(name) != Some(state));
    }
    // Nothing written down: a folder of an older version. What comes out of an archive has the archive's older time (2 s: or none).
    // Copies from a server or a phone are most often only pasted, and their times say nothing.
    // The time the folder was made, not changed: a program that saves a new file and renames it changes the folder after the file.
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let from_a_device = ["ftp-", "cihaz-onizleme-", "cihaz-"].iter().any(|p| name.strip_prefix(p).is_some_and(|n| n.bytes().all(|b| b.is_ascii_hexdigit())));
    let made = std::fs::metadata(dir).and_then(|m| m.created());
    !from_a_device && made.map_or(true, |made| now.values().any(|s| s.1 > unix_ms(made) + 2000))
}

/// Deletes a folder of copies and what was written down about it.
fn remove_copies(dir: &Path) -> bool {
    let gone = std::fs::remove_dir_all(dir).is_ok();
    if gone {
        let _ = std::fs::remove_file(as_made_file(dir));
    }
    gone
}

/// How many bytes `dir` was made with, from what was written down beside it, plus our
/// own marks in it. `None`: nothing readable was written down. For a folder the clean
/// may delete this is never less than it holds now: a file saved or added since makes
/// [`keeps`] leave the folder alone and out of the counted total, and a file that is
/// gone only makes the folder smaller than this.
fn as_made_bytes(dir: &Path) -> Option<u64> {
    let made = as_made(dir).ok()??;
    let marks: u64 = [CUT_WAITS, ON_CLIPBOARD].iter().filter_map(|mark| std::fs::metadata(dir.join(mark)).ok()).map(|m| m.len()).sum();
    Some(made.values().map(|state| state.0).fold(marks, u64::saturating_add))
}

fn clean_temp_in(root: &Path, max_bytes: u64) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let old = std::time::Duration::from_secs(2 * 24 * 3600);
    let mut folders: Vec<(std::time::SystemTime, PathBuf, u64, bool)> = Vec::new();
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if !m.is_dir() {
            // (the folder it was about is gone: deleted by another program, or by an older version)
            if e.path().to_string_lossy().strip_suffix(AS_MADE).is_some_and(|dir| !Path::new(dir).exists()) {
                let _ = std::fs::remove_file(e.path());
            }
            continue;
        }
        let made = m.created().or_else(|_| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if made.elapsed().is_ok_and(|a| a > old) {
            if !keeps(&e.path()) {
                remove_copies(&e.path());
            }
        } else if !e.path().join(CUT_WAITS).exists() && !on_clipboard(&e.path()) {
            // walking every young folder to total it, a minute apart, is the cost of a
            // clean that usually deletes nothing: what was written down answers first
            match as_made_bytes(&e.path()) {
                Some(bytes) => folders.push((made, e.path(), bytes, true)),
                None => folders.push((made, e.path(), folder_bytes(&e.path()), false)),
            }
        }
    }
    folders.sort_by_key(|f| f.0);
    let sum = |folders: &[(std::time::SystemTime, PathBuf, u64, bool)]| folders.iter().map(|f| f.2).fold(0, u64::saturating_add);
    if sum(&folders) <= max_bytes {
        // the folders that may be deleted hold no more than this between them (see
        // `as_made_bytes`), so the old walk would have deleted nothing either
        return;
    }
    // over the limit on paper: the exact sizes, as before, before anything is deleted
    for folder in folders.iter_mut().filter(|f| f.3) {
        folder.2 = folder_bytes(&folder.1);
        folder.3 = false;
    }
    if sum(&folders) > max_bytes {
        folders.retain(|(_, path, _, _)| !keeps(path));
    }
    let mut total = sum(&folders);
    for (_, path, bytes, _) in folders {
        if total <= max_bytes {
            break;
        }
        if remove_copies(&path) {
            total = total.saturating_sub(bytes);
        }
    }
}

/// Opens items inside archives: extracts just them (Status Center shows progress and errors),
/// then opens each with its default app. A file saved there is asked about (`archive_edits`).
pub fn open_items(cx: &mut gpui::App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let title = format!("{} {}", t!("Arşivden açılıyor:"), names(&paths));
    let ask = password_asker(cx);
    let (taken_out, copies) = futures::channel::oneshot::channel();
    crate::archive_edits::follow(cx, copies);
    let open = OpenPlace::of_items(&paths);
    crate::status_center::start(cx, title, move |t| {
        let _open = open;
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let real = match extract_items_asking(&paths, &ask, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        let _ = taken_out.send(crate::archive_edits::opened(&paths, &real));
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
/// thread so `action` must not block there. `action` opens the files: one that is saved then is asked about (`archive_edits`).
pub fn with_real_items(cx: &mut gpui::App, paths: Vec<PathBuf>, action: impl FnOnce(Vec<PathBuf>) -> anyhow::Result<()> + Send + 'static) {
    with_copies(cx, paths, true, action);
}

/// [`with_real_items`]; `opens`: the copies are opened, not copied on.
fn with_copies(cx: &mut gpui::App, paths: Vec<PathBuf>, opens: bool, action: impl FnOnce(Vec<PathBuf>) -> anyhow::Result<()> + Send + 'static) {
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
    let ask = password_asker(cx);
    let taken_out = opens.then(|| {
        let (taken_out, copies) = futures::channel::oneshot::channel();
        crate::archive_edits::follow(cx, copies);
        taken_out
    });
    let open = OpenPlace::of_items(&paths);
    crate::status_center::start(cx, title, move |t| {
        let _open = open;
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let real = match extract_items_asking(&paths, &ask, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        if let Some(taken_out) = taken_out {
            let _ = taken_out.send(crate::archive_edits::opened(&paths, &real));
        }
        action(real)?;
        Ok(true)
    });
}

/// Whether a drop's `sources` are still inside an archive: our own windows get the members themselves while the drag's copies are
/// being extracted (issue 5819, `rf_win::dnd::drag_out_deferred`). (The names first: `needs_extract` asks the disk.)
pub(crate) fn dropped_from_inside(sources: &[PathBuf]) -> bool {
    sources.first().is_some_and(|p| is_browsable_path_by_name(p)) && needs_extract(sources)
}

/// Extracts such a drop's `sources` with progress in the Status Center, then goes on with the copies on the interface thread.
/// Nothing is done when the extraction fails or is cancelled.
pub(crate) fn extract_dropped(cx: &mut gpui::App, sources: Vec<PathBuf>, then: impl FnOnce(Vec<PathBuf>, &mut gpui::App) + 'static) {
    let (tx, rx) = futures::channel::oneshot::channel();
    with_copies(cx, sources, false, move |real| {
        // (copied to where they go, like the copies of a drag: a move would be asked for on the same drive)
        rf_win::dnd::mark_copy_only(&real, std::time::Duration::from_secs(60));
        let _ = tx.send(real);
        Ok(())
    });
    cx.spawn(async move |cx| {
        if let Ok(real) = rx.await {
            cx.update(|cx| then(real, cx));
        }
    })
    .detach();
}

/// Copies out of an archive, a phone or a server that have not put their files on the clipboard yet (see [`copy_pending`]).
static PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Holds one copy in [`PENDING`] for as long as it runs.
pub(crate) struct Pending;
impl Pending {
    pub(crate) fn begin() -> Pending {
        PENDING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Pending
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether a paste must wait: a copy is still fetching its files and the clipboard is empty until it has them. Issue 475: a paste
/// made while a phone's files were pulled found an empty clipboard and did nothing, without a word. Issue 5138: the same with a
/// large archive. Something else copied meanwhile is pasted at once.
pub(crate) fn copy_pending() -> bool {
    PENDING.load(std::sync::atomic::Ordering::SeqCst) > 0 && !rf_win::clipboard::can_paste()
}

/// Whether Paste is offered: there is something to paste, or a copy is still fetching it and the paste waits for that.
///
/// WHY not the clipboard alone: it is empty until the files are out, and nothing draws the toolbar again when they are, so its
/// Paste button stayed dim after a copy out of an archive (issue 7159).
pub(crate) fn can_paste() -> bool {
    PENDING.load(std::sync::atomic::Ordering::SeqCst) > 0 || rf_win::clipboard::can_paste()
}

/// [`can_paste`] for a place that takes files only (a cloud folder): text or a picture on the clipboard does not count.
pub(crate) fn can_paste_files() -> bool {
    PENDING.load(std::sync::atomic::Ordering::SeqCst) > 0 || rf_win::clipboard::has_files()
}

/// Ctrl+C on items inside an archive: the clipboard is emptied at once (a quick paste must not
/// paste what was there before), the items are extracted, then the copies go on the clipboard
/// unless something else was copied meanwhile. Cut copies: the archive is left as it is.
pub fn copy_items(cx: &mut gpui::App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    // (Linux: what another program has copied until now is older than this copy. Seen here, it is not taken for new at the paste.)
    #[cfg(target_os = "linux")]
    crate::linux_clipboard::pull(cx);
    let (tx, rx) = std::sync::mpsc::channel();
    rf_win::sta::run(move |owner| {
        if let Err(e) = rf_win::clipboard::clear(owner) {
            log::warn!("clipboard: {e:#}");
        }
        let _ = tx.send(rf_win::clipboard::sequence());
    });
    let title = format!("{} {}", t!("Arşivden kopyalanıyor:"), names(&paths));
    let pending = Pending::begin();
    let ask = password_asker(cx);
    let open = OpenPlace::of_items(&paths);
    crate::status_center::start(cx, title, move |t| {
        let _open = open;
        // (held until the files are on the clipboard, or the copy gave up)
        let _pending = pending;
        let seq = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0);
        let cancel = t.cancel.clone();
        let mut prog = crate::status_center::archive_progress_pub(&t);
        let seq = std::cell::Cell::new(seq);
        let ask = |archive: &Path, wrong: bool, cancelled: &dyn Fn() -> bool| {
            let answer = ask(archive, wrong, cancelled);
            // (the password itself may have been copied from a password manager: that is not the "something else" looked for below)
            seq.set(rf_win::clipboard::sequence());
            answer
        };
        let real = match extract_items_asking(&paths, &ask, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut prog) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
            Err(e) => return Err(e),
        };
        if rf_win::clipboard::sequence() != seq.get() {
            // the user copied something else in the meantime: keep that
            return Ok(true);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::set_files(owner, &real, rf_win::fileops::Transfer::Copy).map(|()| mark_on_clipboard(&real)));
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
    let open = OpenPlace::new(path.clone());
    std::thread::spawn(move || {
        let _open = open;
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
    /// Issue 7159: Paste is offered while a copy out of an archive is still fetching its files.
    #[test]
    fn paste_is_offered_while_a_copy_fetches_its_files() {
        let pending = super::Pending::begin();
        assert!(super::can_paste() && super::can_paste_files());
        drop(pending);
    }

    #[test]
    fn folders_on_a_server_and_in_an_archive_are_not_measured() {
        use std::path::Path;
        for none in ["ftp://192.0.2.1:6969/DCIM", "sftp://host/home", r"C:\x\a.zip\docs"] {
            assert!(!super::folder_has_size(Path::new(none)), "{none}");
        }
        for some in [r"C:\x\docs", r"\\nas\share\docs"] {
            assert!(super::folder_has_size(Path::new(some)), "{some}");
        }
    }

    use super::*;

    #[test]
    fn the_same_members_dragged_again_take_the_copies_of_the_last_drag() {
        let pairs = vec![
            (PathBuf::from("temp/a.txt"), PathBuf::from("x.zip/a.txt")),
            (PathBuf::from("temp/b.txt"), PathBuf::from("x.zip/b.txt")),
        ];
        // the order the drag hands them over, which starts at the grabbed one
        assert_eq!(
            copies_for(&pairs, &[PathBuf::from("x.zip/b.txt"), PathBuf::from("x.zip/a.txt")]),
            Some(vec![PathBuf::from("temp/b.txt"), PathBuf::from("temp/a.txt")])
        );
        // a member the last drag did not extract takes the whole drag back to extracting
        assert_eq!(copies_for(&pairs, &[PathBuf::from("x.zip/a.txt"), PathBuf::from("x.zip/c.txt")]), None);
    }

    #[test]
    fn a_copy_changed_after_extraction_stamps_differently() {
        let dir = std::env::temp_dir().join(format!("rf-av-copystamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"a").unwrap();
        std::fs::write(folder.join("b.txt"), b"b").unwrap();
        let file = dir.join("file.txt");
        std::fs::write(&file, b"one").unwrap();
        // an untouched copy stamps the same twice
        assert_eq!(copy_stamp(&folder), copy_stamp(&folder));
        assert_eq!(copy_stamp(&file), copy_stamp(&file));
        // a file taken out of a dragged folder changes the folder stamp
        let folder_stamp = copy_stamp(&folder);
        std::fs::remove_file(folder.join("b.txt")).unwrap();
        assert_ne!(copy_stamp(&folder), folder_stamp);
        // an edited copy changes its own stamp
        let file_stamp = copy_stamp(&file);
        std::fs::write(&file, b"one two").unwrap();
        assert_ne!(copy_stamp(&file), file_stamp);
        // a copy that is gone has no stamp and cannot be reused
        assert_eq!(copy_stamp(&dir.join("yok.txt")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
    fn a_disk_image_mounts_only_when_the_setting_is_on_and_windows_has_the_mount_verb() {
        let iso = Path::new(r"C:\Games\setup.ISO");
        // setting off: never mounts and never queries the registry
        assert!(!mounts_as_disk_image_with(iso, false, |_| panic!("must not query verb when off")));
        // setting on + Windows has the mount verb: mounts instead of browsing
        assert!(mounts_as_disk_image_with(iso, true, |_| true));
        // setting on + another app took over .iso (no mount verb): falls back to browsing as a folder
        assert!(!mounts_as_disk_image_with(iso, true, |_| false));
        // non-disk-image archives and split .iso.001 parts are never treated as mountable disk images
        for p in ["a.zip", "a.7z", "a.rar", "game.iso.001"] {
            assert!(!mounts_as_disk_image_with(Path::new(p), true, |_| true), "{p}");
        }
    }

    /// A zip whose names are these bytes, without the UTF-8 flag; a name that ends in a slash is a folder.
    fn coded_zip(names: &[&[u8]]) -> Vec<u8> {
        use std::io::Write as _;
        // the names are written as letters of the same length, then changed in the file
        let letters: Vec<String> = names
            .iter()
            .zip('a'..)
            .map(|(n, c)| if n.ends_with(b"/") { format!("{}/", c.to_string().repeat(n.len() - 1)) } else { c.to_string().repeat(n.len()) })
            .collect();
        let mut w = rf_archive::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in &letters {
            if name.ends_with('/') {
                w.add_directory(name.as_str(), rf_archive::SimpleFileOptions::default()).unwrap();
            } else {
                w.start_file(name.as_str(), rf_archive::SimpleFileOptions::default()).unwrap();
                w.write_all(b"1").unwrap();
            }
        }
        let mut bytes = w.finish().unwrap().into_inner();
        for (from, to) in letters.iter().zip(names) {
            for at in 0..bytes.len() - from.len() {
                if bytes[at..].starts_with(from.as_bytes()) {
                    bytes[at..at + to.len()].copy_from_slice(to);
                }
            }
        }
        bytes
    }

    /// The archive's paths, sorted, folders without their slash.
    fn listed(zip: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = rf_archive::list(zip).unwrap().into_iter().map(|e| e.path.trim_end_matches('/').to_string()).collect();
        v.sort();
        v
    }

    /// (PR 5974) 表, ソ, 功 and 許 have a backslash as their second byte, which the reader takes for a folder's slash.
    #[test]
    fn a_letter_with_a_backslash_in_it_is_no_folder() {
        crate::i18n::set(crate::i18n::Lang::En);
        let dir = std::env::temp_dir().join(format!("rf-backslash-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("old.zip");
        // Shift-JIS: 表/, 表/ソース一覧.txt, 予定表.txt; Big5: 功課/, 功課/許可說明.txt, 成功.txt
        let japanese: [&[u8]; 3] = [b"\x95\x5C/", b"\x95\x5C/\x83\x5C\x81\x5B\x83\x58\x88\xEA\x97\x97.txt", b"\x97\x5C\x92\xE8\x95\x5C.txt"];
        let chinese: [&[u8]; 3] = [b"\xA5\x5C\xBD\xD2/", b"\xA5\x5C\xBD\xD2/\xB3\x5C\xA5\x69\xBB\xA1\xA9\xFA.txt", b"\xA6\xA8\xA5\x5C.txt"];
        for (names, folder, inside, beside) in
            [(japanese, "表", "ソース一覧.txt", "予定表.txt"), (chinese, "功課", "許可說明.txt", "成功.txt")]
        {
            std::fs::write(&zip, coded_zip(&names)).unwrap();
            let mut want = vec![folder.to_string(), format!("{folder}/{inside}"), beside.to_string()];
            want.sort();
            assert_eq!(listed(&zip), want);

            let out = dir.join(folder);
            rf_archive::extract(&zip, &out, &mut |_| {}, &|| false).unwrap();
            assert!(out.join(folder).join(inside).is_file() && out.join(beside).is_file());

            rf_archive::delete(&zip, &[beside.to_string()], &Default::default(), &mut |_| {}, &|| false).unwrap();
            want.retain(|n| n != beside);
            assert_eq!(listed(&zip), want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (issue 5201) A Chinese zip on a PC of another region: listed, extracted and edited under its real names.
    #[test]
    fn a_chinese_zip_shows_its_names_in_any_region() {
        crate::i18n::set(crate::i18n::Lang::En);
        let dir = std::env::temp_dir().join(format!("rf-gbk-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("old.zip");
        // GBK: 迁移/, 迁移/会议记录.txt, 照片.txt
        let gbk: [&[u8]; 3] = [b"\xC7\xA8\xD2\xC6/", b"\xC7\xA8\xD2\xC6/\xBB\xE1\xD2\xE9\xBC\xC7\xC2\xBC.txt", b"\xD5\xD5\xC6\xAC.txt"];
        std::fs::write(&zip, coded_zip(&gbk)).unwrap();
        assert_eq!(listed(&zip), ["照片.txt", "迁移", "迁移/会议记录.txt"]);

        let out = dir.join("out");
        rf_archive::extract(&zip, &out, &mut |_| {}, &|| false).unwrap();
        assert!(out.join("迁移").join("会议记录.txt").is_file() && out.join("照片.txt").is_file());

        // one short name is left, too little to guess from: the edit has stored it as it was read
        rf_archive::delete(&zip, &["迁移".to_string()], &Default::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!(listed(&zip), ["照片.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A name Windows cannot give a file (a log named by its time, from Linux or a Mac) gets `_` from the extractor. The member was
    /// asked for and looked for by its listed name: nothing was written, and opening it said it was not in the archive.
    #[test]
    #[cfg(windows)]
    fn a_member_windows_cannot_name_is_taken_out_under_the_name_it_gets() {
        crate::i18n::set(crate::i18n::Lang::En);
        let dir = std::env::temp_dir().join(format!("rf-unnameable-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("logs.zip");
        std::fs::write(&zip, coded_zip(&[b"app 10:30.log", b"old?/", b"old?/notes.txt", b"con.txt", b"at 1:2.txt", b"at 1_2.txt"])).unwrap();
        let take = |p: &Path| extract_items(&[p.to_path_buf()], &|| false, &mut |_| {}).map(|mut v| v.remove(0));
        for (listed, written) in [("app 10:30.log", "app 10_30.log"), ("con.txt", "con_.txt"), ("old?/notes.txt", "notes.txt")] {
            let got = take(&zip.join(listed)).unwrap();
            assert_eq!(got.file_name().unwrap(), written);
            assert_eq!(std::fs::read(&got).unwrap(), b"1");
        }
        assert!(take(&zip.join("old?")).unwrap().join("notes.txt").is_file());
        // `at 1:2` and `at 1_2` are written under one name: the second must not be handed over for the first
        assert!(take(&zip.join("at 1:2.txt")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
            path: path.into(), size, is_dir, packed: 0, modified_ms: 0, encrypted: false, is_link: false,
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
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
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
        assert!(needs_password_now(&zip));
        set_password(&zip, Some("x".to_owned().into()));
        assert!(!needs_password_now(&zip));
        set_password(&zip, None);
        assert!(needs_password_now(&zip));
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

    /// The right-click menu offers to extract the selected items of one open archive, beside that archive.
    #[test]
    fn items_of_one_archive_can_be_extracted_from_the_menu() {
        let dir = std::env::temp_dir().join(format!("rf-av-members-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (one, two, real) = (dir.join("one.zip"), dir.join("two.zip"), dir.join("a.txt"));
        let mut eocd = b"PK\x05\x06".to_vec();
        eocd.resize(22, 0);
        std::fs::write(&one, &eocd).unwrap();
        std::fs::write(&two, &eocd).unwrap();
        std::fs::write(&real, b"a").unwrap();
        assert_eq!(archive_of_all(&[one.join("a.txt"), one.join("sub").join("b.txt")]), Some(one.clone()));
        assert_eq!(archive_of_all(&[one.join("a.txt"), two.join("a.txt")]), None);
        assert_eq!(archive_of_all(&[one.join("a.txt"), real]), None);
        // (the archive itself is extracted whole, by the row it always had)
        assert_eq!(archive_of_all(&[one]), None);
        assert_eq!(archive_of_all(&[]), None);
        std::fs::remove_dir_all(&dir).unwrap();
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
        // a drop let go before the drag's copies were there (issue 5819); the archive itself and plain files are dropped as they are
        assert!(dropped_from_inside(&[zip.join("a.txt"), zip.join("b.txt")]));
        assert!(!dropped_from_inside(std::slice::from_ref(&zip)));
        assert!(!dropped_from_inside(std::slice::from_ref(&real)));
        assert!(!dropped_from_inside(&[]));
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
        assert_eq!(member_file(&outer.join("B.zip"), &|| false, &mut |_| {}), Some(real.clone()));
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
        assert_eq!(member_file(&outer2.join("x.zip"), &|| false, &mut |_| {}), None);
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
        assert_eq!(member_file(&outer.join("Cn.zip"), &|| true, &mut |_| {}), None);
        let err = extract_items(&[outer.join("Cn.zip").join("data.bin")], &|| true, &mut |_| {}).unwrap_err();
        assert!(err.downcast_ref::<rf_archive::Cancelled>().is_some());
        // (no folder of a stopped copy stays in TEMP; "An-nested-" is only ours)
        assert_eq!(ours().len(), 0);
        // the same call without a cancel works: the stopped one left nothing in the way
        assert!(member_file(&outer.join("Cn.zip"), &|| false, &mut |_| {}).is_some());
        for made in ours() {
            let _ = std::fs::remove_dir_all(made);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 4087: taking an archive out of an archive tells how far it is, and nothing takes it out before the operation has its card:
    /// the question whether a password is needed did, so the wait showed nothing.
    #[test]
    fn taking_a_nested_archive_out_tells_how_far_it_is() {
        let base = std::env::temp_dir().join(format!("rf-av-nested-progress-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let data = base.join("data.bin");
        std::fs::write(&data, vec![7u8; 3 << 20]).unwrap();
        let inner = base.join("Pn.zip");
        rf_archive::compress(&[data], &inner, rf_archive::Format::Zip, 0, &mut |_| {}, &|| false).unwrap();
        let size = std::fs::metadata(&inner).unwrap().len();
        let top = base.join("top.bin");
        std::fs::write(&top, vec![1u8; 1 << 20]).unwrap();
        let outer = base.join("Pa.zip");
        rf_archive::compress(&[inner, top], &outer, rf_archive::Format::Zip, 0, &mut |_| {}, &|| false).unwrap();
        let place = outer.join("Pn.zip");
        let copied = || NESTED_COPIES.lock().unwrap().as_ref().is_some_and(|m| m.keys().any(|(a, _, _)| *a == outer));

        assert!(!needs_password_now(&place));
        assert!(!copied(), "asking about the password takes nothing out");
        let mut seen = Vec::new();
        let real = member_file(&place, &|| false, &mut |p| seen.push((p.done_bytes, p.total_bytes))).unwrap();
        // (the total is the inner archive's own size, not that of all the outer one holds)
        assert_eq!(seen.last(), Some(&(size, size)));
        assert!(seen.is_sorted());
        // the copy is there now: the next one has nothing to wait for
        seen.clear();
        assert_eq!(member_file(&place, &|| false, &mut |p| seen.push((p.done_bytes, p.total_bytes))), Some(real.clone()));
        assert!(seen.is_empty());
        forget(&outer);
        let _ = std::fs::remove_dir_all(real.parent().unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The password of an archive inside an archive is asked for once its copy is out, and kept by its place in the outer one.
    #[test]
    fn a_nested_archive_asks_for_its_password_once_it_is_out() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-nested-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let hello = base.join("hello.txt");
        std::fs::write(&hello, b"hello").unwrap();
        let inner = base.join("Kn.zip");
        let locked = rf_archive::CompressOptions { password: Some("right".into()), ..Default::default() };
        rf_archive::compress_with(&[hello], &inner, rf_archive::Format::Zip, 5, &locked, &mut |_| {}, &|| false).unwrap();
        let outer = base.join("Ka.zip");
        rf_archive::compress(&[inner], &outer, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        let place = outer.join("Kn.zip");
        set_remember_passwords(true);

        assert!(!needs_password_now(&place), "not before the work");
        let real = member_file(&place, &|| false, &mut |_| {}).unwrap();
        assert!(options_asking(&real, &|_, _, _| Asked::Closed, &|| false).is_none());
        assert_eq!(options_asking(&real, &|_, _, _| Asked::NoWindow, &|| false).unwrap().password, None);
        let asked = std::cell::Cell::new(0);
        let answer = |_: &Path, wrong: bool, _: &dyn Fn() -> bool| {
            assert!(!wrong);
            asked.set(asked.get() + 1);
            Asked::Password(Zeroizing::new("right".to_string()))
        };
        for _ in 0..2 {
            assert_eq!(options_asking(&real, &answer, &|| false).unwrap().password.as_ref().map(|p| p.as_str()), Some("right"));
        }
        assert_eq!(asked.get(), 1, "remembered");
        assert!(options(&place).password.is_some());
        // not remembered and not open: in this operation's options only
        set_password(&real, None);
        set_remember_passwords(false);
        assert!(options_asking(&real, &answer, &|| false).unwrap().password.is_some());
        assert_eq!(options(&real).password, None);
        // open in a tab: by its place, as the tab has it
        let tab = OpenPlace::new(place.clone());
        assert!(options_asking(&real, &answer, &|| false).unwrap().password.is_some());
        assert!(options(&place).password.is_some());
        drop(tab);
        assert_eq!(options(&real).password, None);
        set_remember_passwords(true);
        forget(&outer);
        let _ = std::fs::remove_dir_all(real.parent().unwrap());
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
        // C.zip itself copies out of B.zip, alongside an ordinary file from the same level.
        let got = extract_items(&[place, a.join("B.zip").join("mid.txt")], &|| false, &mut |_| {}).unwrap();
        assert_eq!(got[0].file_name().unwrap(), "C.zip");
        assert_eq!(std::fs::read(&got[0]).unwrap(), std::fs::read(&real).unwrap());
        assert_eq!(std::fs::read(&got[1]).unwrap(), b"mid");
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
    fn copying_case_only_archive_names_gets_the_selected_bytes() {
        use std::io::Write as _;
        let base = std::env::temp_dir().join(format!("rf-av-case-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let archive = base.join("case.zip");
        let mut w = rf_archive::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        let members = ["readme.txt", "README.txt", "Docs/note", "docs/note"];
        for name in members {
            w.start_file(name, rf_archive::SimpleFileOptions::default()).unwrap();
            w.write_all(name.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        let rows = list_inside(&archive, Path::new("")).unwrap();
        assert_eq!(rows.iter().map(|e| e.name.to_string()).collect::<Vec<_>>(), ["Docs", "docs", "README.txt", "readme.txt"]);
        let copy = |names: &[&str]| {
            let paths: Vec<_> = names.iter().map(|n| archive.join(n)).collect();
            extract_items(&paths, &|| false, &mut |_| {}).unwrap()
        };
        for name in members {
            assert_eq!(std::fs::read_to_string(&copy(&[name])[0]).unwrap(), name);
        }
        for (file, name) in copy(&members).iter().zip(members) {
            assert_eq!(std::fs::read_to_string(file).unwrap(), name);
        }
        let folders = copy(&["Docs", "docs"]);
        assert_eq!(std::fs::read_to_string(folders[0].join("note")).unwrap(), "Docs/note");
        assert_eq!(std::fs::read_to_string(folders[1].join("note")).unwrap(), "docs/note");
        std::fs::remove_dir_all(base).unwrap();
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

    /// Issue 5263: a cut's copies were cleaned up before they were pasted.
    #[test]
    fn temp_clean_leaves_a_cut_that_waits_for_its_paste() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for name in ["cut", "middle", "newest"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
            std::fs::write(base.join(name).join("copy.bin"), vec![7u8; 40]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::fs::write(base.join("cut").join(CUT_WAITS), b"").unwrap();
        clean_temp_in(&base, 40);
        // (its paste gets no Undo, which would move the only copy back in here)
        assert!(of_a_waiting_cut(&[base.join("cut").join("copy.bin")]));
        assert!(!of_a_waiting_cut(&[base.join("newest").join("copy.bin")]));
        assert!(base.join("cut").join("copy.bin").exists());
        assert!(!base.join("middle").exists());
        assert!(base.join("newest").join("copy.bin").exists());
        std::fs::remove_file(base.join("cut").join(CUT_WAITS)).unwrap();
        clean_temp_in(&base, 40);
        assert!(!base.join("cut").exists(), "an ended cut is cleaned as before");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 5138: copies out of a large archive were cleaned up before they were pasted.
    #[test]
    fn temp_clean_leaves_the_copies_on_the_clipboard() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-clip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for name in ["pasted-over", "copied", "newest"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
            std::fs::write(base.join(name).join("copy.bin"), vec![7u8; 40]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let now = rf_win::clipboard::sequence();
        std::fs::write(base.join("copied").join(ON_CLIPBOARD), now.to_string()).unwrap();
        std::fs::write(base.join("pasted-over").join(ON_CLIPBOARD), now.wrapping_sub(1).to_string()).unwrap();
        clean_temp_in(&base, 40);
        assert!(base.join("copied").join("copy.bin").exists());
        assert!(!base.join("pasted-over").exists(), "something else was copied since: cleaned as before");
        assert!(base.join("newest").join("copy.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `root/<name>` as an extraction leaves it: `notes.txt` and `sub/photo.bin`, 40 bytes each, with the time the archive gave them.
    fn copies(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for file in ["notes.txt", "sub/photo.bin"] {
            std::fs::write(dir.join(file), [b'a'; 40]).unwrap();
            let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
            std::fs::File::options().write(true).open(dir.join(file)).unwrap().set_modified(then).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
        dir
    }

    /// The folder `dir` was made three days ago.
    #[cfg(windows)]
    fn three_days_old(dir: &Path) {
        use std::os::windows::fs::{FileTimesExt as _, OpenOptionsExt as _};
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 3600);
        // (FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS to open a folder)
        let f = std::fs::File::options().access_mode(0x100).custom_flags(0x0200_0000).open(dir).unwrap();
        f.set_times(std::fs::FileTimes::new().set_created(then)).unwrap();
    }

    /// The only copy with the change was deleted with the untouched ones.
    #[test]
    fn temp_clean_keeps_a_copy_that_was_saved() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let [saved, added, swapped, untouched, moved_out, newest] = ["saved", "added", "swapped", "untouched", "moved-out", "newest"].map(|n| copies(&base, n));
        for dir in [&saved, &added, &swapped, &untouched, &moved_out, &newest] {
            note_as_made(dir);
        }
        // (the same size: only the time tells)
        std::fs::write(saved.join("notes.txt"), [b'b'; 40]).unwrap();
        std::fs::write(added.join("sub").join("new.txt"), b"x").unwrap();
        // (as Office and many editors save: a new file beside it takes its name)
        std::fs::write(swapped.join("~notes.tmp"), [b'b'; 40]).unwrap();
        std::fs::rename(swapped.join("~notes.tmp"), swapped.join("notes.txt")).unwrap();
        std::fs::remove_file(moved_out.join("notes.txt")).unwrap();
        // the newest alone fills the limit: the saved ones are not counted
        clean_temp_in(&base, 80);
        assert_eq!(std::fs::read(saved.join("notes.txt")).unwrap(), [b'b'; 40]);
        assert!(added.join("sub").join("new.txt").exists());
        assert_eq!(std::fs::read(swapped.join("notes.txt")).unwrap(), [b'b'; 40]);
        assert!(!untouched.exists() && !as_made_file(&untouched).exists());
        assert!(!moved_out.exists(), "a file that is gone is no change");
        assert!(newest.exists());
        #[cfg(windows)]
        {
            for dir in [&saved, &added, &swapped, &newest] {
                three_days_old(dir);
            }
            clean_temp_in(&base, u64::MAX);
            assert!(saved.join("notes.txt").exists() && added.join("sub").join("new.txt").exists() && swapped.join("notes.txt").exists());
            assert!(!newest.exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn temp_clean_takes_a_saved_copy_once_it_is_in_the_archive() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-put-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = copies(&base, "saved");
        note_as_made(&dir);
        let copy = dir.join("sub").join("photo.bin");
        std::fs::write(&copy, b"first").unwrap();
        let went = state(&std::fs::metadata(&copy).unwrap());
        // saved once more while the first save was going into the archive
        std::fs::write(&copy, b"second save").unwrap();
        note_put_back(&dir, &copy, went);
        clean_temp_in(&base, 0);
        assert_eq!(std::fs::read(&copy).unwrap(), b"second save");
        note_put_back(&dir, &copy, state(&std::fs::metadata(&copy).unwrap()));
        clean_temp_in(&base, 0);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn staging_dir_is_created_inside_dest() {
        let dest = std::env::temp_dir().join(format!("rf-av-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);
        assert!(staging_dir_on(&dest).is_none(), "non-existent dest falls back");
        std::fs::create_dir_all(&dest).unwrap();
        assert!(staging_dir_on(&dest).is_none(), "on the drive of TEMP there is nothing to gain");
        let stage = staging_dir_in(&dest).unwrap();
        assert!(stage.is_dir());
        assert_eq!(stage.parent(), Some(dest.as_path()));
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// A program that has an untouched copy open may save it any moment: none of its folder goes.
    #[cfg(windows)]
    #[test]
    fn temp_clean_leaves_a_folder_with_an_open_file_whole() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let base = std::env::temp_dir().join(format!("rf-av-clean-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = copies(&base, "open");
        note_as_made(&dir);
        // (FILE_SHARE_READ)
        let open = std::fs::File::options().read(true).share_mode(1).open(dir.join("sub").join("photo.bin")).unwrap();
        clean_temp_in(&base, 0);
        assert!(dir.join("notes.txt").exists() && dir.join("sub").join("photo.bin").exists());
        drop(open);
        clean_temp_in(&base, 0);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Folders of a version that wrote nothing down, and a note that cannot be read.
    #[cfg(windows)]
    #[test]
    fn temp_clean_goes_by_the_time_where_nothing_was_written_down() {
        let base = std::env::temp_dir().join(format!("rf-av-clean-no-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let [untouched, saved, swapped, broken, server, noted_server, not_a_server] =
            ["untouched", "saved", "swapped", "broken", "ftp-18a0", "ftp-18a1", "ftp-list-18a0"].map(|n| copies(&base, n));
        note_as_made(&noted_server);
        std::fs::write(as_made_file(&broken), b"{\"notes.txt\":[4").unwrap();
        std::fs::write(as_made_file(&base.join("gone")), b"{}").unwrap();
        for dir in [&saved, &server, &noted_server, &not_a_server] {
            std::fs::write(dir.join("notes.txt"), b"saved").unwrap();
        }
        for dir in [&untouched, &saved, &swapped, &broken, &server, &noted_server, &not_a_server] {
            three_days_old(dir);
        }
        // (the folder changes after the file it gets)
        std::fs::write(swapped.join("~notes.tmp"), b"saved").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::rename(swapped.join("~notes.tmp"), swapped.join("notes.txt")).unwrap();
        let changed = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
        assert!(changed(&swapped) > changed(&swapped.join("notes.txt")));
        clean_temp_in(&base, u64::MAX);
        assert_eq!([&untouched, &saved, &swapped, &broken, &not_a_server].map(|d| d.exists()), [false, true, true, true, true]);
        assert_eq!([&server, &noted_server].map(|d| d.exists()), [false, true]);
        assert!(!as_made_file(&base.join("gone")).exists() && as_made_file(&broken).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn what_is_taken_out_is_noted_as_it_was_made() {
        let base = std::env::temp_dir().join(format!("rf-av-noted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let pack = |file: &Path, to: &Path| rf_archive::compress(&[file.to_path_buf()], to, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        std::fs::write(base.join("x.txt"), b"one").unwrap();
        let (inside, outside) = (base.join("Noted in.zip"), base.join("Noted out.zip"));
        pack(&base.join("x.txt"), &inside);
        pack(&inside, &outside);
        let opened = extract_items(&[inside.join("x.txt")], &|| false, &mut |_| {}).unwrap().remove(0);
        let nested = resolved(outside, PathBuf::from("Noted in.zip")).0;
        for copy in [opened, nested] {
            let dir = copy_folder(&copy).unwrap();
            assert_eq!(as_made(&dir).unwrap().unwrap().len(), 1);
            assert!(!keeps(&dir), "{}", copy.display());
            std::fs::write(&copy, b"two").unwrap();
            assert!(keeps(&dir), "{}", copy.display());
            remove_copies(&dir);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The tests that keep passwords: one of them switches keeping off, which drops the others'.
    static PASSWORD_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cancelling_the_password_prompt_clears_its_copy() {
        let mut text = Some("secret".to_owned());
        cancel_password(&mut text);
        assert!(text.is_none());
    }

    /// Issue 6211: the password of an archive inside an archive was kept by the path of its copy in TEMP. The copy goes when TEMP is
    /// over its limit (a big Ctrl+C out of the archive is enough), the next one has another path, and the password was gone.
    #[test]
    fn a_nested_archives_password_outlives_its_copy() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        set_remember_passwords(true);
        let base = std::env::temp_dir().join(format!("rf-av-nested-pw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let pack = |file: &Path, to: &Path| rf_archive::compress(&[file.to_path_buf()], to, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        let (c, b, a) = (base.join("Cpw.zip"), base.join("Bpw.zip"), base.join("Apw.zip"));
        std::fs::write(base.join("x.txt"), b"x").unwrap();
        pack(&base.join("x.txt"), &c);
        pack(&c, &b);
        pack(&b, &a);
        let copy = |place: &str| resolved(a.clone(), PathBuf::from(place)).0;
        for place in ["Bpw.zip", "Bpw.zip/Cpw.zip"] {
            let first = copy(place);
            set_password(&first, Some("pw".to_owned().into()));
            assert_eq!(options(&first).password.as_deref().map(String::as_str), Some("pw"));
            // TEMP is cleaned: every copy on the way goes
            for gone in [copy("Bpw.zip"), first.clone()] {
                std::fs::remove_dir_all(gone.parent().unwrap()).unwrap_or_default();
            }
            let second = copy(place);
            assert_ne!(first, second);
            assert_eq!(options(&second).password.as_deref().map(String::as_str), Some("pw"), "{place}");
            // and by its place, as the extract menu asks
            assert_eq!(options(&a.join(place.replace('/', "\\"))).password.as_deref().map(String::as_str), Some("pw"), "{place}");
            set_password(&second, None);
            assert_eq!(options(&second).password, None, "a wrong password is forgotten");
            let _ = std::fs::remove_dir_all(second.parent().unwrap());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 6365: with passwords not remembered, what is taken out of an archive that is not open asks for the password, until it is
    /// right, without keeping it.
    #[test]
    fn with_passwords_not_remembered_taking_items_out_asks_for_the_password() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-ask-pw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("sub").join("x.txt"), b"hello").unwrap();
        let zip = base.join("locked.zip");
        let opts = rf_archive::CompressOptions { password: Some("right".into()), ..Default::default() };
        rf_archive::compress_with(&[base.join("sub")], &zip, rf_archive::Format::Zip, 5, &opts, &mut |_| {}, &|| false).unwrap();
        let item = [zip.join("sub").join("x.txt")];
        set_remember_passwords(false);

        let asked = std::cell::RefCell::new(Vec::new());
        let answer = |archive: &Path, wrong: bool, _: &dyn Fn() -> bool| {
            assert_eq!(archive, zip);
            asked.borrow_mut().push(wrong);
            Asked::Password(Zeroizing::new(if wrong { "right" } else { "typo" }.to_string()))
        };
        let got = extract_items_asking(&item, &answer, &|| false, &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&got[0]).unwrap(), b"hello");
        assert_eq!(*asked.borrow(), [false, true]);
        assert_eq!(options(&zip).password, None, "not kept");

        // closing the question ends it like a cancel; with no window to ask in the reason is told
        let e = extract_items_asking(&item, &|_, _, _| Asked::Closed, &|| false, &mut |_| {}).unwrap_err();
        assert!(e.downcast_ref::<rf_archive::Cancelled>().is_some());
        let e = extract_items_asking(&item, &|_, _, _| Asked::NoWindow, &|| false, &mut |_| {}).unwrap_err();
        assert_eq!(password_problem(&e), Some(false));

        // remembered: asked for once
        set_remember_passwords(true);
        asked.borrow_mut().clear();
        extract_items_asking(&item, &answer, &|| false, &mut |_| {}).unwrap();
        extract_items_asking(&item, &answer, &|| false, &mut |_| {}).unwrap();
        assert_eq!(*asked.borrow(), [false, true]);
        set_password(&zip, None);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn locked_zip(dir: &Path, name: &str, password: &str, text: &str) -> PathBuf {
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for file in ["x.txt", "y.txt"] {
            std::fs::write(dir.join("sub").join(file), text).unwrap();
        }
        let zip = dir.join(name);
        let opts = rf_archive::CompressOptions { password: Some(password.into()), ..Default::default() };
        rf_archive::compress_with(&[dir.join("sub")], &zip, rf_archive::Format::Zip, 5, &opts, &mut |_| {}, &|| false).unwrap();
        zip
    }

    /// What [`browse`] asks: `Some(true)` = the password was wrong, `Some(false)` = one is needed.
    fn asked_by(r: Result<Vec<Entry>, String>) -> Option<bool> {
        r.err().map(|e| e.strip_prefix(PASSWORD_MARK).expect("a question, not another error").starts_with('1'))
    }

    fn kept(archive: &Path) -> Option<String> {
        options(archive).password.map(|p| p.to_string())
    }

    const NEVER: AskPassword<'static> = &|archive, _, _| panic!("{} asked again", archive.display());

    /// Issue 6365: with passwords not remembered, the one typed is kept while its archive is open in any tab or pane, and wiped with
    /// the last of them. The next opening asks again.
    #[test]
    fn a_password_not_remembered_is_kept_while_its_archive_is_open() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-open-pw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (zip, other) = (locked_zip(&base, "a.zip", "right", "hello"), locked_zip(&base, "a.zip.zip", "second", "hello"));
        set_remember_passwords(false);

        let mut tab = OpenPlace::new(zip.clone());
        assert_eq!(asked_by(browse(zip.clone(), PathBuf::new())), Some(false));
        go_on_with(&zip, "typo".to_owned().into(), || {});
        assert_eq!(asked_by(browse(zip.clone(), PathBuf::new())), Some(true));
        assert_eq!(kept(&zip), None, "a wrong one is not kept");
        go_on_with(&zip, "right".to_owned().into(), || {});
        assert_eq!(browse(zip.clone(), PathBuf::new()).unwrap().len(), 1);
        for file in ["x.txt", "y.txt"] {
            let got = extract_items_asking(&[zip.join("sub").join(file)], NEVER, &|| false, &mut |_| {}).unwrap();
            assert_eq!(std::fs::read(&got[0]).unwrap(), b"hello");
        }

        // the other pane, and this one on its way into a folder of the archive
        let pane = OpenPlace::new(zip.join("sub"));
        tab = { let next = OpenPlace::new(zip.join("sub")); drop(tab); next };
        assert_eq!(kept(&zip).as_deref(), Some("right"));

        // another archive has its own, though its name begins the same
        let other_tab = OpenPlace::new(other.clone());
        assert_eq!(asked_by(browse(other.clone(), PathBuf::new())), Some(false));
        go_on_with(&other, "second".to_owned().into(), || {});
        assert_eq!((kept(&zip).as_deref(), kept(&other).as_deref()), (Some("right"), Some("second")));

        drop(tab);
        assert_eq!(kept(&zip).as_deref(), Some("right"), "still open in the other pane");
        drop(pane);
        assert_eq!((kept(&zip).as_deref(), kept(&other).as_deref()), (None, Some("second")));
        drop(other_tab);
        assert_eq!(kept(&other), None);
        assert!(PASSWORDS.lock().unwrap().as_ref().is_none_or(|m| !m.keys().any(|k| k.starts_with(&base))));

        // opened again, by Back or a new tab
        let _tab = OpenPlace::new(zip.clone());
        assert_eq!(asked_by(browse(zip.clone(), PathBuf::from("sub"))), Some(false));
        set_remember_passwords(true);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// An operation that was started has the archive open too: its tab can close behind it, and behind the question it asks.
    #[test]
    fn an_operation_keeps_the_password_until_it_ends() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-op-pw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let zip = locked_zip(&base, "a.zip", "right", "hello");
        let items = [zip.join("sub").join("x.txt"), zip.join("sub").join("y.txt")];
        set_remember_passwords(false);

        let tab = OpenPlace::new(zip.clone());
        go_on_with(&zip, "right".to_owned().into(), || {});
        let operation = OpenPlace::of_items(&items);
        assert_eq!(operation.len(), 1, "one place for items side by side");
        drop(tab);
        extract_items_asking(&items, NEVER, &|| false, &mut |_| {}).unwrap();
        drop(operation);
        assert_eq!(kept(&zip), None);

        // started by the answer to a question (extracting an archive that is not open)
        let mut operation = None;
        go_on_with(&zip, "right".to_owned().into(), || operation = Some(OpenPlace::new(zip.clone())));
        assert_eq!(kept(&zip).as_deref(), Some("right"));
        drop(operation);
        assert_eq!(kept(&zip), None);
        // the tab that asked was closed behind the question: nothing goes on, nothing is kept
        go_on_with(&zip, "right".to_owned().into(), || {});
        assert_eq!(kept(&zip), None);

        // a typing error is not left behind when the second question is closed
        let _tab = OpenPlace::new(zip.clone());
        let typo_then_closed = |_: &Path, wrong: bool, _: &dyn Fn() -> bool| if wrong { Asked::Closed } else { Asked::Password("typo".to_owned().into()) };
        assert!(extract_items_asking(&items, &typo_then_closed, &|| false, &mut |_| {}).is_err());
        assert_eq!(kept(&zip), None);
        set_remember_passwords(true);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Two locked archives, one inside the other: the inner one's password goes when its place is left, the outer one's stays with
    /// the outer archive.
    #[test]
    fn a_nested_archive_and_the_one_around_it_are_closed_apart() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-nested-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let inner = locked_zip(&base, "in.zip", "inner", "hello");
        let outer = base.join("out.zip");
        let opts = rf_archive::CompressOptions { password: Some("outer".into()), ..Default::default() };
        rf_archive::compress_with(&[inner], &outer, rf_archive::Format::Zip, 5, &opts, &mut |_| {}, &|| false).unwrap();
        let place = outer.join("in.zip");
        set_remember_passwords(false);

        let tab = OpenPlace::new(place.clone());
        assert_eq!(asked_by(browse(outer.clone(), "in.zip".into())), Some(false));
        go_on_with(&outer, "outer".to_owned().into(), || {});
        // (the question names the inner archive's copy, as the tab passes it on)
        let copy = PathBuf::from(&browse(outer.clone(), "in.zip".into()).unwrap_err()[PASSWORD_MARK.len() + 1..]);
        assert_ne!(copy, outer);
        go_on_with(&copy, "inner".to_owned().into(), || {});
        assert_eq!(browse(outer.clone(), "in.zip".into()).unwrap().len(), 1);
        extract_items_asking(&[place.join("sub").join("x.txt")], NEVER, &|| false, &mut |_| {}).unwrap();

        // up into the outer archive
        let up = OpenPlace::new(outer.clone());
        drop(tab);
        assert_eq!((kept(&outer).as_deref(), kept(&place)), (Some("outer"), None));
        assert_eq!(asked_by(browse(outer.clone(), "in.zip".into())), Some(false), "opened again");
        drop(up);
        assert_eq!(kept(&outer), None);
        set_remember_passwords(true);
        forget(&outer);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn another_archive_put_in_the_place_of_an_open_one_asks_for_its_own_password() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-av-swapped-pw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (zip, new) = (locked_zip(&base, "a.zip", "right", "hello"), locked_zip(&base, "b.zip", "other", "other text"));
        set_remember_passwords(false);
        let _tab = OpenPlace::new(zip.clone());
        go_on_with(&zip, "right".to_owned().into(), || {});
        browse(zip.clone(), PathBuf::new()).unwrap();

        std::fs::copy(&new, &zip).unwrap();
        // (what the folder's watcher does)
        forget(&zip);
        assert_eq!(asked_by(browse(zip.clone(), PathBuf::new())), Some(true));
        assert_eq!(kept(&zip), None);
        set_remember_passwords(true);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cached_and_in_flight_passwords_are_wiped_independently() {
        fn wipes_on_drop(_: &impl zeroize::ZeroizeOnDrop) {}

        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = Path::new("secret_test_6264.zip");
        set_password(path, Some("secret".to_owned().into()));
        let opts = options(path);
        wipes_on_drop(opts.password.as_ref().unwrap());
        {
            let passwords = PASSWORDS.lock().unwrap();
            let cached = &passwords.as_ref().unwrap()[path];
            wipes_on_drop(cached);
            assert_eq!(cached.as_str(), "secret");
        }
        clear_passwords();
        assert!(options(path).password.is_none());

        // Extraction can clone the options after the cache was cleared (#6264).
        let mut copy = opts.clone().password.unwrap();
        wipes_on_drop(&copy);
        assert_eq!(copy.as_str(), "secret");
        copy.zeroize();
        assert!(copy.is_empty());
        assert_eq!(opts.password.unwrap().as_str(), "secret");
    }

    #[test]
    fn disabling_password_retention_clears_and_forgets_passwords() {
        let _one = PASSWORD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let p = PathBuf::from("secret_test_3484.zip");
        set_remember_passwords(true);
        set_password(&p, Some("hunter2".to_owned().into()));
        assert_eq!(options(&p).password.as_deref().map(String::as_str), Some("hunter2"));
        drop(OpenPlace::new(p.clone()));
        assert_eq!(options(&p).password.as_deref().map(String::as_str), Some("hunter2"), "kept while retention is on");

        // turning retention off wipes any cached password immediately, that of an open archive too
        let tab = OpenPlace::new(p.clone());
        set_remember_passwords(false);
        assert_eq!(options(&p).password, None);

        // the settings are applied again whenever one of them changes: that wipes nothing
        set_password(&p, Some("again".to_owned().into()));
        set_remember_passwords(false);
        assert_eq!(options(&p).password.as_deref().map(String::as_str), Some("again"));

        // turned on, what is kept stays for the session
        set_remember_passwords(true);
        drop(tab);
        assert_eq!(options(&p).password.as_deref().map(String::as_str), Some("again"));
        set_password(&p, None);
    }
}

#[cfg(test)]
mod search_tests {
    use super::matching;
    use std::path::Path;

    #[test]
    fn a_member_named_like_another_place_is_not_looked_for_there() {
        let dir = Path::new("out");
        assert_eq!(super::taken_out(dir, Path::new("a/b.txt")), Some(dir.join("a/b.txt")));
        assert_eq!(super::taken_out(dir, Path::new("../b.txt")), None);
        assert_eq!(super::taken_out(dir, Path::new("/b.txt")), None);
        #[cfg(windows)]
        for bad in [r"C:\Windows\win.ini", "C:win.ini", r"\\server\share\x"] {
            assert_eq!(super::taken_out(dir, Path::new(bad)), None, "{bad}");
        }
    }

    #[test]
    fn a_search_finds_files_and_unlisted_folders_below_the_place_searched() {
        let e = |path: &str, is_dir| rf_archive::ArchiveEntry { path: path.into(), size: 3, packed: 0, is_dir, modified_ms: 0, encrypted: false, is_link: false };
        let list = [e("top/in/INSTALL.txt", false), e("top/in/other.dll", false), e("top/install_dir/a.bin", false), e("elsewhere/install.txt", false)];
        let found = |max| -> Vec<(String, bool, String)> {
            matching(&list, "top/", Path::new(r"C:\a.zip\top"), &|n| n.to_lowercase().contains("in"), max)
                .into_iter()
                .map(|(e, p)| (e.name.to_string(), e.is_dir(), p.to_string_lossy().into_owned()))
                .collect()
        };
        let row = |n: &str, d, p: &str| (n.to_string(), d, p.to_string());
        assert_eq!(
            found(10),
            [row("in", true, r"C:\a.zip\top"), row("INSTALL.txt", false, r"C:\a.zip\top\in"), row("install_dir", true, r"C:\a.zip\top"), row("a.bin", false, r"C:\a.zip\top\install_dir")]
        );
        assert_eq!(found(1).len(), 1);
    }
}
