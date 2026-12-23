//! Shared sidebar/home data: drives and pinned folders, loaded off the UI thread.

use std::path::PathBuf;

use rf_ui::IconName as L;
use gpui::*;
use rf_win::{Drive, DriveKind, KnownFolder};

/// The pictures a folder of the Drives section can have instead of the folder's (issue 408): key, picture, name.
pub const DRIVE_PLACE_ICONS: [(&str, L, &str); 11] = {
    [
        ("folder", L::Folder, "Klasör"),
        ("drive", L::HardDrive, "Disk"),
        ("server", L::Server, "Sunucu"),
        ("cloud", L::Cloud, "Bulut"),
        ("usb", L::Usb, "USB"),
        ("music", L::Music, "Müzik"),
        ("image", L::Image, "Resimler"),
        ("camera", L::Camera, "Kamera"),
        ("code", L::Code, "Kod"),
        ("home", L::House, "Ev"),
        ("star", L::Star, "Yıldız"),
    ]
};

/// The picture chosen for a folder of the Drives section, when one is.
pub fn drive_place_icon(path: &std::path::Path, cx: &gpui::App) -> Option<L> {
    let key = cx.global::<crate::settings::Settings>().drive_place_icons.iter().find(|(p, _)| p == path).map(|(_, k)| k.clone())?;
    DRIVE_PLACE_ICONS.iter().find(|(k, _, _)| *k == key).map(|(_, icon, _)| *icon)
}

/// Gives a folder of the Drives section the picture `key` ("folder": its own again).
pub fn set_drive_place_icon(path: std::path::PathBuf, key: &'static str, cx: &mut gpui::App) {
    crate::settings::update(cx, move |s| {
        s.drive_place_icons.retain(|(p, _)| *p != path);
        if key != "folder" {
            s.drive_place_icons.push((path, key.to_string()));
        }
    });
}

/// Drive display name with the generic fallback labels translated ("Yerel Disk (C:)").
/// The names pinned folders are shown with: a name two or more of them share gets its parent folder after it ("work (Clients)",
/// "work (Projects)"), so that each says where it is (a Discord report: two pins named "work" could not be told apart).
pub fn pin_labels(pins: &[(String, &std::path::Path)]) -> Vec<String> {
    pins.iter()
        .map(|(title, path)| {
            let shared = pins.iter().filter(|(t, _)| t == title).count() > 1;
            match path.parent().and_then(|p| p.file_name()).filter(|_| shared) {
                Some(parent) => format!("{title} ({})", parent.to_string_lossy()),
                None => title.clone(),
            }
        })
        .collect()
}

/// The name a pinned folder is shown with. A pin named after its folder keeps that name as it is (issue 2934: a folder
/// named Test was shown with the Chinese word for test because the name went through the interface translation). Only a
/// built in folder title is translated. A folder with a name of its own in desktop.ini shows that name.
pub fn pin_title(pin: &Pinned) -> String {
    if pin.title == rf_core::history::pin_name(&pin.path) {
        rf_win::localized::label_if_known(&pin.path).map_or_else(|| pin.title.clone(), |l| l.to_string())
    } else {
        crate::i18n::td(&pin.title)
    }
}

#[cfg(test)]
mod pin_label_tests {
    use std::path::Path;

    #[test]
    fn only_names_shared_by_two_pins_get_their_parent() {
        let pins = [("work".to_string(), Path::new(r"C:\Clients\work")), ("work".to_string(), Path::new(r"D:\Projects\work")), ("Music".to_string(), Path::new(r"C:\Users\a\Music"))];
        assert_eq!(super::pin_labels(&pins), ["work (Clients)", "work (Projects)", "Music"]);
        // a drive's root has no parent to name
        let roots = [("D:".to_string(), Path::new(r"D:\")), ("D:".to_string(), Path::new(r"D:\"))];
        assert_eq!(super::pin_labels(&roots), ["D:", "D:"]);
    }

    #[test]
    fn a_pin_named_after_its_folder_keeps_that_name() {
        let pin = super::Pinned { title: "Test".to_string(), path: std::path::PathBuf::from(r"C:\work\Test"), icon: super::L::Folder, shell_icon: None };
        assert_eq!(super::pin_title(&pin), "Test");
    }

    /// The sidebar's user folders section lists them in the alphabetical order of their names, as "This PC" did (accents aside).
    #[test]
    fn user_folders_are_in_the_order_of_their_names() {
        let mut fr = ["Bureau", "Téléchargements", "Documents", "Images", "Musique", "Vidéos"];
        fr.sort_by(|a, b| rf_win::dock::startlist::compare(a, b, false));
        assert_eq!(fr, ["Bureau", "Documents", "Images", "Musique", "Téléchargements", "Vidéos"]);
        let mut tr = ["Masaüstü", "İndirilenler", "Belgeler", "Resimler", "Müzik", "Videolar"];
        tr.sort_by(|a, b| rf_win::dock::startlist::compare(a, b, true));
        assert_eq!(tr, ["Belgeler", "İndirilenler", "Masaüstü", "Müzik", "Resimler", "Videolar"]);
    }
}

pub fn drive_name(d: &Drive) -> String {
    // Linux has no drive letters: the root file system ("/") has no label, and "Local Disk (C:)" named a drive that is not
    // there. It is called what the desktop's own file managers call it.
    #[cfg(target_os = "linux")]
    if d.label.is_empty() && d.root == std::path::Path::new("/") {
        return crate::t!("Dosya sistemi").to_string();
    }
    if d.label.is_empty() {
        let kind = match d.kind {
            DriveKind::Removable => crate::t!("USB Sürücü"),
            DriveKind::Network => crate::t!("Ağ Sürücüsü"),
            DriveKind::Optical => crate::t!("DVD Sürücü"),
            _ => crate::t!("Yerel Disk"),
        };
        format!("{kind} ({}:)", d.letter)
    } else {
        d.display_name()
    }
}

/// Drive for desktop's virtual volume reports Windows space, not the Google account quota.
pub fn is_google_drive_mount(d: &Drive) -> bool {
    cfg!(windows) && matches_google_drive_mount(d.kind, d.external, &d.fs, &d.label)
}

fn matches_google_drive_mount(kind: DriveKind, external: bool, fs: &str, label: &str) -> bool {
    // Like the indexer's cloud-drive check, but require the observed filesystem and provider label
    // rather than treating every fixed FAT32 disk as Google Drive.
    kind == DriveKind::Fixed && !external && fs.eq_ignore_ascii_case("FAT32") && label.trim().eq_ignore_ascii_case("Google Drive")
}

#[cfg(test)]
mod google_drive_mount_tests {
    use super::{DriveKind, matches_google_drive_mount};

    #[test]
    fn recognizes_the_google_mount_without_a_drive_letter() {
        assert!(matches_google_drive_mount(DriveKind::Fixed, false, "FAT32", "Google Drive"));
        assert!(matches_google_drive_mount(DriveKind::Fixed, false, "fat32", " Google Drive "));
    }

    #[test]
    fn preserves_capacity_for_ordinary_volumes() {
        assert!(!matches_google_drive_mount(DriveKind::Fixed, false, "FAT32", "DATA"));
        assert!(!matches_google_drive_mount(DriveKind::Fixed, false, "NTFS", "Google Drive"));
        assert!(!matches_google_drive_mount(DriveKind::Fixed, true, "FAT32", "Google Drive"));
        assert!(!matches_google_drive_mount(DriveKind::Removable, false, "FAT32", "Google Drive"));
        assert!(!matches_google_drive_mount(DriveKind::Network, false, "FAT32", "Google Drive"));
        assert!(!matches_google_drive_mount(DriveKind::Fixed, false, "", "Google Drive"));
    }
}

/// Freedesktop icon names for a drive, tried in order. Drives are locations, not folders.
pub fn drive_icon_names(kind: DriveKind) -> &'static [&'static str] {
    match kind {
        DriveKind::Removable => &["drive-removable-media", "drive-harddisk-usb", "drive-harddisk"],
        DriveKind::Network => &["network-server", "folder-remote"],
        DriveKind::Optical => &["drive-optical", "drive-cdrom"],
        DriveKind::Fixed | DriveKind::RamDisk | DriveKind::Unknown => &["drive-harddisk", "drive-harddisk-system"],
    }
}

#[derive(Clone)]
pub struct Pinned {
    pub title: String,
    pub path: PathBuf,
    pub icon: L,
    /// A shell item ("::{CLSID}") whose picture the Windows look shows instead of the folder's, as Explorer does for cloud folders.
    pub shell_icon: Option<String>,
}

#[derive(Clone)]
pub struct Recent {
    pub name: String,
    pub target: PathBuf,
    pub used_ms: i64,
    pub is_dir: bool,
    /// The file's size, when it is a file and the metadata could be read (folders and dead paths keep `None`).
    pub size: Option<u64>,
    /// When the file was created, when Windows keeps that stamp (Home's Recent can filter by it).
    pub created_ms: Option<i64>,
}

/// Adds `path` to the sidebar's Drives section, or takes it out when it is there (issue 408).
pub fn toggle_drive_place(path: PathBuf, cx: &mut gpui::App) {
    crate::settings::update(cx, |s| {
        if let Some(i) = s.drive_places.iter().position(|p| *p == path) {
            s.drive_places.remove(i);
        } else {
            s.drive_places.push(path);
        }
    });
}

/// How many recent items Home lists (14 until 1.0.2; the user: longer).
const RECENT_SHOWN: usize = 30;

/// The recent list of Home: Windows' own recent items, the files that came into Downloads lately, and what rustyfiles copied onto this
/// PC (issue 421: "show also files you've recently downloaded or copied to the PC, like many Android file managers do"), newest first.
fn load_recent(limit: usize) -> Vec<Recent> {
    let mut all = windows_recent(limit);
    #[cfg(target_os = "linux")]
    all.extend(desktop_recent(limit));
    if RECENT_ARRIVALS.load(std::sync::atomic::Ordering::Relaxed) {
        all.extend(recent_downloads(limit));
        all.extend(arrivals());
    }
    merge_recent(all, limit)
}

/// Settings › "Downloaded and copied files in Recent" (issue 563: a folder of pictures copied lately filled the list although none
/// was opened). Off: the list is Windows' own recent items only. Set from the settings (`apply_side_effects`).
pub static RECENT_ARRIVALS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Newest first, each place once (the newest of its times), at most `limit`. Pure.
fn merge_recent(mut all: Vec<Recent>, limit: usize) -> Vec<Recent> {
    all.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
    let mut out: Vec<Recent> = Vec::with_capacity(limit);
    for r in all {
        if !out.iter().any(|o| o.target == r.target) {
            out.push(r);
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// The places taken off Home's recent items (issue 2360): "Remove from recent items" on a recent item leaves the item off this
/// list until it is used again, as "Clear" does for everything. Windows' own list of recent items is left alone, so the removal
/// is kept here as (place, the moment it was taken off in ms) and applied where the list is read. Pure.
fn recent_without(items: Vec<Recent>, removed: &[(std::path::PathBuf, i64)]) -> Vec<Recent> {
    if removed.is_empty() {
        return items;
    }
    items.into_iter().filter(|r| !removed.iter().any(|(p, at)| p == &r.target && r.used_ms <= *at)).collect()
}

/// [`recent_without`], for the Home view, which filters the places' list where it reads it.
pub(crate) fn recent_without_pub(items: Vec<Recent>, removed: &[(std::path::PathBuf, i64)]) -> Vec<Recent> {
    recent_without(items, removed)
}

/// The moment now in ms, as the recent items' times are kept (`ms_of`).
pub(crate) fn now_ms_pub() -> i64 {
    ms_of(std::time::SystemTime::now())
}

/// How far back a download or an arrival still counts as recent.
const ARRIVAL_DAYS: i64 = 14;

fn ms_of(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Whether the recent list may ask the disk about `p` on its own. A path inside a WSL distribution is left alone: the
/// asking itself starts a stopped distribution and its virtual machine although nobody opened anything there (issue 3056).
/// The sidebar icon probe learned the same lesson in issue 2087.
fn recent_probe_allowed(p: &std::path::Path) -> bool {
    !rf_win::fastcopy::on_wsl(p)
}

/// The files that came into Downloads in the last [`ARRIVAL_DAYS`] days (by when they were made there), newest first. A download
/// still being written (.crdownload, .part, .tmp) is left out.
fn recent_downloads(limit: usize) -> Vec<Recent> {
    let Some(dir) = rf_win::known::KnownFolder::Downloads.path() else { return Vec::new() };
    if !recent_probe_allowed(&dir) {
        return Vec::new();
    }
    let since = ms_of(std::time::SystemTime::now()) - ARRIVAL_DAYS * 86_400_000;
    let mut out = arrived_in(&dir, since);
    out.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
    out.truncate(limit);
    out
}

/// How many entries of one folder are looked at, at most (a Downloads folder of thousands of files must not slow Home down).
const DOWNLOADS_LOOKED_AT: usize = 2000;

/// The files made in `dir` since `since` (ms), and in its folders ONE level down whose contents changed since then.
///
/// WHY THE FOLDERS (issue 421, on 1.0.3: "I was sending the files from phone to a folder in C:\Users\User\Downloads\Nectarlink"):
/// many programs put what they receive in a folder of their own inside Downloads (a phone transfer app, Telegram Desktop, a browser
/// set to ask). A folder whose contents changed has a new modification time, so only those are opened, and only one level down.
fn arrived_in(dir: &std::path::Path, since: i64) -> Vec<Recent> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    let mut folders = Vec::new();
    for e in rd.flatten().take(DOWNLOADS_LOOKED_AT) {
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            // (a link or a junction is not followed: it can lead anywhere)
            if !meta.file_type().is_symlink() && meta.modified().is_ok_and(|t| ms_of(t) >= since) {
                folders.push(e.path());
            }
            continue;
        }
        if let Some(r) = arrived_file(&e, &meta, since) {
            out.push(r);
        }
    }
    for folder in folders {
        let Ok(rd) = std::fs::read_dir(&folder) else { continue };
        for e in rd.flatten().take(DOWNLOADS_LOOKED_AT) {
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_dir()
                && let Some(r) = arrived_file(&e, &meta, since)
            {
                out.push(r);
            }
        }
    }
    out
}

/// A file of Downloads as a recent item, when it was made there since `since` and is not a download still being written.
fn arrived_file(e: &std::fs::DirEntry, meta: &std::fs::Metadata, since: i64) -> Option<Recent> {
    let name = e.file_name().to_string_lossy().into_owned();
    let ext = name.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "crdownload" | "part" | "tmp" | "partial" | "download") || name.eq_ignore_ascii_case("desktop.ini") {
        return None;
    }
    let at = ms_of(meta.created().or_else(|_| meta.modified()).ok()?);
    (at >= since).then(|| Recent {
        name,
        target: e.path(),
        used_ms: at,
        is_dir: false,
        size: Some(meta.len()),
        created_ms: meta.created().ok().map(ms_of),
    })
}

#[cfg(test)]
mod arrived_tests {
    #[test]
    fn the_recent_list_never_probes_a_wsl_path_on_its_own() {
        use std::path::Path;
        assert!(!super::recent_probe_allowed(Path::new(r"\\wsl.localhost\Debian\home\me\a.kmz")));
        assert!(!super::recent_probe_allowed(Path::new(r"\\wsl$\Debian\home")));
        assert!(!super::recent_probe_allowed(Path::new(r"\\?\UNC\wsl.localhost\Debian\x")));
        assert!(super::recent_probe_allowed(Path::new(r"C:\Users\me\Downloads\a.pdf")));
        assert!(super::recent_probe_allowed(Path::new(r"\\nas\share\a.pdf")));
    }

    #[test]
    fn files_in_downloads_and_in_its_folders_one_level_down_count_and_deeper_ones_do_not() {
        let root = std::env::temp_dir().join(format!("rf-arrived-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Nectarlink").join("deeper")).unwrap();
        std::fs::write(root.join("a.pdf"), b"x").unwrap();
        std::fs::write(root.join("b.crdownload"), b"x").unwrap();
        std::fs::write(root.join("Nectarlink").join("photo.jpg"), b"x").unwrap();
        std::fs::write(root.join("Nectarlink").join("deeper").join("far.jpg"), b"x").unwrap();
        let mut names: Vec<String> = super::arrived_in(&root, 0).into_iter().map(|r| r.name).collect();
        names.sort();
        assert_eq!(names, ["a.pdf", "photo.jpg"], "a download being written and a file two levels down are not counted");
        // nothing made since a moment in the future
        assert!(super::arrived_in(&root, i64::MAX).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// What rustyfiles copied onto this PC lately: the items that landed at the top of a copy's destination (`note_arrivals`), kept in
/// `arrivals.json` of the settings folder, at most [`ARRIVALS_KEPT`].
static ARRIVALS: std::sync::Mutex<Option<Vec<(PathBuf, i64)>>> = std::sync::Mutex::new(None);
const ARRIVALS_KEPT: usize = 60;

fn arrivals_file() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("arrivals.json"))
}

fn with_arrivals<T>(f: impl FnOnce(&mut Vec<(PathBuf, i64)>) -> T) -> T {
    let mut g = ARRIVALS.lock().unwrap_or_else(|e| e.into_inner());
    let list = g.get_or_insert_with(|| {
        arrivals_file().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Vec<(PathBuf, i64)>>(&t).ok()).unwrap_or_default()
    });
    f(list)
}

/// Notes items a copy brought onto this PC (from another drive, a phone, a share), for Home's recent list. Called by the copy when it
/// has finished; the list is written at once (it is a few lines).
pub fn note_arrivals(items: &[PathBuf]) {
    if items.is_empty() {
        return;
    }
    let now = ms_of(std::time::SystemTime::now());
    let text = with_arrivals(|list| {
        list.retain(|(p, _)| !items.contains(p));
        list.extend(items.iter().map(|p| (p.clone(), now)));
        list.sort_by(|a, b| b.1.cmp(&a.1));
        list.truncate(ARRIVALS_KEPT);
        serde_json::to_string(list).ok()
    });
    if let (Some(t), Some(p)) = (text, arrivals_file()) {
        let _ = std::fs::write(p, t);
    }
}

/// The noted arrivals still on the disk and still recent.
fn arrivals() -> Vec<Recent> {
    let since = ms_of(std::time::SystemTime::now()) - ARRIVAL_DAYS * 86_400_000;
    let list = with_arrivals(|l| l.clone());
    list.into_iter()
        .filter(|(_, at)| *at >= since)
        .filter(|(p, _)| recent_probe_allowed(p))
        .filter_map(|(p, at)| {
            let meta = std::fs::metadata(&p).ok()?;
            Some(Recent {
                name: p.file_name()?.to_string_lossy().into_owned(),
                target: p,
                used_ms: at,
                is_dir: meta.is_dir(),
                size: (!meta.is_dir()).then(|| meta.len()),
                created_ms: meta.created().ok().map(ms_of),
            })
        })
        .collect()
}

/// What each recent-items link pointed at when it was last read, with the link's own time: a link is read through COM (a shell link
/// object each), which was done again for up to 90 links in every new window although the Recent folder had not changed. A link
/// that was written again has a new time and is read again.
static LINK_TARGETS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, (std::time::SystemTime, Option<PathBuf>)>>> = std::sync::LazyLock::new(Default::default);

/// The target of `link` (written at `written`): the remembered one when the link has not been written since, else `read` asks the
/// link and the answer, a missing one too, is remembered. Pure but for `read`.
fn cached_target(
    cache: &mut std::collections::HashMap<PathBuf, (std::time::SystemTime, Option<PathBuf>)>,
    link: &std::path::Path,
    written: std::time::SystemTime,
    read: impl FnOnce(&std::path::Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some((at, target)) = cache.get(link)
        && *at == written
    {
        return target.clone();
    }
    let target = read(link);
    cache.insert(link.to_path_buf(), (written, target.clone()));
    target
}

#[cfg(test)]
mod link_cache_tests {
    use super::cached_target;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_link_is_read_once_until_it_is_written_again() {
        let mut cache = Default::default();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let link = Path::new(r"C:\r\a.lnk");
        let mut reads = 0;
        let mut ask = |cache: &mut _, at, answer: Option<&str>| {
            cached_target(cache, link, at, |_| {
                reads += 1;
                answer.map(PathBuf::from)
            })
        };
        assert_eq!(ask(&mut cache, t0, Some(r"D:\x")), Some(PathBuf::from(r"D:\x")));
        assert_eq!(ask(&mut cache, t0, Some(r"D:\other")), Some(PathBuf::from(r"D:\x")), "not asked again");
        assert_eq!(ask(&mut cache, t0 + Duration::from_secs(1), Some(r"D:\y")), Some(PathBuf::from(r"D:\y")), "written again");
        assert_eq!(ask(&mut cache, t0 + Duration::from_secs(2), None), None);
        assert_eq!(ask(&mut cache, t0 + Duration::from_secs(2), Some(r"D:\z")), None, "a link that named nothing is not asked again either");
        assert_eq!(reads, 3);
    }
}

/// Windows' own "recent items" (%APPDATA%\Microsoft\Windows\Recent\*.lnk), newest first.
fn windows_recent(limit: usize) -> Vec<Recent> {
    let Some(dir) = dirs::data_dir().map(|d| d.join("Microsoft").join("Windows").join("Recent")) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut links: Vec<(std::time::SystemTime, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    links.sort_by(|a, b| b.0.cmp(&a.0));
    links.truncate(limit * 3);
    let mut cache = LINK_TARGETS.lock().unwrap_or_else(|p| p.into_inner());
    // (only the links of this reading stay: the folder's old ones are gone)
    cache.retain(|k, _| links.iter().any(|(_, l)| l == k));
    let mut out: Vec<Recent> = Vec::new();
    for (t, link) in links {
        let Some(target) = cached_target(&mut cache, &link, t, |l| rf_win::shortcut::resolve(l).ok().map(|i| i.target)) else { continue };
        if target.as_os_str().is_empty() || !recent_probe_allowed(&target) || out.iter().any(|r| r.target == target) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&target) else { continue };
        out.push(Recent {
            // a drive's root has no file name (a terminal or a program opened on "D:\" puts it here): it is shown by its path, not
            // as an empty row (issue 623)
            name: target.file_name().map_or_else(|| target.display().to_string(), |n| n.to_string_lossy().into_owned()),
            target,
            used_ms: t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
            is_dir: meta.is_dir(),
            size: (!meta.is_dir()).then(|| meta.len()),
            created_ms: meta.created().ok().map(ms_of),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Linux: the desktop's recent items (`recently-used.xbel`, written by the programs that open files), as Windows' Recent
/// folder is read above; only the places that still exist.
#[cfg(target_os = "linux")]
fn desktop_recent(limit: usize) -> Vec<Recent> {
    let mut out = Vec::new();
    for (target, used_ms) in rf_win::recent::items(limit * 3) {
        if !recent_probe_allowed(&target) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&target) else { continue };
        out.push(Recent {
            name: target.file_name().map_or_else(|| target.display().to_string(), |n| n.to_string_lossy().into_owned()),
            target,
            used_ms,
            is_dir: meta.is_dir(),
            size: (!meta.is_dir()).then(|| meta.len()),
            created_ms: meta.created().ok().map(ms_of),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// The two lists show the same files at the same times: nothing to draw again.
fn same_recent(a: &[Recent], b: &[Recent]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.target == y.target && x.used_ms == y.used_ms && x.is_dir == y.is_dir && x.size == y.size && x.created_ms == y.created_ms)
}

/// Whether two paths name the same folder, whatever the letters' case and a trailing separator. Pure.
fn same_folder(a: &std::path::Path, b: &std::path::Path) -> bool {
    let plain = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    plain(a) == plain(b)
}

/// Where Google Drive for desktop may keep its folder, most likely first: the "My Drive" folder of a virtual drive (any letter, as
/// "stream files" mounts it), and, when the app is installed (`installed`), the folder a "mirror files" setup uses: under the user
/// profile or at the root of a drive (`D:\\Google Drive`). Only drives in `present` are tried; the caller keeps the ones that exist.
fn google_drive_candidates(present: &[char], home: Option<&std::path::Path>, installed: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = present.iter().map(|l| PathBuf::from(format!("{l}:\\My Drive"))).collect();
    if installed {
        for name in ["My Drive", "Google Drive"] {
            out.extend(home.map(|h| h.join(name)));
            out.extend(present.iter().map(|l| PathBuf::from(format!("{l}:\\{name}"))));
        }
    }
    out
}

#[cfg(test)]
mod google_drive_tests {
    use super::google_drive_candidates;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_folder_on_another_drive_and_a_virtual_drive_of_any_letter_are_candidates() {
        let c = google_drive_candidates(&['C', 'D', 'P'], Some(Path::new("C:\\Users\\u")), true);
        assert!(c.contains(&PathBuf::from("D:\\Google Drive")), "{c:?}");
        assert!(c.contains(&PathBuf::from("P:\\My Drive")), "a stream drive is not always G:");
        assert!(c.contains(&PathBuf::from("C:\\Users\\u\\Google Drive")));
        assert!(!c.contains(&PathBuf::from("E:\\Google Drive")), "a drive that is not there is not tried");
    }

    #[test]
    fn without_the_app_only_the_virtual_drive_folder_is_looked_for() {
        let c = google_drive_candidates(&['C', 'D'], Some(Path::new("C:\\Users\\u")), false);
        assert_eq!(c, vec![PathBuf::from("C:\\My Drive"), PathBuf::from("D:\\My Drive")]);
    }
}

/// Cloud folders (OneDrive, Dropbox, iCloud, Google Drive) and WSL distributions.
fn load_cloud_and_wsl() -> Vec<Pinned> {
    let mut out = Vec::new();
    let mut add = |title: String, path: PathBuf, icon: L, shell_icon: Option<String>| {
        // (one folder written two ways is one row: issue 987, Nextcloud registers each account twice, once with a trailing
        // separator; both rows were listed and both lit up when one was open)
        if !path.is_dir() {
            return;
        }
        match out.iter_mut().find(|p: &&mut Pinned| same_folder(&p.path, &path)) {
            Some(known) => {
                // (the longer name says more: "Nextcloud - cloud.example.com - User" over a bare "Nextcloud")
                if title.chars().count() > known.title.chars().count() {
                    known.title = title;
                }
                if known.shell_icon.is_none() {
                    known.shell_icon = shell_icon;
                }
            }
            None => out.push(Pinned { title, path, icon, shell_icon }),
        }
    };
    for (var, title) in [("OneDriveConsumer", "OneDrive"), ("OneDriveCommercial", "OneDrive (İş)"), ("OneDrive", "OneDrive")] {
        if let Some(v) = std::env::var_os(var) {
            add(title.into(), PathBuf::from(v), L::Cloud, None);
        }
    }
    if let Some(home) = dirs::home_dir() {
        add("iCloud Drive".into(), home.join("iCloudDrive"), L::Cloud, None);
        add("Dropbox".into(), home.join("Dropbox"), L::Cloud, None);
    }
    if let Some(local) = dirs::data_local_dir() {
        // Dropbox records its real location in info.json
        if let Ok(t) = std::fs::read_to_string(local.join("Dropbox").join("info.json")) {
            if let Some(i) = t.find("\"path\": \"") {
                let rest = &t[i + 9..];
                if let Some(j) = rest.find('"') {
                    add("Dropbox".into(), PathBuf::from(rest[..j].replace("\\\\", "\\")), L::Cloud, None);
                }
            }
        }
    }
    // (issue 3259: only G: and H: were looked at, so a folder on D:, or a virtual drive with another letter, was never listed)
    #[cfg(windows)]
    let installed = windows_registry::CURRENT_USER.open(r"Software\Google\DriveFS").is_ok();
    #[cfg(not(windows))]
    let installed = false;
    let network: Vec<char> = rf_win::drives::mapped_drives().into_iter().map(|(l, _)| l).collect();
    let present: Vec<char> = ('A'..='Z').filter(|&l| !network.contains(&l) && rf_win::drives::letter_present(l)).collect();
    for path in google_drive_candidates(&present, dirs::home_dir().as_deref(), installed) {
        add("Google Drive".into(), path, L::Cloud, None);
    }
    // every other sync root Windows knows (issue 141: Proton Drive, pCloud, Nextcloud, Box, MEGA ...), as Explorer lists them; one
    // that is already in the list above (OneDrive) stays as it is. Each with its navigation-pane item's picture, as in Explorer.
    let roots = rf_win::syncroots::list();
    for r in &roots {
        add(r.name.clone(), r.path.clone(), L::Cloud, r.shell_item());
    }
    // and the folders a client pins to Explorer's navigation pane itself (MEGA's sync folders), but not a root's own item (Proton
    // Drive pins its account folder, which holds its root "My files")
    for r in rf_win::syncroots::without_root_items(rf_win::syncroots::pinned_folders(), &roots) {
        let shell_icon = r.shell_item();
        add(r.name, r.path, L::Cloud, shell_icon);
    }
    // WSL distributions registered for this user
    #[cfg(windows)]
    if let Ok(lxss) = windows_registry::CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Lxss") {
        if let Ok(keys) = lxss.keys() {
            for k in keys {
                if let Ok(d) = lxss.open(&k) {
                    if let Ok(name) = d.get_string("DistributionName") {
                        let path = PathBuf::from(format!(r"\\wsl.localhost\{name}"));
                        out.push(Pinned { title: format!("WSL: {name}"), path, icon: L::SquareTerminal, shell_icon: None });
                    }
                }
            }
        }
    }
    out
}

pub struct Places {
    pub drives: Vec<Drive>,
    pub cloud: Vec<Pinned>,
    pub pinned: Vec<Pinned>,
    /// The user's folders (Desktop, Downloads...) as Windows has them now, for the sidebar's own section of them
    /// (`sidebar_user_folders`); read with the pins whether that section is shown or not, as they cost one shell call each. Each with
    /// its known folder, whose "This PC" item gives the section its pictures in the Windows look.
    pub user_folders: Vec<(KnownFolder, Pinned)>,
    pub recent: Vec<Recent>,
    /// Windows writes no recent items (switched off in its settings or by a policy): Home says so instead of an empty list.
    pub recent_off: bool,
    pub libraries: Vec<rf_win::libraries::Library>,
    /// Network locations ("Add a network location" shortcuts): (name, target).
    pub network: Vec<(String, std::path::PathBuf)>,
    /// Devices under This PC that are not drives (MTP phones, cameras): browsed as shell
    /// folders.
    pub devices: Vec<rf_win::shellfolder::ShellChild>,
    /// Whether the Windows Recycle Bin contains items; `None` until the shell has answered.
    pub recycle_full: Option<bool>,
    recycle_icon_hovered: bool,
    pub loaded: bool,
    /// The recent items and the cloud / WSL entries are in too (they come a little after `loaded`: see `refresh`).
    pub extras_loaded: bool,
    _task: Option<Task<()>>,
    _recycle_task: Option<Task<()>>,
    _recent_task: Option<Task<()>>,
    /// When the reading that gave `recent` began: an older reading that arrives later does not replace it.
    recent_read: Option<std::time::Instant>,
    /// The watch on Windows' Recent folder (see `watch_recent`).
    _recent_watch: Option<rf_win::watch::DirWatch>,
    /// The cloud / WSL entries have been read (the other half of `extras_loaded`).
    cloud_done: bool,
    /// The first reading of the recent items (see `first_recent`): waiting its moment, or reading.
    _first_recent: Option<Task<()>>,
    /// The first reading has been asked for now (Home is shown), not for later.
    first_recent_now: bool,
}

impl Places {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // A window of an app already running starts with the lists its last reading found, and reads them again behind: the sidebar
        // of a new window filled in a frame after the list, and that window was still changing ~25 ms after its rows were there
        // (the speed test of 2026-12-08). The first window of a start has none and reads as before.
        let last = LAST_READ.lock().ok().and_then(|g| g.clone());
        let seeded = last.is_some();
        let (pinned, user_folders, drives, libraries, network, cloud) = last.unwrap_or_default();
        let mut this =
            Self {
                drives,
                cloud,
                pinned,
                user_folders,
                recent: Vec::new(),
                recent_off: false,
                libraries,
                network,
                devices: Vec::new(),
                recycle_full: None,
                recycle_icon_hovered: false,
                loaded: seeded,
                extras_loaded: false,
                _task: None,
                _recycle_task: None,
                _recent_task: None,
                recent_read: None,
                _recent_watch: None,
                cloud_done: false,
                _first_recent: None,
                first_recent_now: false,
            };
        this.refresh(cx);
        this.watch_recent(cx);
        // the drives the user hides (Settings > Files and folders, a drive's own menu) leave and come back at once
        let mut hidden = rf_win::drives::hidden();
        // and the pins, when they change anywhere (a pinned folder deleted or renamed: `pins_follow`)
        let mut pins = cx.global::<crate::settings::Settings>().pinned.clone();
        let mut recycle_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let mut show_libraries = cx.global::<crate::settings::Settings>().show_libraries;
        cx.observe_global::<crate::settings::Settings>(move |p, cx| {
            let now = rf_win::drives::hidden();
            let settings = cx.global::<crate::settings::Settings>();
            let now_pins = settings.pinned.clone();
            let now_libraries = settings.show_libraries;
            let now_recycle_theme = settings.windows_file_explorer_theme;
            if recycle_theme && !now_recycle_theme {
                p.set_recycle_icon_hovered(false, cx);
            }
            recycle_theme = now_recycle_theme;
            if now != hidden || now_pins != pins || now_libraries != show_libraries {
                hidden = now;
                pins = now_pins;
                show_libraries = now_libraries;
                p.refresh(cx);
            }
        })
        .detach();
        // Notice drives appearing/disappearing (USB, network mappings) without any shell hooks.
        cx.spawn(async move |this, cx| {
            let mut mask = rf_win::drives::drive_mask();
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                // (the window's sidebar is gone: stop. The loop looked only when the mask changed, so every closed window left a
                // wake-up every 3 s behind for the rest of the run, found in Codex's audit of 2026-12-21)
                if this.upgrade().is_none() {
                    break;
                }
                let now = rf_win::drives::drive_mask();
                if now != mask {
                    mask = now;
                    if this.update(cx, |p, cx| p.refresh(cx)).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
        // Phones come and go without a drive letter: ask the shell now and then. Off the UI
        // thread, and the list is only replaced when it changed. Not while no window is in front
        // of the user (minimised, or another app active): enumerating This PC loads shell
        // extensions and can touch the drives; the look happens again when one comes back.
        let mut misses: std::collections::HashMap<String, u8> = std::collections::HashMap::new();
        cx.spawn(async move |this, cx| loop {
            if !rf_win::window::app_in_front() {
                cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                if this.upgrade().is_none() {
                    break;
                }
                continue;
            }
            let found = cx.background_spawn(async move { rf_win::shellfolder::devices() }).await;
            let alive = this
                .update(cx, |p, cx| {
                    let found = steady_devices(&p.devices, found, &mut misses, DEVICE_MISSES);
                    if p.devices != found {
                        p.devices = found;
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
            cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
        })
        .detach();
        // The drives' free space moves without a drive coming or going (an install, a delete, a download), and nothing else reads
        // it again: the bars kept the numbers of the window's first reading (issue 2331). Read it when a rustyfiles window comes in
        // front (the change was most likely made in another app) and every 10 s while one stays there, off the UI thread. Not on
        // network drives: a share that is gone can hold the call for seconds.
        // The name and the file system are read with the space. Formatting a drive in another program changes both while its
        // letter stays the same and the old words stayed until a restart (issue 2710).
        cx.spawn(async move |this, cx| {
            let (mut was_front, mut read_at) = (false, None::<std::time::Instant>);
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let front = rf_win::window::app_in_front();
                let due = space_due(front, was_front, read_at.map(|t| t.elapsed()));
                was_front = front;
                if !due {
                    if this.upgrade().is_none() {
                        break;
                    }
                    continue;
                }
                read_at = Some(std::time::Instant::now());
                let Ok(roots) = this.update(cx, |p, _| {
                    p.drives.iter().filter(|d| d.kind != DriveKind::Network && !d.no_media).map(|d| (d.letter, d.root.clone())).collect::<Vec<_>>()
                }) else {
                    break;
                };
                let read: Vec<DriveReading> = cx
                    .background_spawn(async move {
                        roots
                            .into_iter()
                            .filter_map(|(letter, root)| {
                                let (free, total) = rf_win::drives::space_of(&root)?;
                                let name = rf_win::drives::label_and_fs_of(&root);
                                Some(DriveReading { letter, free, total, name })
                            })
                            .collect()
                    })
                    .await;
                let alive = this
                    .update(cx, |p, cx| {
                        if put_space(&mut p.drives, &read) {
                            p.remember_read();
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        this
    }

    /// Updates the cached Recycle Bin fullness and notifies sidebar observers only when it changed.
    pub fn set_recycle_full(&mut self, full: bool, cx: &mut Context<Self>) {
        if apply_recycle_full(&mut self.recycle_full, full) {
            cx.notify();
        }
    }

    /// Looks into the Recycle Bin's own folders once for whether it holds any items and updates [`Self::recycle_full`] (issue 2113). Not the
    /// shell's `SHQueryRecycleBin`: that walked every item, and a bin of 130,000 items took a core for half an hour.
    pub fn refresh_recycle_icon(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let full = cx.background_spawn(async { rf_win::recycle::is_full() }).await;
            let _ = this.update(cx, |places, cx| if let Some(full) = full { places.set_recycle_full(full, cx) });
        })
        .detach();
    }

    pub fn set_recycle_icon_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.recycle_icon_hovered == hovered {
            return;
        }
        self.recycle_icon_hovered = hovered;
        if !hovered {
            self._recycle_task = None;
            return;
        }

        self._recycle_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let full = cx.background_spawn(async { rf_win::recycle::is_full() }).await;
                if this.update(cx, |places, cx| if let Some(full) = full { places.set_recycle_full(full, cx) }).is_err() {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
            }
        }));
    }

    /// Keeps the recent items in step with Windows: its Recent folder is watched, and the list is read again a moment after a
    /// shortcut is written there. The list was read at the start and on F5 only, and the app stays open for days: Home showed the
    /// files of the morning in the evening (issue 341: "a gap of up to 10 hours between entries").
    fn watch_recent(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = rf_win::dock::startrecent::recent_dir() else { return };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        // (a file opened in a program writes its shortcut in two or three steps: one reading after them)
        match rf_win::watch::watch_dir(&dir, std::time::Duration::from_millis(1500), move || {
            let _ = tx.unbounded_send(());
        }) {
            Ok(w) => self._recent_watch = Some(w),
            Err(e) => {
                log::warn!("recent items: the folder cannot be watched: {e:#}");
                return;
            }
        }
        self._recent_task = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while rx.next().await.is_some() {
                let began = std::time::Instant::now();
                // "Remove from recent items" (issue 2360): read the removals here, on the UI thread, before the background read
                let removed: Vec<(std::path::PathBuf, i64)> = cx.try_read_global::<crate::settings::Settings, _>(|s, _| s.recent_removed.clone()).unwrap_or_default();
                let read = cx.background_spawn(async move {
                    let recent = recent_without(load_recent(RECENT_SHOWN), &removed);
                    rf_win::localized::warm(recent.iter().filter(|r| r.is_dir).flat_map(|r| crate::nav_touch::label_paths(&r.target)));
                    (recent, rf_win::dock::startrecent::recent_tracking_on())
                });
                let (recent, tracking) = read.await;
                // (several changes that came during the reading are one more reading, not one each)
                while rx.try_recv().is_ok() {}
                let alive = this.update(cx, |p, cx| {
                    p.recent_read = Some(began);
                    if !same_recent(&p.recent, &recent) || p.recent_off == tracking {
                        p.recent = recent;
                        p.recent_off = !tracking;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Home is shown: the recent items it lists are read now, not at the moment `refresh` set for them.
    pub fn ensure_recent(&mut self, cx: &mut Context<Self>) {
        if self.recent_read.is_none() && !self.first_recent_now {
            self.first_recent(None, cx);
        }
    }

    /// The first reading of the recent items, `delay` after it was asked for (`None`: at once; it also takes the place of one that
    /// is still waiting). WHY LATER: the list is shown by Home and by the jump list only, and its reading (a shortcut file resolved
    /// for each item) took 60 to 100 ms of CPU in the first seconds of a start that opens a folder, which the first window does not wait for.
    fn first_recent(&mut self, delay: Option<std::time::Duration>, cx: &mut Context<Self>) {
        self.first_recent_now = delay.is_none();
        self._first_recent = Some(cx.spawn(async move |this, cx| {
            if let Some(d) = delay {
                cx.background_executor().timer(d).await;
            }
            let began = std::time::Instant::now();
            let removed: Vec<(std::path::PathBuf, i64)> = cx.try_read_global::<crate::settings::Settings, _>(|s, _| s.recent_removed.clone()).unwrap_or_default();
            let (recent, tracking) = cx
                .background_spawn(async move {
                    let recent = recent_without(load_recent(RECENT_SHOWN), &removed);
                    rf_win::localized::warm(recent.iter().filter(|r| r.is_dir).flat_map(|r| crate::nav_touch::label_paths(&r.target)));
                    (recent, rf_win::dock::startrecent::recent_tracking_on())
                })
                .await;
            let _ = this.update(cx, |p, cx| {
                if p.recent_read.is_none_or(|at| at <= began) {
                    p.recent = recent;
                    p.recent_off = !tracking;
                    p.recent_read = Some(began);
                }
                p.extras_loaded = p.cloud_done;
                cx.notify();
            });
        }));
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let user_pins = cx.try_global::<crate::settings::Settings>().and_then(|s| s.pinned.clone());
        // (the libraries are listed in the sidebar only when the setting is on; reading them costs 30 to 50 ms of CPU at a start, and a
        // library that is opened some other way is read by its own listing: `Msg::LibrarySave`)
        let want_libraries = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.show_libraries);
        // Two pieces of work, so that the sidebar does not wait for the slow one. The recent items ask the disk about the place each
        // one names (a stat each), and so do the cloud entries (OneDrive, Dropbox, Google Drive...); a place that has to wake up first
        // (an offline share, a sleeping disk, a WSL folder opened lately) answers after seconds. The WSL distributions are read from
        // the registry and cost nothing. The pinned folders and the drives need none of that.
        // The lists are not complete until the second piece is in, so the jump list waits for it again after a refresh.
        self.extras_loaded = false;
        // (issue 2027: each piece says when it is done and how long it took, so a place that never answers shows in the log)
        log::debug!("places: reading");
        let work = cx.background_spawn(async move {
            let t = std::time::Instant::now();
            let known = rf_win::known_folders();
            // (SHGetKnownFolderPath: a folder moved to another drive or into a sync folder is found where it is now)
            let user_folders: Vec<(KnownFolder, Pinned)> =
                known.iter().map(|(k, path)| (*k, Pinned { title: k.title().to_string(), path: path.clone(), icon: known_icon(*k), shell_icon: None })).collect();
            let pinned = match user_pins {
                None => known
                    .into_iter()
                    .map(|(k, path)| Pinned { title: k.title().to_string(), path, icon: known_icon(k), shell_icon: None })
                    .collect::<Vec<_>>(),
                Some(paths) => paths
                    .into_iter()
                    .map(|path| match known.iter().find(|(_, p)| *p == path) {
                        Some((k, _)) => Pinned { title: k.title().to_string(), path, icon: known_icon(*k), shell_icon: None },
                        None => Pinned {
                            title: rf_core::history::pin_name(&path),
                            path,
                            icon: L::Folder,
                            shell_icon: None,
                        },
                    })
                    .collect(),
            };
            // (less the drives the user hides and the ones Explorer hides)
            let drives = rf_win::drives::visible_drives();
            let libraries = if want_libraries { rf_win::libraries::list() } else { Vec::new() };
            let network = rf_win::network::network_shortcuts();
            log::debug!("places: pins, drives, libraries and network read in {} ms", t.elapsed().as_millis());
            (pinned, user_folders, drives, libraries, network)
        });
        let began = std::time::Instant::now();
        // The first reading of the recent items waits (see `first_recent`): only Home and the jump list show them, and reading them
        // costs 60 to 100 ms of CPU in the first seconds of a start that opens a folder. The cloud entries go on now: the sidebar has them.
        let first = self.recent_read.is_none();
        if first && self._first_recent.is_none() {
            self.first_recent(Some(std::time::Duration::from_secs(3)), cx);
        }
        // "Remove from recent items" (issue 2360): read the removals here, on the UI thread, before the background read
        let removed: Vec<(std::path::PathBuf, i64)> = cx.try_global::<crate::settings::Settings>().map(|s| s.recent_removed.clone()).unwrap_or_default();
        let extras = cx.background_spawn(async move {
            let recent = if first {
                None
            } else {
                let recent = recent_without(load_recent(RECENT_SHOWN), &removed);
                // the localized names the jump list and the Home view show for these folders are read here, on this thread: the
                // drawing only looks in the cache (see rf_win::localized::label_if_known)
                rf_win::localized::warm(recent.iter().filter(|r| r.is_dir).flat_map(|r| crate::nav_touch::label_paths(&r.target)));
                Some((recent, rf_win::dock::startrecent::recent_tracking_on()))
            };
            let r = (recent, load_cloud_and_wsl());
            log::debug!("places: recent, cloud and WSL read in {} ms", began.elapsed().as_millis());
            r
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let (pinned, user_folders, mut drives, libraries, network) = work.await;
            // the names of the pinned folders and of the folders above them (the breadcrumb of a click on a pin), read off the UI
            // thread and not in the piece the sidebar waits for
            let pin_paths: Vec<PathBuf> = pinned.iter().chain(user_folders.iter().map(|(_, f)| f)).flat_map(|p| crate::nav_touch::label_paths(&p.path)).collect();
            let pin_names = cx.background_spawn(async move { rf_win::localized::warm(pin_paths) });
            let gone = this.update(cx, |p, cx| {
                // Demo hook (#3065): with RUSTYFILES_EJECT_FAKE=1 a made-up removable Z: drive is listed until it is force-stopped,
                // and comes back once it is reconnected (the same switch the Dock's eject panel uses).
                if std::env::var_os("RUSTYFILES_EJECT_FAKE").is_some() {
                    drives.retain(|d| d.letter != 'Z');
                    if !crate::stopped_drives::is_stopped('Z', cx) {
                        drives.push(Drive {
                            root: PathBuf::from("Z:\\"),
                            letter: 'Z',
                            label: "DENEME".to_string(),
                            kind: DriveKind::Removable,
                            total: 0,
                            free: 0,
                            fs: String::new(),
                            external: false,
                            no_media: false,
                        });
                    }
                }
                // A drive that is gone from the system (unplugged, ejected elsewhere) takes the panes on it Home, as our own eject does
                // (issue 764: Explorer closes such tabs; going Home keeps the window's tabs as they were). A drive only hidden from the
                // list is still there and is left alone.
                let gone: Vec<char> = p
                    .drives
                    .iter()
                    .map(|d| d.letter)
                    .filter(|l| !drives.iter().any(|d| d.letter == *l) && !rf_win::drives::letter_present(*l))
                    .collect();
                p.pinned = pinned;
                p.user_folders = user_folders;
                p.drives = drives;
                // a drive that is back in the active list (replugged or reconnected) leaves the disconnected rows
                crate::stopped_drives::retain_present(&p.drives, cx);
                p.libraries = libraries;
                p.network = network;
                p.loaded = true;
                p.remember_read();
                cx.notify();
                gone
            });
            // The panes on a drive that is gone go Home AFTER the places are updated, not inside that update: a pane that goes Home
            // asks the places for its lists, and an entity cannot be updated while it is being updated. Inside, rustyfiles ended
            // with "cannot update Places while it is already being updated" when a Cryptomator vault locked with a tab in it
            // (issue 3706); any drive that went away under an open tab took the same way.
            if let Ok(gone) = gone
                && !gone.is_empty()
            {
                let _ = cx.update(|cx| {
                    for letter in gone {
                        log::info!("places: {letter}: is gone; panes on it go Home");
                        crate::workspace::release_drive(letter, cx);
                    }
                });
            }
            let (recent, cloud) = extras.await;
            let _ = this.update(cx, |p, cx| {
                // (the cloud entries can take seconds: the watch may have read the recent items again meanwhile)
                if let Some((recent, tracking)) = recent
                    && p.recent_read.is_none_or(|at| at <= began)
                {
                    p.recent = recent;
                    p.recent_off = !tracking;
                    p.recent_read = Some(began);
                }
                p.cloud = cloud;
                p.cloud_done = true;
                p.extras_loaded = p.recent_read.is_some();
                p.remember_read();
                cx.notify();
            });
            if pin_names.await > 0 {
                // a pinned folder has a localized name: the views that show it are drawn again
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        }));
    }
}

/// What the last reading of the places found (pins, user folders, drives, libraries, network shortcuts, cloud folders), for a
/// window opened later to start with (see [`Places::new`]).
type LastRead = (Vec<Pinned>, Vec<(KnownFolder, Pinned)>, Vec<Drive>, Vec<rf_win::libraries::Library>, Vec<(String, PathBuf)>, Vec<Pinned>);
static LAST_READ: std::sync::Mutex<Option<LastRead>> = std::sync::Mutex::new(None);

impl Places {
    fn remember_read(&self) {
        if let Ok(mut g) = LAST_READ.lock() {
            *g = Some((self.pinned.clone(), self.user_folders.clone(), self.drives.clone(), self.libraries.clone(), self.network.clone(), self.cloud.clone()));
        }
    }
}

pub fn known_icon(k: KnownFolder) -> L {
    match k {
        KnownFolder::Desktop => L::Monitor,
        KnownFolder::Downloads => L::Download,
        KnownFolder::Documents => L::FileText,
        KnownFolder::Pictures => L::Image,
        KnownFolder::Music => L::Music,
        KnownFolder::Videos => L::Video,
        KnownFolder::Profile => L::House,
    }
}

pub fn drive_icon(d: &Drive) -> L {
    match d.kind {
        DriveKind::Removable => L::Usb,
        DriveKind::Network => L::Network,
        DriveKind::Optical => L::Disc3,
        _ => L::HardDrive,
    }
}

/// The user's pins after `from` was deleted (`to` None) or moved or renamed to `to`: a pin on `from` or inside it goes, or follows it.
/// `None` when no pin is touched.
///
/// WHY (a deleted folder stayed in the sidebar): the pins are a list in the settings, and deleting or renaming the folder did not touch it.
pub fn pins_after(pins: &[std::path::PathBuf], from: &std::path::Path, to: Option<&std::path::Path>) -> Option<Vec<std::path::PathBuf>> {
    let touched = |p: &std::path::PathBuf| p.starts_with(from);
    if !pins.iter().any(touched) {
        return None;
    }
    Some(
        pins.iter()
            .filter_map(|p| match (p.strip_prefix(from), to) {
                (Ok(_), None) => None,
                (Ok(rest), Some(to)) => Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) }),
                (Err(_), _) => Some(p.clone()),
            })
            .collect(),
    )
}

/// Applies [`pins_after`] to the user's own pin list (the default pins, when the user never changed them, are the known folders and
/// stay as they are).
pub fn pins_follow(cx: &mut App, from: &std::path::Path, to: Option<&std::path::Path>) {
    // (the sidebar's folder groups follow it too)
    crate::sidebar_groups::follow(cx, from, to);
    let Some(list) = cx.global::<crate::settings::Settings>().pinned.clone() else { return };
    if let Some(next) = pins_after(&list, from, to) {
        crate::settings::update(cx, move |s| s.pinned = Some(next));
    }
}

/// Whether the drives' space is read now: when a rustyfiles window has just come in front, or 10 s after the last reading while
/// one stays there (`since` is the time since that reading, None before the first). Pure.
fn space_due(front: bool, was_front: bool, since: Option<std::time::Duration>) -> bool {
    front && (!was_front || since.is_none_or(|d| d >= std::time::Duration::from_secs(10)))
}

/// One drive as the space reading found it. The name holds the label and the file system and is
/// None while the volume cannot be read.
struct DriveReading {
    letter: char,
    free: u64,
    total: u64,
    name: Option<(String, String)>,
}

/// What of a drive's space is actually shown: the free, used and total numbers as they are
/// written, and the bar's fill to a tenth of a percent. The exact byte counts are kept on the
/// drive either way; only a change in what is shown is worth a redraw of every window.
fn shown_space(free: u64, total: u64) -> (String, String, String, u64) {
    let used = total.saturating_sub(free);
    let permille = if total > 0 { used.saturating_mul(1000) / total } else { 0 };
    (rf_core::format::size(free), rf_core::format::size(used), rf_core::format::size(total), permille)
}

/// Puts the readings just taken on their drives. True when what is shown of one of them changed:
/// a system drive's free bytes move a little on nearly every reading, and that alone redrew every
/// window every ten seconds although no number or bar on the screen had changed. Pure.
fn put_space(drives: &mut [Drive], read: &[DriveReading]) -> bool {
    let mut changed = false;
    for reading in read {
        let Some(d) = drives.iter_mut().find(|d| d.letter == reading.letter) else { continue };
        if shown_space(d.free, d.total) != shown_space(reading.free, reading.total) {
            changed = true;
        }
        (d.free, d.total) = (reading.free, reading.total);
        if let Some((label, fs)) = &reading.name
            && (&d.label, &d.fs) != (label, fs)
        {
            d.label.clone_from(label);
            d.fs.clone_from(fs);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod space_tests {
    use super::{DriveReading, put_space};
    use rf_win::{Drive, DriveKind};
    use std::path::PathBuf;

    fn drive(letter: char, free: u64, total: u64) -> Drive {
        Drive { root: PathBuf::from(format!("{letter}:\\")), letter, label: String::new(), kind: DriveKind::Fixed, total, free, fs: String::new(), external: false, no_media: false }
    }

    fn reading(letter: char, free: u64, total: u64) -> DriveReading {
        DriveReading { letter, free, total, name: None }
    }

    /// Issue 2331: a drive whose free space moved shows the new number; the same numbers again change nothing (no redraw).
    #[test]
    fn a_drive_takes_its_new_free_space() {
        let mut drives = vec![drive('C', 100, 500), drive('D', 7, 9)];
        assert!(put_space(&mut drives, &[reading('C', 80, 500), reading('D', 7, 9)]));
        assert_eq!((drives[0].free, drives[1].free), (80, 7));
        assert!(!put_space(&mut drives, &[reading('C', 80, 500), reading('D', 7, 9)]));
        // (a drive that left the list meanwhile is skipped)
        assert!(!put_space(&mut drives, &[reading('E', 1, 2)]));
    }

    /// A system drive's free bytes move a little on nearly every reading: when no shown number
    /// and no bar fill changes, nothing is redrawn, but the exact reading is still kept.
    #[test]
    fn a_small_move_of_free_bytes_redraws_nothing() {
        let total = 500_000_000_000;
        let mut drives = vec![drive('C', 100_000_000_000, total)];
        assert!(!put_space(&mut drives, &[reading('C', 100_000_000_000 - 4096, total)]));
        assert_eq!(drives[0].free, 100_000_000_000 - 4096);
        // a move the numbers show does redraw
        assert!(put_space(&mut drives, &[reading('C', 99_000_000_000, total)]));
    }

    /// Issue 2710: a drive formatted in another program shows the name and the file system it has
    /// now. The same reading again changes nothing.
    #[test]
    fn a_formatted_drive_takes_its_new_name_and_file_system() {
        let mut drives = vec![drive('E', 10, 100)];
        drives[0].label = "OLD".into();
        drives[0].fs = "FAT32".into();
        let read = [DriveReading { letter: 'E', free: 90, total: 100, name: Some(("NEW".into(), "exFAT".into())) }];
        assert!(put_space(&mut drives, &read));
        assert_eq!((drives[0].label.as_str(), drives[0].fs.as_str(), drives[0].free), ("NEW", "exFAT", 90));
        assert!(!put_space(&mut drives, &read));
    }

    /// Issue 2331: the space is read when a window comes in front (it was most likely changed in another app), then every 10 s;
    /// never while no rustyfiles window is in front.
    #[test]
    fn the_space_is_read_on_coming_in_front_and_then_every_ten_seconds() {
        use super::space_due;
        use std::time::Duration;
        let s = Duration::from_secs;
        assert!(space_due(true, false, Some(s(2))), "just came in front");
        assert!(!space_due(true, true, Some(s(2))), "in front, read 2 s ago");
        assert!(space_due(true, true, Some(s(10))), "in front, read 10 s ago");
        assert!(space_due(true, true, None), "in front, never read");
        assert!(!space_due(false, true, Some(s(60))), "not in front");
        assert!(!space_due(false, false, None), "not in front");
    }
}

#[cfg(test)]
mod cloud_row_tests {
    use super::same_folder;
    use std::path::Path;

    /// Issue 987: Nextcloud writes one folder with and without a trailing separator; it is one folder.
    #[test]
    fn one_folder_written_two_ways_is_one_folder() {
        assert!(same_folder(Path::new(r"C:\Users\me\NextcloudB\"), Path::new(r"c:\users\me\NextcloudB")));
        assert!(!same_folder(Path::new(r"C:\Users\me\NextcloudA"), Path::new(r"C:\Users\me\NextcloudB")));
    }
}

#[cfg(test)]
mod recent_merge_tests {
    use super::{Recent, merge_recent};
    use std::path::PathBuf;

    fn r(p: &str, at: i64) -> Recent {
        Recent { name: p.into(), target: PathBuf::from(p), used_ms: at, is_dir: false, size: None, created_ms: None }
    }

    /// Issue 421: downloads and copies join Windows' recent items: newest first, each place once, at most the limit.
    #[test]
    fn the_sources_are_merged_newest_first_once_each() {
        let all = vec![r(r"C:\a.txt", 10), r(r"C:\dl\b.zip", 30), r(r"C:\a.txt", 50), r(r"D:\c.jpg", 20)];
        let m = merge_recent(all, 2);
        let names: Vec<&str> = m.iter().map(|x| x.target.to_str().unwrap()).collect();
        assert_eq!(names, [r"C:\a.txt", r"C:\dl\b.zip"]);
        assert_eq!(m[0].used_ms, 50, "a place's newest time");
    }

    /// Issue 2360: an item taken off Home's recent items stays off until it is used again; the others stay.
    #[test]
    fn a_removed_item_stays_off_until_it_is_used_again() {
        let items = vec![r(r"C:\a.txt", 10), r(r"C:\b.txt", 20), r(r"C:\c.txt", 30)];
        let removed = vec![(PathBuf::from(r"C:\b.txt"), 25)];
        let kept: Vec<String> = super::recent_without(items.clone(), &removed).into_iter().map(|x| x.target.to_string_lossy().into_owned()).collect();
        assert_eq!(kept, [r"C:\a.txt", r"C:\c.txt"]);
        // used again after the removal: it is back
        let reused = vec![r(r"C:\a.txt", 10), r(r"C:\b.txt", 26), r(r"C:\c.txt", 30)];
        let kept: Vec<String> = super::recent_without(reused, &removed).into_iter().map(|x| x.target.to_string_lossy().into_owned()).collect();
        assert_eq!(kept, [r"C:\a.txt", r"C:\b.txt", r"C:\c.txt"]);
        // nothing removed: the list is as it was
        assert_eq!(super::recent_without(items, &[]).len(), 3);
    }
}

#[cfg(test)]
mod pins_follow_tests {
    use super::pins_after;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_pin_goes_with_its_folder_or_follows_it() {
        let pins = vec![PathBuf::from(r"C:\a\Work"), PathBuf::from(r"C:\a\Work\inner"), PathBuf::from(r"D:\Photos")];
        assert_eq!(pins_after(&pins, Path::new(r"C:\a\Work"), None), Some(vec![PathBuf::from(r"D:\Photos")]), "deleted: it and what was inside go");
        assert_eq!(
            pins_after(&pins, Path::new(r"C:\a\Work"), Some(Path::new(r"C:\a\Job"))),
            Some(vec![PathBuf::from(r"C:\a\Job"), PathBuf::from(r"C:\a\Job\inner"), PathBuf::from(r"D:\Photos")])
        );
        assert_eq!(pins_after(&pins, Path::new(r"C:\a\Wor"), None), None, "a name that only starts the same is another folder");
        assert_eq!(pins_after(&pins, Path::new(r"E:\x"), None), None);
    }
}

/// How many looks in a row (5 s apart) a device may be missing from This PC before it leaves the sidebar.
const DEVICE_MISSES: u8 = 4;

/// The devices to show after a look at This PC that found `found`: a device that is missing keeps its place until it has been missing
/// `limit` looks in a row (`misses` counts them). Issue 217: a receiver on the Wi-Fi (Denon AVR-X1800H), a DSL box, are media devices
/// the shell finds on the network on one look and not on the next, and they came and went in the sidebar every few seconds; Explorer
/// keeps them. A new device is shown at once.
fn steady_devices(
    shown: &[rf_win::shellfolder::ShellChild],
    found: Vec<rf_win::shellfolder::ShellChild>,
    misses: &mut std::collections::HashMap<String, u8>,
    limit: u8,
) -> Vec<rf_win::shellfolder::ShellChild> {
    let mut out = found;
    for d in &out {
        misses.remove(&d.parsing);
    }
    for d in shown {
        if out.iter().any(|f| f.parsing == d.parsing) {
            continue;
        }
        let n = misses.entry(d.parsing.clone()).or_insert(0);
        *n += 1;
        if *n < limit {
            out.push(d.clone());
        } else {
            misses.remove(&d.parsing);
        }
    }
    out
}

/// Maps cached Recycle Bin fullness to `shell_icon_state_ui`'s state slot (0 = shell live, 1 = empty, 2 = full).
pub(crate) fn recycle_icon_state(recycle_full: Option<bool>) -> u8 {
    recycle_full.map_or(0, |full| if full { 2 } else { 1 })
}

fn apply_recycle_full(current: &mut Option<bool>, full: bool) -> bool {
    if *current == Some(full) {
        return false;
    }
    *current = Some(full);
    true
}

#[cfg(test)]
mod steady_device_tests {
    use super::steady_devices;
    use rf_win::shellfolder::ShellChild;

    fn dev(name: &str) -> ShellChild {
        ShellChild { name: name.into(), parsing: format!("::{{x}}\\{name}"), is_folder: true, fs_path: None, size: None, modified_ms: None, created_ms: None }
    }

    #[test]
    fn a_device_missing_from_a_look_or_two_stays_and_one_gone_for_good_leaves() {
        let mut misses = Default::default();
        let mut shown = steady_devices(&[], vec![dev("phone"), dev("receiver")], &mut misses, 3);
        assert_eq!(shown.len(), 2);
        // the receiver is not found twice: still shown
        for _ in 0..2 {
            shown = steady_devices(&shown, vec![dev("phone")], &mut misses, 3);
            assert_eq!(shown.len(), 2);
        }
        // found again: its count starts over
        shown = steady_devices(&shown, vec![dev("phone"), dev("receiver")], &mut misses, 3);
        for _ in 0..2 {
            shown = steady_devices(&shown, vec![dev("phone")], &mut misses, 3);
        }
        assert_eq!(shown.len(), 2);
        // the third look in a row without it: gone
        shown = steady_devices(&shown, vec![dev("phone")], &mut misses, 3);
        assert_eq!(shown.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["phone"]);
    }

    #[test]
    fn recycle_icon_state_tracks_transitions_from_full_to_empty() {
        let mut full = None;
        assert_eq!(super::recycle_icon_state(full), 0);
        assert!(super::apply_recycle_full(&mut full, true));
        assert_eq!(super::recycle_icon_state(full), 2);
        assert!(!super::apply_recycle_full(&mut full, true));
        assert!(super::apply_recycle_full(&mut full, false));
        assert_eq!(super::recycle_icon_state(full), 1);
    }
}
