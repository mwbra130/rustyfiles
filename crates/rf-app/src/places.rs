//! Shared sidebar/home data: drives and pinned folders, loaded off the UI thread.

use std::path::PathBuf;

pub(crate) mod recent_filter;
use recent_filter::RecentFilter;

use rf_ui::IconName as L;
use gpui::*;
use rf_core::Location;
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
    // how many pins share each title, counted once: asking per pin made building the sidebar
    // quadratic in the pins, and the parent name was worked out for pins that never show it
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (title, _) in pins {
        *counts.entry(title).or_default() += 1;
    }
    pins.iter()
        .map(|(title, path)| {
            let shared = counts.get(title.as_str()).is_some_and(|n| *n > 1);
            let parent = shared.then(|| path.parent()).flatten().and_then(|p| rf_core::history::address_name(p).or_else(|| Some(p.file_name()?.to_string_lossy().into_owned())));
            match parent {
                Some(parent) => format!("{title} ({parent})"),
                None => title.clone(),
            }
        })
        .collect()
}

/// The name a pinned folder is shown with. A pin named after its folder keeps that name as it is (issue 2934: a folder
/// named Test was shown with the Chinese word for test because the name went through the interface translation). Only a
/// built in folder title is translated. A folder with a name of its own in desktop.ini shows that name. The name the user gave the
/// pin (`names`: `Settings::pinned_names`, issue 3382) comes before all of them, as it was typed.
pub fn pin_title(pin: &Pinned, names: &[(PathBuf, String)]) -> String {
    if let Some((_, name)) = names.iter().find(|(p, _)| *p == pin.path) {
        name.clone()
    } else if pin.title == rf_core::history::pin_name(&pin.path) {
        rf_win::localized::label_if_known(&pin.path).map_or_else(|| pin.title.clone(), |l| l.to_string())
    } else {
        crate::i18n::td(&pin.title)
    }
}

/// The name a folder of a sidebar group is shown with: the one the user gave it (`Settings::pinned_names`), else its own.
/// Only pins read that list, so a folder that stood in a group and was not pinned could not be given a name (issue 4628).
pub fn group_folder_title(path: &std::path::Path, names: &[(PathBuf, String)]) -> String {
    names.iter().find(|(p, _)| p == path).map_or_else(|| rf_core::history::pin_name(path), |(_, name)| name.clone())
}

#[cfg(test)]
mod pin_label_tests {
    use std::path::Path;

    /// Network folders' addresses read as names, and the server's without the user or a password (issue 6358).
    #[test]
    fn two_network_pins_of_one_name_get_their_parent() {
        let shares = [("2026".to_string(), Path::new("smb://nas/docs/Relat%C3%B3rios/2026")), ("2026".to_string(), Path::new("smb://ana:secret@nas/2026"))];
        assert_eq!(super::pin_labels(&shares), ["2026 (Relatórios)", "2026 (nas)"]);
    }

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
        assert_eq!(super::pin_title(&pin, &[]), "Test");
    }

    #[test]
    fn a_group_folder_shows_the_name_the_user_gave_it() {
        let names = [(std::path::PathBuf::from(r"C:\work\a"), "Client".to_string())];
        assert_eq!(super::group_folder_title(Path::new(r"C:\work\a"), &names), "Client");
        assert_eq!(super::group_folder_title(Path::new(r"C:\work\b"), &names), "b");
    }

    #[test]
    fn a_pin_shows_the_name_the_user_gave_it() {
        let at = |p: &str| std::path::PathBuf::from(p);
        let pin = super::Pinned { title: "2026-Q4".to_string(), path: at(r"C:\work\2026-Q4"), icon: super::L::Folder, shell_icon: None };
        let names = super::with_pin_name(&[], &pin.path, "  Reports ");
        assert_eq!(super::pin_title(&pin, &names), "Reports");
        // another one takes its place, an empty one gives the folder's own back
        let names = super::with_pin_name(&names, &pin.path, "Accounts");
        assert_eq!(names, [(pin.path.clone(), "Accounts".to_string())]);
        assert!(super::with_pin_name(&names, &pin.path, " ").is_empty());
        // it follows the folder, and goes with it
        assert_eq!(super::pin_names_after(&names, &at(r"C:\work"), Some(&at(r"D:\old"))).unwrap(), [(at(r"D:\old\2026-Q4"), "Accounts".to_string())]);
        assert_eq!(super::pin_names_after(&names, &pin.path, None).unwrap(), []);
        assert!(super::pin_names_after(&names, &at(r"C:\other"), None).is_none(), "nothing to save");
    }

    #[test]
    fn a_localized_pin_can_be_renamed_to_its_folder_name() {
        // On Polish Windows, Downloads shows as "Pobrane" while its folder name on disk is "Downloads" (issue 6140).
        // Typing "Downloads" must be kept as a custom name instead of being cleared against the on-disk name.
        let at = |p: &str| std::path::PathBuf::from(p);
        let path = at(r"C:\Users\u\Downloads");
        let kept = super::typed_pin_name("Downloads", "Pobrane");
        let names = super::with_pin_name(&[], &path, kept);
        assert_eq!(names, [(path.clone(), "Downloads".to_string())]);
        // Typing the shown localized name again clears the custom name so it keeps following Windows' label.
        assert_eq!(super::typed_pin_name("  Pobrane  ", "Pobrane"), "");
        assert!(super::with_pin_name(&names, &path, super::typed_pin_name("Pobrane", "Pobrane")).is_empty());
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

/// Whether a drive's row gets the sidebar's eject/unmount button. Windows shows it on removable, optical and USB drives.
/// Linux also shows it on mounted internal partitions, since udisks2 mounts those when they are opened; never on the root
/// file system or on network mounts.
fn can_eject(d: &Drive, mounted: bool) -> bool {
    ejectable(d, mounted, cfg!(target_os = "linux"))
}

fn ejectable(d: &Drive, mounted: bool, linux: bool) -> bool {
    if linux {
        d.kind != DriveKind::Network && d.root != std::path::Path::new("/") && (mounted || matches!(d.kind, DriveKind::Removable | DriveKind::Optical) || d.external)
    } else {
        matches!(d.kind, DriveKind::Removable | DriveKind::Optical) || d.external
    }
}

/// The letter of the drive whose root is `path`, when its row has an eject/unmount button, and for its menu.
pub fn eject_letter(drives: &[Drive], path: &std::path::Path) -> Option<char> {
    let d = drives.iter().find(|d| d.root == path)?;
    // (from the list itself, not from the disk: the sidebar asks this on every frame)
    can_eject(d, !d.no_media).then_some(d.letter)
}

/// A drive as one line with its letter first, "C:  System" (or by its kind when it has no label: "E:  USB Sürücü"): the drive list of
/// Alt+F1 and the single column of drives on Home.
pub fn drive_name_letter_first(d: &Drive) -> String {
    let name = if d.label.trim().is_empty() {
        match d.kind {
            DriveKind::Removable => crate::t!("USB Sürücü"),
            DriveKind::Network => crate::t!("Ağ Sürücüsü"),
            DriveKind::Optical => crate::t!("DVD Sürücü"),
            _ => crate::t!("Yerel Disk"),
        }
        .to_string()
    } else {
        d.label.trim().to_string()
    };
    format!("{}:  {name}", d.letter.to_ascii_uppercase())
}

/// The drives in the order of their letters, A to Z (a stable sort: drives of one letter keep their order). Pure.
pub fn sorted_by_letter(drives: &[Drive]) -> Vec<&Drive> {
    let mut v: Vec<&Drive> = drives.iter().collect();
    v.sort_by_key(|d| d.letter.to_ascii_uppercase());
    v
}

/// The user's order of the sidebar's drives (issue 2779) with every drive of `roots` in it. What is in `saved` stays where it is, the
/// drives that are away now too, so a USB stick comes back to its place. A drive that is not in it yet goes where the fewest drives
/// stand on the wrong side of it by letter (`roots` is in that order), the last such place: with nothing moved, its usual one. Pure.
fn whole_drive_order(saved: &[PathBuf], roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = Vec::new();
    for root in saved {
        if !all.contains(root) {
            all.push(root.clone());
        }
    }
    for (rank, root) in roots.iter().enumerate() {
        if all.contains(root) {
            continue;
        }
        let ranks: Vec<Option<usize>> = all.iter().map(|p| roots.iter().position(|r| r == p)).collect();
        let wrong = |at: usize| ranks.iter().enumerate().filter(|(i, r)| r.is_some_and(|r| (*i < at) != (r < rank))).count();
        let at = (0..=all.len()).rev().min_by_key(|at| wrong(*at)).unwrap_or(0);
        all.insert(at, root.clone());
    }
    all
}

/// The drives as the sidebar lists them: in the user's order, by letter while there is none (issue 2779). Pure.
pub fn in_drive_order(saved: &[PathBuf], mut drives: Vec<Drive>) -> Vec<Drive> {
    if !saved.is_empty() {
        let roots: Vec<PathBuf> = drives.iter().map(|d| d.root.clone()).collect();
        let all = whole_drive_order(saved, &roots);
        drives.sort_by_key(|d| all.iter().position(|p| *p == d.root));
    }
    drives
}

/// The order to keep once the drive `from` was dropped on `to`: after it when moved down, before it when moved up, as with the pinned
/// folders. By root, not by index: a drive can come or go during the drag. None when nothing changes. Pure.
pub fn moved_drive_order(saved: &[PathBuf], roots: &[PathBuf], from: &std::path::Path, to: &std::path::Path) -> Option<Vec<PathBuf>> {
    let mut all = whole_drive_order(saved, roots);
    let from = all.iter().position(|p| p == from)?;
    let to = all.iter().position(|p| p == to)?;
    if from == to {
        return None;
    }
    let root = all.remove(from);
    all.insert(to, root);
    Some(all)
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
    /// Linux: an execute bit is set (issue 4512), read with the size from the same metadata.
    pub executable: bool,
}

/// Whether a file's metadata has an execute bit (issue 4512); Windows has no such bit.
#[cfg(target_os = "linux")]
fn meta_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    rf_win::security::is_executable(meta.permissions().mode())
}

#[cfg(not(target_os = "linux"))]
fn meta_executable(_meta: &std::fs::Metadata) -> bool {
    false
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

fn recent_filter(s: &crate::settings::Settings) -> RecentFilter {
    RecentFilter::new(s.recent_filter_enabled, &s.recent_excluded_exts, &s.recent_paused_exts)
}

/// The recent list of Home: Windows' own recent items, the files that came into Downloads lately, and what rustyfiles copied onto this
/// PC (issue 421: "show also files you've recently downloaded or copied to the PC, like many Android file managers do"), newest first.
fn load_recent(limit: usize, filter: &RecentFilter) -> Vec<Recent> {
    let mut all = windows_recent(limit, filter);
    #[cfg(target_os = "linux")]
    all.extend(desktop_recent(limit, filter));
    if RECENT_ARRIVALS.load(std::sync::atomic::Ordering::Relaxed) {
        all.extend(recent_downloads(limit, filter));
        all.extend(arrivals().into_iter().filter(|r| !filter.excludes(&r.target, r.is_dir)));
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
fn recent_downloads(limit: usize, filter: &RecentFilter) -> Vec<Recent> {
    let Some(dir) = rf_win::known::KnownFolder::Downloads.path() else { return Vec::new() };
    if !recent_probe_allowed(&dir) {
        return Vec::new();
    }
    let since = ms_of(std::time::SystemTime::now()) - ARRIVAL_DAYS * 86_400_000;
    newest_downloads(arrived_in(&dir, since), limit, filter)
}

// Filter before truncating so a burst of lock files cannot push ordinary downloads off Home (issue 5488).
fn newest_downloads(mut out: Vec<Recent>, limit: usize, filter: &RecentFilter) -> Vec<Recent> {
    out.retain(|r| !filter.excludes(&r.target, r.is_dir));
    out.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
    out.truncate(limit);
    out
}

/// How many entries of one folder are looked at, at most (a Downloads folder of thousands of files must not slow Home down).
const DOWNLOADS_LOOKED_AT: usize = 2000;
/// How many entries the folders one level down may hold between them before Home stops looking:
/// one shared budget, where each folder once had a cap of its own and two thousand changed
/// folders could ask about four million files between them.
const DOWNLOADS_FOLDER_BUDGET: usize = 20_000;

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
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            // (a link or a junction is not followed: it can lead anywhere)
            if !kind.is_symlink() && e.metadata().is_ok_and(|m| m.modified().is_ok_and(|t| ms_of(t) >= since)) {
                folders.push(e.path());
            }
            continue;
        }
        // a download still being written is turned away by its name, before its metadata is asked for
        if still_downloading(&e.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if let Some(r) = arrived_file(&e, &meta, since) {
            out.push(r);
        }
    }
    // one budget for all the folders together: the cap is there so a big Downloads folder does
    // not slow Home down, and a cap per folder let two thousand changed folders ask about
    // four million files between them
    let mut looked_at = 0;
    for folder in folders {
        if looked_at >= DOWNLOADS_FOLDER_BUDGET {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&folder) else { continue };
        for e in rd.flatten().take(DOWNLOADS_FOLDER_BUDGET - looked_at) {
            looked_at += 1;
            if still_downloading(&e.file_name().to_string_lossy()) {
                continue;
            }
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
    if still_downloading(&name) || name.eq_ignore_ascii_case("desktop.ini") {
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
        executable: meta_executable(meta),
    })
}

/// Whether `name` is a download still being written: the browser gives it its real name when it is complete.
fn still_downloading(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "crdownload" | "part" | "tmp" | "partial" | "download")
}

/// Whether what changed in Downloads can change the recent list. A download being written reports a change at every write, and a big
/// one would have the list read again every few seconds for as long as it takes, although it is not listed before it is complete. Pure.
fn downloads_changed(ch: &rf_win::watch::Changes) -> bool {
    ch.rescan || ch.names.iter().any(|n| !still_downloading(n))
}

#[cfg(test)]
mod arrived_tests {
    #[test]
    fn a_download_being_written_does_not_read_the_list_again_and_a_complete_one_does() {
        let changed = |names: &[&str], rescan| super::downloads_changed(&rf_win::watch::Changes { names: names.iter().map(|n| n.to_string()).collect(), rescan });
        assert!(!changed(&["Unconfirmed 1234.crdownload", "b.pdf.PART"], false));
        assert!(changed(&["a.pdf.crdownload", "a.pdf"], false), "it got its real name");
        assert!(changed(&["Telegram Desktop"], false), "a folder inside Downloads");
        assert!(changed(&[], true), "the names could not be told");
    }

    #[test]
    fn a_file_that_is_still_coming_is_looked_for_less_and_less_often() {
        assert_eq!([0, 1, 2, 4, 5, 90].map(|n| super::next_look(n).as_secs()), [3, 6, 12, 48, 60, 60]);
    }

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
        noted_arrivals(list, items, now);
        serde_json::to_string(list).ok()
    });
    if let (Some(t), Some(p)) = (text, arrivals_file()) {
        let _ = std::fs::write(p, t);
    }
}

/// [`note_arrivals`] on the list itself. Only the first [`ARRIVALS_KEPT`] incoming items can still be there after the
/// cut: they all get the same time and the sort is stable, so the ones after them sort behind them. The kept items are
/// still checked against every incoming item, as one that landed again is noted at its new time even when that copy of
/// it falls past the cut. Pure.
fn noted_arrivals(list: &mut Vec<(PathBuf, i64)>, items: &[PathBuf], now: i64) {
    let incoming: std::collections::HashSet<&PathBuf> = items.iter().collect();
    list.retain(|(p, _)| !incoming.contains(p));
    // (a loaded list that is longer than the cut, or out of order, is put right the same way as before)
    list.sort_by(|a, b| b.1.cmp(&a.1));
    list.truncate(ARRIVALS_KEPT);
    list.extend(items.iter().take(ARRIVALS_KEPT).map(|p| (p.clone(), now)));
    list.sort_by(|a, b| b.1.cmp(&a.1));
    list.truncate(ARRIVALS_KEPT);
}

/// The downloads and noted arrivals at or under `sources`, each with the time Home's recent list gives it: what a move of them has to
/// carry along (asked before the move, while they are still there).
pub fn arrivals_under(sources: &[PathBuf]) -> Vec<(PathBuf, i64)> {
    let since = ms_of(std::time::SystemTime::now()) - ARRIVAL_DAYS * 86_400_000;
    let mut known: Vec<(PathBuf, i64)> = with_arrivals(|l| l.iter().filter(|(_, at)| *at >= since).cloned().collect());
    // (Downloads is read only when something leaves it)
    if let Some(dir) = rf_win::known::KnownFolder::Downloads.path()
        && recent_probe_allowed(&dir)
        && sources.iter().any(|s| s.starts_with(&dir))
    {
        known.extend(arrived_in(&dir, since).into_iter().map(|r| (r.target, r.used_ms)));
    }
    known.retain(|(p, _)| sources.iter().any(|s| p.starts_with(s)));
    known
}

/// Home's recent list follows a move: what was in it (`recent`, from [`arrivals_under`]) is noted where it went (`moves`, from and to).
pub fn follow_moves(recent: &[(PathBuf, i64)], moves: &[(PathBuf, PathBuf)]) {
    if recent.is_empty() || moves.is_empty() {
        return;
    }
    let text = with_arrivals(|list| {
        moved_arrivals(list, recent, moves);
        serde_json::to_string(list).ok()
    });
    if let (Some(t), Some(p)) = (text, arrivals_file()) {
        let _ = std::fs::write(p, t);
    }
}

/// [`follow_moves`] on the list itself. An item keeps its time: moving a download of last week does not make it the newest. Pure.
fn moved_arrivals(list: &mut Vec<(PathBuf, i64)>, recent: &[(PathBuf, i64)], moves: &[(PathBuf, PathBuf)]) {
    for (from, to) in moves {
        // (in both lists, a download copied from elsewhere: the newest time, as the recent list shows it)
        let Some(at) = recent.iter().filter(|(p, _)| p == from).map(|(_, at)| *at).max() else { continue };
        list.retain(|(p, _)| p != from && p != to);
        list.push((to.clone(), at));
    }
    list.sort_by(|a, b| b.1.cmp(&a.1));
    list.truncate(ARRIVALS_KEPT);
}

#[cfg(test)]
mod moved_arrivals_tests {
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn a_moved_download_is_noted_at_its_new_place_with_its_own_time() {
        let mut list = vec![(p("C:/pics/newer.png"), 30)];
        super::moved_arrivals(&mut list, &[(p("C:/dl/a.pdf"), 10)], &[(p("C:/dl/a.pdf"), p("C:/work/a.pdf"))]);
        assert_eq!(list, [(p("C:/pics/newer.png"), 30), (p("C:/work/a.pdf"), 10)]);
    }

    #[test]
    fn moved_on_again_it_is_listed_once() {
        let mut list = vec![(p("C:/work/a.pdf"), 10)];
        let recent = list.clone();
        super::moved_arrivals(&mut list, &recent, &[(p("C:/work/a.pdf"), p("C:/done/a.pdf"))]);
        assert_eq!(list, [(p("C:/done/a.pdf"), 10)]);
    }

    #[test]
    fn a_big_copy_notes_only_what_home_can_show() {
        // same-time kept items first, then the new items in copy order; a kept item that landed
        // again past the cut is still dropped from its old place
        let mut list = vec![(p("C:/copy/late.txt"), 30), (p("C:/kept/same.txt"), 30), (p("C:/kept/old.txt"), 10)];
        let items: Vec<PathBuf> = (0..100).map(|i| p(&format!("C:/copy/{i}.txt"))).chain([p("C:/copy/late.txt")]).collect();
        super::noted_arrivals(&mut list, &items, 30);
        assert_eq!(list.len(), super::ARRIVALS_KEPT);
        assert_eq!(list[0], (p("C:/kept/same.txt"), 30));
        assert_eq!(list[1], (p("C:/copy/0.txt"), 30));
        assert!(!list.iter().any(|(path, _)| path == &p("C:/copy/late.txt")));
        // an over-long loaded list is cut the same way, newest first
        let mut list: Vec<(PathBuf, i64)> = (0..100).map(|i| (p(&format!("C:/old/{i}.txt")), i)).collect();
        super::noted_arrivals(&mut list, &[p("C:/copy/new.txt")], 1000);
        assert_eq!(list.len(), super::ARRIVALS_KEPT);
        assert_eq!(list[0], (p("C:/copy/new.txt"), 1000));
        assert_eq!(list[1], (p("C:/old/99.txt"), 99));
    }

    #[test]
    fn an_old_file_moved_along_with_a_download_is_not_noted() {
        let mut list = Vec::new();
        let moves = [(p("C:/dl/a.pdf"), p("C:/work/a.pdf")), (p("C:/dl/old.pdf"), p("C:/work/old.pdf"))];
        super::moved_arrivals(&mut list, &[(p("C:/dl/a.pdf"), 10)], &moves);
        assert_eq!(list, [(p("C:/work/a.pdf"), 10)]);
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
                executable: meta_executable(&meta),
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

/// Whether the last reading met a new shortcut whose file is not there yet: a Save dialog notes the file before the program has written
/// it (a download, an export), and nothing in the Recent folder changes when the file comes. [`Places::watch_recent`] looks again then.
static RECENT_AWAITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long after its shortcut a file is still looked for.
const AWAITED_FOR: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// The pause before Home's list is read again for a file that is not there yet: 3 s, twice as long each time, a minute at most.
fn next_look(tries: u32) -> std::time::Duration {
    std::time::Duration::from_secs((3u64 << tries.min(5)).min(60))
}

/// Windows' own "recent items" (%APPDATA%\Microsoft\Windows\Recent\*.lnk), newest first.
fn windows_recent(limit: usize, filter: &RecentFilter) -> Vec<Recent> {
    let Some(dir) = dirs::data_dir().map(|d| d.join("Microsoft").join("Windows").join("Recent")) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    // only the newest few are kept, however many shortcuts the folder holds: a bounded
    // heap of the newest `limit * 3`, ties keeping the order the folder was read in,
    // which is the order the old stable sort and truncate kept
    let keep = limit * 3;
    let mut newest: std::collections::BinaryHeap<std::cmp::Reverse<(std::time::SystemTime, std::cmp::Reverse<usize>, PathBuf)>> =
        std::collections::BinaryHeap::new();
    for (at, e) in rd.filter_map(|e| e.ok()).enumerate() {
        if !std::path::Path::new(&e.file_name()).extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        let Some(t) = e.metadata().ok().and_then(|m| m.modified().ok()) else { continue };
        if keep == 0 {
            continue;
        }
        if newest.len() < keep {
            newest.push(std::cmp::Reverse((t, std::cmp::Reverse(at), e.path())));
        } else if newest.peek().is_some_and(|worst| t > worst.0.0) {
            newest.pop();
            newest.push(std::cmp::Reverse((t, std::cmp::Reverse(at), e.path())));
        }
    }
    let mut kept: Vec<(std::time::SystemTime, usize, PathBuf)> = newest.into_iter().map(|r| (r.0.0, r.0.1.0, r.0.2)).collect();
    kept.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let links: Vec<(std::time::SystemTime, PathBuf)> = kept.into_iter().map(|(t, _, p)| (t, p)).collect();
    let mut cache = LINK_TARGETS.lock().unwrap_or_else(|p| p.into_inner());
    // (only the links of this reading stay: the folder's old ones are gone)
    let kept_links: std::collections::HashSet<&PathBuf> = links.iter().map(|(_, l)| l).collect();
    cache.retain(|k, _| kept_links.contains(k));
    let mut out: Vec<Recent> = Vec::new();
    let mut awaited = false;
    for (t, link) in links {
        let Some(target) = cached_target(&mut cache, &link, t, |l| rf_win::shortcut::resolve(l).ok().map(|i| i.target)) else { continue };
        if target.as_os_str().is_empty() || !recent_probe_allowed(&target) || out.iter().any(|r| r.target == target) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&target) else {
            awaited |= t.elapsed().is_ok_and(|age| age < AWAITED_FOR);
            continue;
        };
        if filter.excludes(&target, meta.is_dir()) {
            continue;
        }
        out.push(Recent {
            // a drive's root has no file name (a terminal or a program opened on "D:\" puts it here): it is shown by its path, not
            // as an empty row (issue 623)
            name: target.file_name().map_or_else(|| target.display().to_string(), |n| n.to_string_lossy().into_owned()),
            target,
            used_ms: t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
            is_dir: meta.is_dir(),
            size: (!meta.is_dir()).then(|| meta.len()),
            created_ms: meta.created().ok().map(ms_of),
            executable: meta_executable(&meta),
        });
        if out.len() >= limit {
            break;
        }
    }
    RECENT_AWAITED.store(awaited, std::sync::atomic::Ordering::Relaxed);
    out
}

/// Linux: the desktop's recent items (`recently-used.xbel`, written by the programs that open files), as Windows' Recent
/// folder is read above; only the places that still exist.
#[cfg(target_os = "linux")]
fn desktop_recent(limit: usize, filter: &RecentFilter) -> Vec<Recent> {
    let mut out = Vec::new();
    for (target, used_ms) in rf_win::recent::items(limit * 3) {
        if !recent_probe_allowed(&target) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&target) else { continue };
        if filter.excludes(&target, meta.is_dir()) {
            continue;
        }
        out.push(Recent {
            name: target.file_name().map_or_else(|| target.display().to_string(), |n| n.to_string_lossy().into_owned()),
            target,
            used_ms,
            is_dir: meta.is_dir(),
            size: (!meta.is_dir()).then(|| meta.len()),
            created_ms: meta.created().ok().map(ms_of),
            executable: meta_executable(&meta),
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
            .all(|(x, y)| x.target == y.target && x.used_ms == y.used_ms && x.is_dir == y.is_dir && x.size == y.size && x.created_ms == y.created_ms && x.executable == y.executable)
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

/// The folders of Dropbox's `info.json`, the private account's first: `{"personal": {"path": "C:\\Users\\me\\Dropbox", ...}, ...}`.
fn dropbox_folders(info: &str) -> Vec<PathBuf> {
    let Ok(info) = serde_json::from_str::<serde_json::Value>(info) else { return Vec::new() };
    ["personal", "business"].iter().filter_map(|account| info[account]["path"].as_str()).map(PathBuf::from).collect()
}

#[cfg(test)]
mod dropbox_tests {
    #[test]
    fn the_folders_of_both_accounts_are_read_with_any_letters() {
        let info = r#"{"business": {"path": "D:\\Dropbox (Acme)", "host": 2}, "personal":{"path":"C:\\Users\\Ka\u011fan\\Dropbox","host":1}}"#;
        assert_eq!(super::dropbox_folders(info), [std::path::PathBuf::from("C:\\Users\\Kağan\\Dropbox"), "D:\\Dropbox (Acme)".into()]);
        assert_eq!(super::dropbox_folders(r#"{"personal": {"path": "/home/me/Dropbox"}}"#), [std::path::PathBuf::from("/home/me/Dropbox")]);
        assert!(super::dropbox_folders("{").is_empty() && super::dropbox_folders("{}").is_empty());
    }

    #[test]
    fn a_folder_called_box_is_the_clouds_only_where_box_is_installed() {
        let top = std::env::temp_dir().join(format!("rf-box-{}", std::process::id()));
        let (home, local) = (top.join("home"), top.join("local"));
        std::fs::create_dir_all(home.join("Box")).unwrap();
        assert_eq!(super::box_folder(&home, &local), None, "a folder of the user's own");
        std::fs::create_dir_all(local.join("Box").join("Box")).unwrap();
        assert_eq!(super::box_folder(&home, &local), Some(home.join("Box")));
        std::fs::remove_dir(home.join("Box")).unwrap();
        assert_eq!(super::box_folder(&home, &local), None, "its folder is not there");
        let _ = std::fs::remove_dir_all(&top);
    }
}

/// Box Drive's folder in the user's folder (issue 7578: its app does not always register it with Windows as a sync root). "Box" is also
/// an everyday name for a folder, so it counts only next to the app's own data folder.
fn box_folder(home: &std::path::Path, local: &std::path::Path) -> Option<PathBuf> {
    local.join("Box").join("Box").is_dir().then(|| home.join("Box")).filter(|p| p.is_dir())
}

/// Cloud folders (OneDrive, Dropbox, iCloud, Box, Google Drive) and WSL distributions.
pub(crate) fn load_cloud_and_wsl() -> Vec<Pinned> {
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
        if cfg!(windows)
            && let Some(path) = dirs::data_local_dir().and_then(|local| box_folder(&home, &local))
        {
            add("Box".into(), path, L::Cloud, None);
        }
    }
    // Dropbox records its real location in info.json (in `~/.dropbox` on Linux and macOS)
    let info = if cfg!(windows) { dirs::data_local_dir().map(|d| d.join("Dropbox")) } else { dirs::home_dir().map(|d| d.join(".dropbox")) };
    if let Some(t) = info.and_then(|d| std::fs::read_to_string(d.join("info.json")).ok()) {
        for path in dropbox_folders(&t) {
            // (with a private and a work account the folders are "Dropbox (Personal)" and "Dropbox (Company)")
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| n.starts_with("Dropbox"));
            add(name.unwrap_or_else(|| "Dropbox".into()), path, L::Cloud, None);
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
    /// The watch on Downloads (see `watch_recent`).
    _downloads_watch: Option<rf_win::watch::DirWatch>,
    /// Asks `watch_recent` for another reading (see `read_recent_again`).
    recent_again: Option<futures::channel::mpsc::UnboundedSender<()>>,
    /// The cloud / WSL entries have been read (the other half of `extras_loaded`).
    cloud_done: bool,
    /// The first reading of the recent items (see `first_recent`): waiting its moment, or reading.
    _first_recent: Option<Task<()>>,
    /// The first reading has been asked for now (Home is shown), not for later.
    first_recent_now: bool,
}

impl Places {
    /// The place a search with this `root` was started from ([`Location::searched`]), a library under the name the shell has for it.
    pub fn searched(&self, root: PathBuf) -> Location {
        match Location::searched(root) {
            Location::Library { file, name } => {
                let name = self.libraries.iter().find(|l| l.file == file).map_or(name, |l| l.name.clone());
                Location::Library { file, name }
            }
            other => other,
        }
    }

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
                _downloads_watch: None,
                recent_again: None,
                cloud_done: false,
                _first_recent: None,
                first_recent_now: false,
            };
        this.refresh(cx);
        this.refresh_recycle_icon(cx);
        this.watch_recent(cx);
        // the drives the user hides (Settings > Files and folders, a drive's own menu) leave and come back at once
        let mut hidden = rf_win::drives::hidden();
        // and the pins, when they change anywhere (a pinned folder deleted or renamed: `pins_follow`)
        let mut pins = cx.global::<crate::settings::Settings>().pinned.clone();
        let mut recycle_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let mut show_libraries = cx.global::<crate::settings::Settings>().show_libraries;
        // (a pinned hidden folder leaves and comes back with "Show hidden items": issue 5075)
        let mut show_hidden = cx.global::<crate::settings::Settings>().show_hidden;
        let mut show_system = cx.global::<crate::settings::Settings>().show_system_files;
        let mut filter = recent_filter(cx.global::<crate::settings::Settings>());
        cx.observe_global::<crate::settings::Settings>(move |p, cx| {
            let now = rf_win::drives::hidden();
            let settings = cx.global::<crate::settings::Settings>();
            let now_pins = settings.pinned.clone();
            let now_libraries = settings.show_libraries;
            let now_recycle_theme = settings.windows_file_explorer_theme;
            let now_hidden = settings.show_hidden;
            let now_system = settings.show_system_files;
            let next_filter = recent_filter(settings);
            if next_filter != filter {
                filter = next_filter;
                p.first_recent(None, cx);
            }
            if recycle_theme && !now_recycle_theme {
                p.set_recycle_icon_hovered(false, cx);
            }
            recycle_theme = now_recycle_theme;
            if now != hidden || now_pins != pins || now_libraries != show_libraries || now_hidden != show_hidden || now_system != show_system {
                hidden = now;
                pins = now_pins;
                show_libraries = now_libraries;
                show_hidden = now_hidden;
                show_system = now_system;
                p.refresh(cx);
            }
        })
        .detach();
        // Notice drives appearing/disappearing (USB, network mappings) without any shell hooks.
        cx.spawn(async move |this, cx| {
            let mut mask = rf_win::drives::drive_mask();
            loop {
                // (every second while the user looks at a window of ours: at every three, a USB stick came and went up to 3 s late,
                // Discord, 2026-12-26; the look itself is one cheap call)
                let wait = if rf_win::window::app_in_front() { 1 } else { 3 };
                cx.background_executor().timer(std::time::Duration::from_secs(wait)).await;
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
            // (one on the cable that was missing is looked for again at once: it has most likely been unplugged)
            let wait = if misses.keys().any(|name| on_cable(name)) { 1 } else { 5 };
            cx.background_executor().timer(std::time::Duration::from_secs(wait)).await;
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
        self.recent_again = Some(tx.clone());
        // Downloads too: what arrives there is in the list, but writes nothing in Windows' Recent folder, so Home left open did not show it
        if let Some(downloads) = rf_win::known::KnownFolder::Downloads.path().filter(|d| recent_probe_allowed(d)) {
            let tx = tx.clone();
            match rf_win::watch::watch_dir_changes(&downloads, std::time::Duration::from_millis(1500), move |ch| {
                if RECENT_ARRIVALS.load(std::sync::atomic::Ordering::Relaxed) && downloads_changed(&ch) {
                    let _ = tx.unbounded_send(());
                }
            }) {
                Ok(w) => self._downloads_watch = Some(w),
                Err(e) => log::warn!("recent items: Downloads cannot be watched: {e:#}"),
            }
        }
        // (a file opened in a program writes its shortcut in two or three steps: one reading after them)
        match rf_win::watch::watch_dir(&dir, std::time::Duration::from_millis(1500), move || {
            let _ = tx.unbounded_send(());
        }) {
            Ok(w) => self._recent_watch = Some(w),
            Err(e) => log::warn!("recent items: the folder cannot be watched: {e:#}"),
        }
        self._recent_task = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            let mut tries = 0u32;
            loop {
                if RECENT_AWAITED.load(std::sync::atomic::Ordering::Relaxed) {
                    let pause = cx.background_executor().timer(next_look(tries));
                    match futures::future::select(rx.next(), std::pin::pin!(pause)).await {
                        futures::future::Either::Left((None, _)) => break,
                        futures::future::Either::Left(_) => tries = 0,
                        futures::future::Either::Right(_) => tries += 1,
                    }
                } else {
                    tries = 0;
                    if rx.next().await.is_none() {
                        break;
                    }
                }
                // (several changes that came during the last reading are one more reading, not one each)
                while rx.try_recv().is_ok() {}
                let began = std::time::Instant::now();
                // "Remove from recent items" (issue 2360): read the removals here, on the UI thread, before the background read
                let (removed, filter) = cx.try_read_global::<crate::settings::Settings, _>(|s, _| (s.recent_removed.clone(), recent_filter(s))).unwrap_or_default();
                let read = cx.background_spawn(async move {
                    let recent = recent_without(load_recent(RECENT_SHOWN, &filter), &removed);
                    rf_win::localized::warm(recent.iter().filter(|r| r.is_dir).flat_map(|r| crate::nav_touch::label_paths(&r.target)));
                    (recent, rf_win::dock::startrecent::recent_tracking_on())
                });
                let (recent, tracking) = read.await;
                let alive = this.update(cx, |p, cx| {
                    // A more recent read with a changed extension filter may already have finished.
                    if p.recent_read.is_some_and(|at| at > began) {
                        return;
                    }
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

    /// The recent items are read again now: what rustyfiles copied or moved changed them, which no watched folder tells.
    pub fn read_recent_again(&self) {
        if let Some(tx) = &self.recent_again {
            let _ = tx.unbounded_send(());
        }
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
            let (removed, filter) = cx.try_read_global::<crate::settings::Settings, _>(|s, _| (s.recent_removed.clone(), recent_filter(s))).unwrap_or_default();
            let (recent, tracking) = cx
                .background_spawn(async move {
                    let recent = recent_without(load_recent(RECENT_SHOWN, &filter), &removed);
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

    pub fn forget_recent(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        if prune_recent_paths(&mut self.recent, gone) {
            cx.notify();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let user_pins = cx.try_global::<crate::settings::Settings>().and_then(|s| s.pinned.clone());
        // (the libraries are listed in the sidebar only when the setting is on; reading them costs 30 to 50 ms of CPU at a start, and a
        // library that is opened some other way is read by its own listing: `Msg::LibrarySave`)
        let want_libraries = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.show_libraries);
        let (show_hidden, show_system) = cx
            .try_global::<crate::settings::Settings>()
            .map_or((false, false), |s| (s.show_hidden, s.show_system_files));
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
            // (a user folder moved in Windows takes its pin along: once the pins had been changed they were plain paths, and
            // Downloads stayed pinned at C:\Users\name\Downloads, issue 6235)
            let moved = match &user_pins {
                Some(pins) => moved_known(pins, &known, &rf_win::known::default_places(), |p| p.is_dir()),
                None => Vec::new(),
            };
            // (SHGetKnownFolderPath: a folder moved to another drive or into a sync folder is found where it is now)
            let user_folders: Vec<(KnownFolder, Pinned)> =
                known.iter().map(|(k, path)| (*k, Pinned { title: k.title().to_string(), path: path.clone(), icon: known_icon(*k), shell_icon: None })).collect();
            let home = KnownFolder::Profile.path();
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
                            // (the user's own folder, C:\Users\name: issue 8748)
                            icon: if home.as_ref() == Some(&path) { L::User } else { L::Folder },
                            path,
                            shell_icon: None,
                        },
                    })
                    .collect(),
            };
            // A pinned folder with the Hidden attribute is not listed while hidden items are off, as in
            // Explorer's Quick access; the pin itself stays in the settings and returns in its place
            // when they are shown again (issue 5075). The attribute is read here, off the UI thread.
            // (a drive's root reports itself Hidden and System, and Explorer lists it all the same: a pinned C:\ was gone in 1.3.4,
            // Discord 2026-12-25)
            let pinned: Vec<Pinned> =
                pinned.into_iter().filter(|p| p.path.parent().is_none() || pin_shown(path_attrs(&p.path), show_hidden, show_system)).collect();
            // (less the drives the user hides and the ones Explorer hides)
            let drives = rf_win::drives::visible_drives();
            let libraries = if want_libraries { rf_win::libraries::list() } else { Vec::new() };
            let network = rf_win::network::network_shortcuts();
            log::debug!("places: pins, drives, libraries and network read in {} ms", t.elapsed().as_millis());
            (pinned, user_folders, drives, libraries, network, moved)
        });
        let began = std::time::Instant::now();
        // The first reading of the recent items waits (see `first_recent`): only Home and the jump list show them, and reading them
        // costs 60 to 100 ms of CPU in the first seconds of a start that opens a folder. The cloud entries go on now: the sidebar has them.
        let first = self.recent_read.is_none();
        if first && self._first_recent.is_none() {
            self.first_recent(Some(std::time::Duration::from_secs(3)), cx);
        }
        // "Remove from recent items" (issue 2360): read the removals here, on the UI thread, before the background read
        let (removed, filter) = cx.try_global::<crate::settings::Settings>().map(|s| (s.recent_removed.clone(), recent_filter(s))).unwrap_or_default();
        let extras = cx.background_spawn(async move {
            let recent = if first {
                None
            } else {
                let recent = recent_without(load_recent(RECENT_SHOWN, &filter), &removed);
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
            let (pinned, user_folders, mut drives, libraries, network, moved) = work.await;
            // (the pins change, and the watch on them reads the places again)
            if !moved.is_empty() {
                let _ = cx.update(|cx| {
                    for (from, to) in moved {
                        log::info!("places: a user folder was moved in Windows; its pin follows");
                        pins_follow(cx, &from, Some(&to));
                    }
                });
            }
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
                        crate::workspace::drive_gone(letter, cx);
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
    let mut after = Vec::with_capacity(pins.len());
    for p in pins {
        match (p.strip_prefix(from), to) {
            (Ok(_), None) => {}
            (Ok(rest), Some(to)) => {
                let new = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
                // (a folder merged into one that is pinned too: one pin is enough)
                if !pins.iter().any(|q| *q == new && !touched(q)) {
                    after.push(new);
                }
            }
            (Err(_), _) => after.push(p.clone()),
        }
    }
    Some(after)
}

/// The custom name to save for a pin: typing its shown default name again (or blank) clears it so it goes on following the folder.
/// Compared against the shown default (`default_name`), not the on-disk folder name, so a localized system folder like "Pobrane"
/// can be renamed to "Downloads" (issue 6140).
pub fn typed_pin_name<'a>(typed: &'a str, default_name: &str) -> &'a str {
    let trimmed = typed.trim();
    if trimmed == default_name { "" } else { trimmed }
}

/// The names given to pins (`Settings::pinned_names`) with `path`'s now `name`: an empty one gives the folder's own name back.
pub fn with_pin_name(names: &[(PathBuf, String)], path: &std::path::Path, name: &str) -> Vec<(PathBuf, String)> {
    let mut next: Vec<_> = names.iter().filter(|(p, _)| p != path).cloned().collect();
    if !name.trim().is_empty() {
        next.push((path.to_path_buf(), name.trim().to_string()));
    }
    next
}

/// The names given to pins after `from` was deleted or moved, as [`pins_after`] does for the pins. `None` when none is touched.
fn pin_names_after(names: &[(PathBuf, String)], from: &std::path::Path, to: Option<&std::path::Path>) -> Option<Vec<(PathBuf, String)>> {
    names.iter().any(|(p, _)| p.starts_with(from)).then(|| {
        let now = |p: &PathBuf| pins_after(std::slice::from_ref(p), from, to).map_or_else(|| Some(p.clone()), |moved| moved.into_iter().next());
        names.iter().filter_map(|(p, name)| Some((now(p)?, name.clone()))).collect()
    })
}

/// Whether a pinned folder with these Windows attributes is listed: the same rule a folder listing
/// applies (`rf_core::Filter`), so a hidden pin follows "Show hidden items" and a hidden system pin
/// also follows "Show protected operating system files" (issue 5075). Pure.
fn pin_shown(attrs: u32, show_hidden: bool, show_system: bool) -> bool {
    let hidden = attrs & rf_core::entry::attrs::HIDDEN != 0;
    if hidden && !show_hidden {
        return false;
    }
    !(hidden && attrs & rf_core::entry::attrs::SYSTEM != 0 && !show_system)
}

/// The Windows attributes of a pinned folder (0 when they cannot be read, so the pin stays listed).
#[cfg(windows)]
fn path_attrs(path: &std::path::Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path).map_or(0, |m| m.file_attributes())
}

#[cfg(not(windows))]
fn path_attrs(_path: &std::path::Path) -> u32 {
    0
}

/// The pins that stand at a user folder's own first place while Windows has that folder elsewhere now, each with its new place
/// (issue 6235). Only where the old folder is gone: one that is still there may be pinned on purpose. Nor where the new place is
/// pinned already.
fn moved_known<K: PartialEq>(
    pins: &[PathBuf],
    now: &[(K, PathBuf)],
    first: &[(K, PathBuf)],
    there: impl Fn(&std::path::Path) -> bool,
) -> Vec<(PathBuf, PathBuf)> {
    let same = |a: &std::path::Path, b: &std::path::Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
    first
        .iter()
        .filter_map(|(k, old)| {
            let new = &now.iter().find(|(n, _)| n == k)?.1;
            let pin = pins.iter().find(|p| same(p, old))?;
            (!same(old, new) && !pins.iter().any(|p| same(p, new)) && !there(old) && there(new)).then(|| (pin.clone(), new.clone()))
        })
        .collect()
}

/// Applies [`pins_after`] to the user's own pin list (the default pins, when the user never changed them, are the known folders and
/// stay as they are).
///
/// What is remembered of the folder's look goes along too.
pub fn pins_follow(cx: &mut App, from: &std::path::Path, to: Option<&std::path::Path>) {
    if let Some(to) = to {
        let moved = [(from.to_path_buf(), to.to_path_buf())];
        crate::layouts::follow(cx, &moved);
        crate::bookmarks::follow(cx, &moved);
    }
    addresses_follow(cx, from, to);
    follow_path(cx, from, to);
    if let Some(to) = to {
        crate::organizer::follow(cx, &[(from.to_path_buf(), to.to_path_buf())]);
    }
}

/// [`pins_follow`] for a folder renamed in the sidebar, where `shown` are the pins that stand there.
///
/// WHY not a list of its own there: what was added to `pins_follow` later (the layout, the bookmarks, the rules) did not follow a
/// rename made in the sidebar.
pub fn shown_pins_follow(cx: &mut App, shown: Vec<PathBuf>, from: &std::path::Path, to: &std::path::Path) {
    if default_pin_goes(cx.global::<crate::settings::Settings>(), &shown, from) {
        crate::settings::update(cx, move |s| s.pinned = Some(shown));
    }
    pins_follow(cx, from, Some(to));
}

/// Whether a rename of `from` touches one of the default pins. They are in no setting, so they have to become the user's own list
/// before the renamed one can follow.
fn default_pin_goes(s: &crate::settings::Settings, shown: &[PathBuf], from: &std::path::Path) -> bool {
    s.pinned.is_none() && shown.iter().any(|p| p.starts_with(from))
}

/// What is pinned by an address follows a folder of a connected share, which is renamed or deleted by its path (issue 6358).
pub fn addresses_follow(cx: &mut App, from: &std::path::Path, to: Option<&std::path::Path>) {
    use crate::workspace::network_pin;
    let to = to.map(|to| network_pin::address(to).map_or_else(|| to.to_path_buf(), PathBuf::from));
    for at in network_pin::spellings(cx.global::<crate::settings::Settings>(), from) {
        follow_path(cx, &at, to.as_deref());
    }
}

/// A list of pinned folders in the settings: the project it belongs to (`None`: outside the projects) and its group there
/// (`None`: the pins themselves).
type PinList = (Option<String>, Option<String>);

/// Every list of pinned folders in the settings, those of the projects that are not open included.
fn pin_lists(s: &mut crate::settings::Settings) -> Vec<(PinList, &mut Vec<PathBuf>)> {
    let open = s.project_open.clone();
    let mut sets = vec![(open.clone(), s.pinned.as_mut(), &mut s.sidebar_groups)];
    if open.is_some() {
        sets.push((None, s.projects_outside_pinned.as_mut(), &mut s.projects_outside_groups));
    }
    // (what the open project had when it was opened is not looked at: its folders are in `pinned` now)
    sets.extend(s.projects.iter_mut().filter(|p| Some(&p.name) != open.as_ref()).map(|p| (Some(p.name.clone()), Some(&mut p.pinned), &mut p.groups)));
    let mut lists = Vec::new();
    for (project, pins, groups) in sets {
        lists.extend(pins.map(|pins| ((project.clone(), None), pins)));
        lists.extend(groups.iter_mut().map(|g| ((project.clone(), Some(g.name.clone())), &mut g.folders)));
    }
    lists
}

/// The pins on a deleted folder and inside it, with their places in their lists and the names given to them, and the Recycle Bin's
/// place among the pins before they went (`Settings::recycle_pin_position`).
struct DroppedPins {
    folder: PathBuf,
    pins: Vec<(PinList, usize, PathBuf)>,
    names: Vec<(PathBuf, String)>,
    bin_place: Option<usize>,
}

/// The pins that went with the folders deleted since the start, for an Undo of the delete (which is not kept longer either).
static DROPPED: parking_lot::Mutex<Vec<DroppedPins>> = parking_lot::Mutex::new(Vec::new());

/// The pins of `folders`, which are being deleted, leave the sidebar; [`pins_return`] brings them back.
pub fn pins_drop(cx: &mut App, folders: &[PathBuf]) {
    for folder in folders {
        let dropped = dropped_pins(&mut cx.global::<crate::settings::Settings>().clone(), folder);
        pins_follow(cx, folder, None);
        if let Some(dropped) = dropped {
            let mut all = DROPPED.lock();
            all.retain(|d| d.folder != *folder);
            all.push(dropped);
        }
    }
}

/// The folders among `items` that the shell did put back from the Recycle Bin, for [`pins_return`]. Asks the disk.
pub fn back_from_bin(items: &[rf_win::recycle::RecycleItem]) -> Vec<PathBuf> {
    let there = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok();
    items
        .iter()
        .filter(|it| it.is_dir && !there(std::path::Path::new(&it.parsing_path)))
        .map(|it| PathBuf::from(&it.original_location).join(&it.name))
        .filter(|folder| there(folder))
        .collect()
}

/// The pins of `folders`, whose delete was undone or which were restored from the Recycle Bin, come back to where they were.
pub fn pins_return(cx: &mut App, folders: &[PathBuf]) {
    let back: Vec<DroppedPins> = DROPPED.lock().extract_if(.., |d| folders.contains(&d.folder)).collect();
    if !back.is_empty() {
        crate::settings::update(cx, move |s| back.iter().rev().for_each(|d| put_back(s, d)));
    }
}

fn dropped_pins(s: &mut crate::settings::Settings, folder: &std::path::Path) -> Option<DroppedPins> {
    let names = s.pinned_names.iter().filter(|(p, _)| p.starts_with(folder)).cloned().collect();
    let bin_place = s.recycle_pin_position;
    let mut pins = Vec::new();
    for (list, folders) in pin_lists(s) {
        pins.extend(folders.iter().enumerate().filter(|(_, p)| p.starts_with(folder)).map(|(i, p)| (list.clone(), i, p.clone())));
    }
    (!pins.is_empty()).then(|| DroppedPins { folder: folder.to_path_buf(), pins, names, bin_place })
}

/// A list or a group that is gone meanwhile stays gone, and a folder pinned again meanwhile stays where it is.
fn put_back(s: &mut crate::settings::Settings, dropped: &DroppedPins) {
    let shown: PinList = (s.project_open.clone(), None);
    let mut bin_place = s.recycle_pin_position;
    for (list, folders) in pin_lists(s) {
        for (_, i, p) in dropped.pins.iter().filter(|(l, ..)| *l == list) {
            if !folders.contains(p) {
                let at = (*i).min(folders.len());
                folders.insert(at, p.clone());
                // (the bin's place counts the pins above it; one that comes back right where the bin stands goes to the side it was on)
                let was_above = dropped.bin_place.is_some_and(|bin| *i < bin);
                if list == shown && bin_place.is_some_and(|bin| at < bin || (at == bin && was_above)) {
                    bin_place = bin_place.map(|bin| bin + 1);
                }
            }
        }
    }
    s.recycle_pin_position = bin_place;
    for (p, name) in &dropped.names {
        if !s.pinned_names.iter().any(|(q, _)| q == p) {
            s.pinned_names.push((p.clone(), name.clone()));
        }
    }
}

fn follow_path(cx: &mut App, from: &std::path::Path, to: Option<&std::path::Path>) {
    let mut after = cx.global::<crate::settings::Settings>().clone();
    if follow_in(&mut after, from, to) {
        crate::settings::update(cx, move |s| *s = after);
    }
}

/// `change` made to the pinned folders with the Recycle Bin standing among them as one more row, and the bin's place afterwards.
/// The place (`Settings::recycle_pin_position`) is a number, how many of `pins` stand above the bin: without this the bin slid down
/// past a neighbour for each pin that left the list above it, whatever the reason it left for. `None` when `change` gives none.
pub fn pins_around_bin(
    pins: &[PathBuf], position: Option<usize>, change: impl FnOnce(&[PathBuf]) -> Option<Vec<PathBuf>>,
) -> Option<(Vec<PathBuf>, Option<usize>)> {
    // (a path no folder can have; without a place the bin is the last row and stays that)
    let bin = PathBuf::from("\0bin");
    let mut rows = pins.to_vec();
    if let Some(at) = position {
        rows.insert(at.min(pins.len()), bin.clone());
    }
    let mut after = change(&rows)?;
    let position = after.iter().position(|p| *p == bin);
    after.retain(|p| *p != bin);
    Some((after, position))
}

/// The folders the apps' Open / Save windows start in follow a renamed or moved one. Whether any did. After a delete they stay: the
/// window then takes the next folder it knows (`picker::start_folders`).
fn dialog_folders_follow(s: &mut crate::settings::Settings, from: &std::path::Path, to: &std::path::Path) -> bool {
    let mut changed = false;
    for folder in s.dialog_folders.values_mut().chain(s.dialog_last_folders.values_mut()) {
        if let Some([next]) = pins_after(&[PathBuf::from(&*folder)], from, Some(to)).as_deref() {
            *folder = next.display().to_string();
            changed = true;
        }
    }
    changed
}

/// Everything in the settings that follows a folder: the pins, their names, the sidebar's folder groups and the folders of the
/// projects that are not open; and when it was renamed or moved, the folders listed with the drives, their pictures, the folder
/// aliases, the background picture and the folders of the apps' Open / Save windows. Whether any did.
fn follow_in(s: &mut crate::settings::Settings, from: &std::path::Path, to: Option<&std::path::Path>) -> bool {
    let mut changed = crate::projects::follow(s, from, to);
    if let Some(to) = to {
        changed |= dialog_folders_follow(s, from, to);
    }
    if let Some(next) = crate::sidebar_groups::after_move(&s.sidebar_groups, from, to) {
        s.sidebar_groups = next;
        changed = true;
    }
    if let Some(next) = pin_names_after(&s.pinned_names, from, to) {
        s.pinned_names = next;
        changed = true;
    }
    let pins = s.pinned.as_ref().and_then(|list| pins_around_bin(list, s.recycle_pin_position, |rows| pins_after(rows, from, to)));
    if let Some((next, bin_place)) = pins {
        s.pinned = Some(next);
        s.recycle_pin_position = bin_place;
        changed = true;
    }
    // (a deleted folder keeps these: they were set by hand, and the folder may come back)
    if let Some(to) = to {
        if let Some(next) = pins_after(&s.drive_places, from, Some(to)) {
            s.drive_places = next;
            changed = true;
        }
        if let Some(next) = pin_names_after(&s.drive_place_icons, from, Some(to)) {
            s.drive_place_icons = next;
            changed = true;
        }
        for folder in s.folder_aliases.values_mut().chain(&mut s.background_image) {
            if let Some(next) = pins_after(std::slice::from_ref(folder), from, Some(to)).and_then(|moved| moved.into_iter().next()) {
                *folder = next;
                changed = true;
            }
        }
    }
    changed
}

/// The folders whose pins a move of `sources` may take along: the sources, and what is pinned inside them (it may go when the folder
/// around it stays, because something in there was skipped).
pub fn pins_to_move(cx: &App, sources: &[PathBuf]) -> Vec<PathBuf> {
    let pinned = cx.global::<crate::settings::Settings>().pinned.iter().flatten();
    sources.iter().chain(pinned.filter(|p| sources.iter().any(|s| *p != s && p.starts_with(s)))).cloned().collect()
}

/// [`pins_follow`] for the (old, new) paths of one batch of renames or moves.
pub fn pins_follow_batch(cx: &mut App, pairs: &[(PathBuf, PathBuf)]) {
    crate::layouts::follow(cx, pairs);
    crate::bookmarks::follow(cx, pairs);
    // A batch that touches nothing the settings track skips the clone of all of them and the
    // scan of every tracked list for every pair in it.
    if batch_can_follow(cx.global::<crate::settings::Settings>(), pairs) {
        let mut after = cx.global::<crate::settings::Settings>().clone();
        if follow_together(&mut after, pairs) {
            crate::settings::update(cx, move |s| *s = after);
        }
    }
    crate::organizer::follow(cx, pairs);
}

/// Whether any pair of the batch could move something [`follow_in`] tracks: its old path is one of the tracked
/// folders, or a folder above one. The tracked folders are the same fields `follow_in` touches, gathered once with
/// their parents, instead of scanning them all again for every pair. A renamed network folder can also be tracked
/// under another spelling of its address, which only the full scan sorts out, so it always counts.
fn batch_can_follow(s: &crate::settings::Settings, pairs: &[(PathBuf, PathBuf)]) -> bool {
    if pairs.iter().any(|(from, _)| crate::workspace::network_pin::address(from).is_some()) {
        return true;
    }
    let mut tracked: Vec<PathBuf> = Vec::new();
    tracked.extend(s.pinned.iter().flatten().cloned());
    tracked.extend(s.pinned_names.iter().map(|(path, _)| path.clone()));
    tracked.extend(s.sidebar_groups.iter().flat_map(|g| g.folders.iter().cloned()));
    tracked.extend(s.projects.iter().flat_map(|project| project.pinned.iter().cloned()));
    tracked.extend(s.projects.iter().flat_map(|project| project.groups.iter().flat_map(|g| g.folders.iter().cloned())));
    tracked.extend(s.projects_outside_pinned.iter().flatten().cloned());
    tracked.extend(s.projects_outside_groups.iter().flat_map(|g| g.folders.iter().cloned()));
    tracked.extend(s.drive_places.iter().cloned());
    tracked.extend(s.drive_place_icons.iter().map(|(path, _)| path.clone()));
    tracked.extend(s.folder_aliases.values().cloned());
    tracked.extend(s.background_image.iter().cloned());
    tracked.extend(s.dialog_folders.values().map(PathBuf::from));
    tracked.extend(s.dialog_last_folders.values().map(PathBuf::from));
    let at_or_above: std::collections::HashSet<PathBuf> =
        tracked.iter().flat_map(|path| path.ancestors().map(|at| at.to_path_buf())).collect();
    pairs.iter().any(|(from, _)| at_or_above.contains(from))
}

/// [`follow_in`] for the items of one batch, which may take each other's names (two that swap, numbers that shift by one): each goes
/// to a name no item can have first, as the tags do (`TagStore::moved_together`).
fn follow_together(s: &mut crate::settings::Settings, pairs: &[(PathBuf, PathBuf)]) -> bool {
    use crate::workspace::network_pin;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (from, to) in pairs {
        // (and what is pinned by an address, as in `addresses_follow`)
        let addresses = network_pin::spellings(s, from).into_iter().map(|at| (at, network_pin::address(to).map_or_else(|| to.clone(), PathBuf::from)));
        for (at, goal) in addresses.chain([(from.clone(), to.clone())]) {
            let aside = at.with_file_name(format!("\0{}", moved.len()));
            if follow_in(s, &at, Some(&aside)) {
                moved.push((aside, goal));
            }
        }
    }
    for (aside, goal) in &moved {
        follow_in(s, aside, Some(goal));
    }
    !moved.is_empty()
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
        Recent { name: p.into(), target: PathBuf::from(p), used_ms: at, is_dir: false, size: None, created_ms: None, executable: false }
    }

    #[test]
    fn filtered_downloads_do_not_take_places_in_recent() {
        let files = vec![r("a.zip", 10), r("new.SC.LOCK", 40), r("b.pdf", 20), r("drawing.lock", 30)];
        let visible = super::newest_downloads(files.clone(), 2, &super::RecentFilter::new(true, ".lock", &[]));
        assert_eq!([visible[0].name.as_str(), visible[1].name.as_str()], ["b.pdf", "a.zip"]);
        let all = super::newest_downloads(files, 2, &super::RecentFilter::default());
        assert_eq!([all[0].name.as_str(), all[1].name.as_str()], ["new.SC.LOCK", "drawing.lock"]);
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
    /// Issue 6235: Downloads moved to another drive in Windows takes its pin along; a folder still at the old place keeps it.
    #[test]
    fn a_pin_follows_a_user_folder_moved_in_windows() {
        use std::path::{Path, PathBuf};
        let p = PathBuf::from;
        let first = [("dl", p(r"C:\Users\a\Downloads")), ("doc", p(r"C:\Users\a\Documents"))];
        let now = [("dl", p(r"D:\Downloads")), ("doc", p(r"C:\Users\a\Documents"))];
        let pins = [p(r"C:\Users\a\downloads"), p(r"C:\Users\a\Documents"), p(r"E:\Work")];
        let gone = |d: &Path| !d.starts_with(r"C:\Users\a\Downloads");
        assert_eq!(super::moved_known(&pins, &now, &first, gone), vec![(pins[0].clone(), p(r"D:\Downloads"))]);
        // the old folder is still there, or the new place cannot be reached: left alone
        assert!(super::moved_known(&pins, &now, &first, |_| true).is_empty());
        assert!(super::moved_known(&pins, &now, &first, |_| false).is_empty());
        // the new place is pinned already
        let both = [pins[0].clone(), p(r"D:\Downloads")];
        assert!(super::moved_known(&both, &now, &first, gone).is_empty());
    }

    use super::pins_after;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_folders_of_the_open_and_save_windows_follow_a_rename() {
        let p = |name: &str| Path::new("top").join(name);
        let folders = |list: [(&str, PathBuf); 2]| list.map(|(app, dir)| (app.to_string(), dir.display().to_string())).into();
        let mut s = crate::settings::Settings {
            dialog_folders: folders([("a.exe", p("a")), ("b.exe", p("ab"))]),
            dialog_last_folders: folders([("a.exe", p("a").join("inner")), ("b.exe", p("b"))]),
            ..Default::default()
        };
        assert!(!super::follow_in(&mut s, &p("a"), None), "deleted: kept");
        assert!(super::follow_together(&mut s, &[(p("a"), p("b")), (p("b"), p("a"))]));
        assert_eq!(s.dialog_folders, folders([("a.exe", p("b")), ("b.exe", p("ab"))]));
        assert_eq!(s.dialog_last_folders, folders([("a.exe", p("b").join("inner")), ("b.exe", p("a"))]));
    }

    #[test]
    fn a_default_pin_renamed_in_the_sidebar_makes_the_pins_the_users_own() {
        let p = |name: &str| Path::new("top").join(name);
        let shown = vec![p("a"), p("b")];
        let mut s = crate::settings::Settings { pinned: None, ..Default::default() };
        assert!(!super::default_pin_goes(&s, &shown, &p("x")), "a folder of the tree that is no pin: they stay the defaults");
        assert!(super::default_pin_goes(&s, &shown, &p("a")));
        s.pinned = Some(shown.clone());
        assert!(super::follow_in(&mut s, &p("a"), Some(&p("c"))));
        assert_eq!(s.pinned, Some(vec![p("c"), p("b")]));
        assert!(!super::default_pin_goes(&s, &shown, &p("b")), "the user's own list is not replaced by what is shown");
    }

    #[test]
    fn a_pin_goes_with_its_folder_or_follows_it() {
        let pins = vec![PathBuf::from(r"C:\a\Work"), PathBuf::from(r"C:\a\Work\inner"), PathBuf::from(r"D:\Photos")];
        assert_eq!(pins_after(&pins, Path::new(r"C:\a\Work"), None), Some(vec![PathBuf::from(r"D:\Photos")]), "deleted: it and what was inside go");
        assert_eq!(
            pins_after(&pins, Path::new(r"C:\a\Work"), Some(Path::new(r"C:\a\Job"))),
            Some(vec![PathBuf::from(r"C:\a\Job"), PathBuf::from(r"C:\a\Job\inner"), PathBuf::from(r"D:\Photos")])
        );
        assert_eq!(
            pins_after(&pins, Path::new(r"C:\a\Work"), Some(Path::new(r"D:\Photos"))),
            Some(vec![PathBuf::from(r"D:\Photos\inner"), PathBuf::from(r"D:\Photos")]),
            "merged into a pinned folder: no second pin on it"
        );
        assert_eq!(pins_after(&pins, Path::new(r"C:\a\Wor"), None), None, "a name that only starts the same is another folder");
        assert_eq!(pins_after(&pins, Path::new(r"E:\x"), None), None);
    }

    #[test]
    fn the_recycle_bin_stays_between_the_same_folders() {
        let p = |name: &str| Path::new("top").join(name);
        let settings = |place| crate::settings::Settings {
            pinned: Some(vec![p("a"), p("a").join("inner"), p("b"), p("c")]),
            recycle_pin_position: place,
            ..Default::default()
        };
        let deleted = |place, name: &str| {
            let mut s = settings(place);
            assert!(super::follow_in(&mut s, &p(name), None));
            s.recycle_pin_position
        };
        // a, a\inner, b, bin, c
        assert_eq!(deleted(Some(3), "b"), Some(2), "right above it");
        assert_eq!(deleted(Some(3), "a"), Some(1), "further up, with the pin inside it");
        assert_eq!(deleted(Some(3), "c"), Some(3), "below it");
        assert_eq!(deleted(Some(0), "a"), Some(0), "the bin is the first row");
        assert_eq!(deleted(None, "a"), None, "the bin is the last row");
        // names given in one batch, two of them swapped across the bin, move no row
        let mut s = settings(Some(3));
        let pairs = [("a", "c"), ("c", "a"), ("b", "d")].map(|(from, to)| (p(from), p(to)));
        assert!(super::follow_together(&mut s, &pairs));
        assert_eq!(s.pinned, Some(vec![p("c"), p("c").join("inner"), p("d"), p("a")]));
        assert_eq!(s.recycle_pin_position, Some(3));
        // a pinned folder merged into another pinned one, across the bin: one pin is left, on its own side
        let mut s = settings(Some(3));
        assert!(super::follow_together(&mut s, &[(p("b"), p("c"))]));
        assert_eq!((s.pinned, s.recycle_pin_position), (Some(vec![p("a"), p("a").join("inner"), p("c")]), Some(2)));
        let mut s = settings(Some(3));
        assert!(super::follow_together(&mut s, &[(p("c"), p("b"))]));
        assert_eq!((s.pinned, s.recycle_pin_position), (Some(vec![p("a"), p("a").join("inner"), p("b")]), Some(3)));
        // moved into a folder that is not pinned, and back
        let mut s = settings(Some(3));
        assert!(super::follow_together(&mut s, &[(p("b"), p("x").join("b"))]));
        assert_eq!(s.recycle_pin_position, Some(3));
        assert!(super::follow_together(&mut s, &[(p("x").join("b"), p("b"))]));
        assert_eq!((s.pinned, s.recycle_pin_position), (settings(None).pinned, Some(3)));
    }

    #[test]
    fn the_recycle_bin_is_between_the_same_folders_again_when_a_delete_is_undone() {
        let p = |name: &str| Path::new("top").join(name);
        let all = vec![p("a"), p("b"), p("a").join("inner"), p("c")];
        // (the bin in every place, the last row included; one folder deleted, or two, one after the other)
        for place in [Some(0), Some(1), Some(2), Some(3), Some(4), None] {
            for names in [&["a"][..], &["b"], &["c"], &["a", "b"], &["b", "a"], &["c", "a"], &["b", "c"]] {
                let mut s = crate::settings::Settings { pinned: Some(all.clone()), recycle_pin_position: place, ..Default::default() };
                let dropped: Vec<_> = names
                    .iter()
                    .map(|name| {
                        let dropped = super::dropped_pins(&mut s, &p(name)).expect("it is pinned");
                        assert!(super::follow_in(&mut s, &p(name), None));
                        dropped
                    })
                    .collect();
                dropped.iter().rev().for_each(|d| super::put_back(&mut s, d));
                assert_eq!((s.pinned.as_ref(), s.recycle_pin_position), (Some(&all), place), "{names:?} deleted");
            }
        }
        // the bin was moved between the delete and the Undo: it stays where it was put
        let mut s = crate::settings::Settings { pinned: Some(vec![p("a"), p("b"), p("c")]), recycle_pin_position: Some(1), ..Default::default() };
        let dropped = super::dropped_pins(&mut s, &p("a")).unwrap();
        assert!(super::follow_in(&mut s, &p("a"), None));
        s.recycle_pin_position = Some(1); // b, bin, c
        super::put_back(&mut s, &dropped);
        assert_eq!((s.pinned, s.recycle_pin_position), (Some(vec![p("a"), p("b"), p("c")]), Some(2)));
    }

    #[test]
    fn the_background_picture_follows_its_file_and_its_folder() {
        let p = |name: &str| Path::new("top").join(name);
        let mut s = crate::settings::Settings { background_image: Some(p("a").join("sea.jpg")), ..Default::default() };
        assert!(!super::follow_in(&mut s, &p("a"), None), "deleted: kept");
        assert!(super::follow_in(&mut s, &p("a"), Some(&p("b"))));
        assert!(super::follow_in(&mut s, &p("b").join("sea.jpg"), Some(&p("b").join("lake.jpg"))));
        assert_eq!(s.background_image, Some(p("b").join("lake.jpg")));
        assert!(!super::follow_in(&mut s, &p("a"), Some(&p("c"))), "another folder");
    }

    #[test]
    fn places_among_the_drives_and_aliases_follow_a_rename_and_stay_after_a_delete() {
        let p = |name: &str| Path::new("top").join(name);
        let mut s = crate::settings::Settings {
            drive_places: vec![p("a"), p("b")],
            drive_place_icons: vec![(p("a"), "phone".into())],
            folder_aliases: [("in".to_string(), p("a").join("inner")), ("b".to_string(), p("b"))].into(),
            ..Default::default()
        };
        assert!(!super::follow_in(&mut s, &p("a"), None), "deleted: kept");
        assert!(super::follow_together(&mut s, &[(p("a"), p("b")), (p("b"), p("a"))]));
        assert_eq!(s.drive_places, [p("b"), p("a")]);
        assert_eq!(s.drive_place_icons, [(p("b"), "phone".to_string())]);
        assert_eq!(s.folder_aliases, [("in".to_string(), p("b").join("inner")), ("b".to_string(), p("a"))].into());
    }

    #[test]
    fn pins_follow_a_batch_whose_folders_take_each_others_names() {
        let p = |name: &str| Path::new("top").join(name);
        let group = |folders| rf_settings::SidebarGroup { name: "g".into(), folders, folded: false };
        let mut s = crate::settings::Settings {
            pinned: Some(vec![p("a"), p("b").join("inner"), p("other")]),
            pinned_names: vec![(p("a"), "First".into())],
            sidebar_groups: vec![group(vec![p("b"), p("1")])],
            ..Default::default()
        };
        // two that swap, and numbers that shift by one
        let pairs = [("a", "b"), ("b", "a"), ("1", "2"), ("2", "3")].map(|(from, to)| (p(from), p(to)));
        assert!(super::follow_together(&mut s, &pairs));
        assert_eq!(s.pinned, Some(vec![p("b"), p("a").join("inner"), p("other")]));
        assert_eq!(s.pinned_names, [(p("b"), "First".to_string())]);
        assert_eq!(s.sidebar_groups[0].folders, [p("a"), p("2")]);
        assert!(!super::follow_together(&mut s, &[(p("x"), p("y"))]), "nothing of it is pinned");
    }

    #[test]
    fn a_batch_that_touches_nothing_tracked_skips_the_pin_scan() {
        let p = |name: &str| Path::new("top").join(name);
        let group = |folders| rf_settings::SidebarGroup { name: "g".into(), folders, folded: false };
        let project = rf_settings::Project { pinned: vec![p("project")], groups: vec![group(vec![p("project-group")])], ..Default::default() };
        let s = crate::settings::Settings {
            pinned: Some(vec![p("pin").join("inner")]),
            pinned_names: vec![(p("named"), "Mine".into())],
            sidebar_groups: vec![group(vec![p("group")])],
            projects: vec![project],
            projects_outside_pinned: Some(vec![p("outside")]),
            projects_outside_groups: vec![group(vec![p("outside-group")])],
            drive_places: vec![p("drive")],
            drive_place_icons: vec![(p("drive-icon"), "phone".into())],
            folder_aliases: [("alias".to_string(), p("aliased"))].into(),
            background_image: Some(p("background.png")),
            dialog_folders: [("a.exe".to_string(), p("dialog").display().to_string())].into(),
            dialog_last_folders: [("a.exe".to_string(), p("dialog-last").display().to_string())].into(),
            ..Default::default()
        };
        assert!(!super::batch_can_follow(&s, &[(p("elsewhere"), p("moved"))]), "nothing tracked is under it");
        assert!(!super::batch_can_follow(&s, &[(p("pin").join("inner").join("deeper"), p("moved"))]), "below a pin is not the pin");
        for from in ["pin", "named", "group", "project", "project-group", "outside", "outside-group", "drive", "drive-icon", "aliased", "background.png", "dialog", "dialog-last"] {
            assert!(super::batch_can_follow(&s, &[(p(from), p("moved"))]), "{from} is tracked");
        }
    }

    #[test]
    fn only_folders_that_left_the_bin_count_as_restored() {
        let top = std::env::temp_dir().join(format!("rf-back-from-bin-{}", std::process::id()));
        let bin = top.join("bin");
        for made in [top.join("back"), top.join("kept"), bin.join("kept")] {
            std::fs::create_dir_all(made).unwrap();
        }
        let item = |name: &str, is_dir| rf_win::recycle::RecycleItem {
            name: name.into(),
            original_location: top.to_string_lossy().into_owned(),
            deleted_ms: 0,
            size: 0,
            parsing_path: bin.join(name).to_string_lossy().into_owned(),
            is_dir,
        };
        // "kept": still in the bin, and another folder has its old place; "gone": in neither place
        let back = super::back_from_bin(&[item("back", true), item("kept", true), item("gone", true), item("back", false)]);
        let _ = std::fs::remove_dir_all(&top);
        assert_eq!(back, [top.join("back")]);
    }

    #[test]
    fn pins_come_back_to_their_places_when_a_delete_is_undone() {
        let p = |name: &str| Path::new("top").join(name);
        let group = |folders| rf_settings::SidebarGroup { name: "g".into(), folders, folded: false };
        let mut s = crate::settings::Settings {
            pinned: Some(vec![p("a"), p("b"), p("a").join("inner"), p("c")]),
            pinned_names: vec![(p("a"), "First".into())],
            sidebar_groups: vec![group(vec![p("c"), p("a")])],
            project_open: Some("open".into()),
            projects_outside_pinned: Some(vec![p("b"), p("a")]),
            projects: vec![rf_settings::Project { name: "other".into(), color: 0, pinned: vec![p("a")], groups: Vec::new() }],
            ..Default::default()
        };
        let before = s.clone();
        let mut delete = |s: &mut crate::settings::Settings, name: &str| {
            let dropped = super::dropped_pins(s, &p(name)).expect("it is pinned");
            assert!(super::follow_in(s, &p(name), None));
            dropped
        };
        let dropped = [delete(&mut s, "a"), delete(&mut s, "b")];
        assert_eq!((&s.pinned, s.pinned_names.len()), (&Some(vec![p("c")]), 0));
        assert!(super::dropped_pins(&mut s, &p("x")).is_none());
        dropped.iter().rev().for_each(|d| super::put_back(&mut s, d));
        // (a second time changes nothing)
        dropped.iter().rev().for_each(|d| super::put_back(&mut s, d));
        assert_eq!(s.pinned, before.pinned);
        assert_eq!(s.pinned_names, before.pinned_names);
        assert_eq!(s.sidebar_groups[0].folders, before.sidebar_groups[0].folders);
        assert_eq!(s.projects_outside_pinned, before.projects_outside_pinned);
        assert_eq!(s.projects[0].pinned, before.projects[0].pinned);
    }
}

/// How many looks in a row (5 s apart) a device may be missing from This PC before it leaves the sidebar.
const DEVICE_MISSES: u8 = 4;
/// The same for one on a USB cable, which does not come and go by itself: it stayed for 15 to 20 s after it was unplugged (issue 8661).
const CABLE_MISSES: u8 = 2;

/// Whether a device's name under This PC is that of one plugged in over USB (`::{This PC}\\\?\usb#vid_...`).
fn on_cable(parsing: &str) -> bool {
    parsing.to_ascii_lowercase().contains(r"\\?\usb#")
}

/// Phones have no drive letter. The shell binds their drop handler by parsing name (issue 7191).
pub(crate) fn send_to_devices(devices: &[rf_win::shellfolder::ShellChild]) -> impl Iterator<Item = (PathBuf, String, L)> + '_ {
    devices.iter().map(|d| (PathBuf::from(&d.parsing), d.name.clone(), L::Usb))
}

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
        if *n < if on_cable(&d.parsing) { limit.min(CABLE_MISSES) } else { limit } {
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

/// The sidebar's own icon of the Recycle Bin and its names in an icon pack: a filled one while something is in the bin.
pub(crate) fn recycle_look(recycle_full: Option<bool>) -> (rf_ui::IconName, &'static [&'static str]) {
    if recycle_full == Some(true) {
        (rf_ui::IconName::TrashFull, &["user-trash-full", "user-trash"])
    } else {
        (rf_ui::IconName::Trash, &["user-trash"])
    }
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
    fn send_to_uses_the_device_parsing_name_even_without_a_drive() {
        let mut phone = dev("Apple iPhone");
        phone.parsing = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#phone".into();
        let (target, label, _) = super::send_to_devices(std::slice::from_ref(&phone)).next().unwrap();
        assert_eq!(target.as_os_str(), std::ffi::OsStr::new(&phone.parsing));
        assert_eq!(label, phone.name);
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

    /// Issue 8661: an unplugged phone stayed on Home for 15 to 20 s.
    #[test]
    fn a_device_on_the_cable_leaves_sooner_than_one_on_the_network() {
        let (mut phone, mut receiver) = (dev("phone"), dev("receiver"));
        phone.parsing = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\USB#VID_04E8#{6AC27878}".into();
        receiver.parsing = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\uuid:1234".into();
        let mut misses = Default::default();
        let both = vec![phone, receiver];
        let once = steady_devices(&both, vec![], &mut misses, super::DEVICE_MISSES);
        assert_eq!(once.len(), 2, "one look may miss it");
        let twice = steady_devices(&once, vec![], &mut misses, super::DEVICE_MISSES);
        assert_eq!(twice.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["receiver"]);
    }

    #[test]
    fn recycle_icon_state_tracks_transitions_from_full_to_empty() {
        let mut full = None;
        assert_eq!(super::recycle_icon_state(full), 0);
        assert_eq!(super::recycle_look(full).0, rf_ui::IconName::Trash, "not known yet");
        assert!(super::apply_recycle_full(&mut full, true));
        assert_eq!(super::recycle_look(full).0, rf_ui::IconName::TrashFull);
        assert_eq!(super::recycle_icon_state(full), 2);
        assert!(!super::apply_recycle_full(&mut full, true));
        assert!(super::apply_recycle_full(&mut full, false));
        assert_eq!(super::recycle_look(full).0, rf_ui::IconName::Trash);
        assert_eq!(super::recycle_icon_state(full), 1);
    }
}

#[cfg(test)]
mod pin_visibility_tests {
    use super::pin_shown;
    use rf_core::entry::attrs;

    /// Issue 5075: a pinned hidden folder follows "Show hidden items"; a plain pin always shows.
    #[test]
    fn a_pinned_hidden_folder_follows_show_hidden() {
        assert!(pin_shown(attrs::DIRECTORY, false, false));
        assert!(!pin_shown(attrs::DIRECTORY | attrs::HIDDEN, false, false));
        assert!(pin_shown(attrs::DIRECTORY | attrs::HIDDEN, true, false));
        // hidden and system together also need the system files setting, as in a folder listing
        assert!(!pin_shown(attrs::DIRECTORY | attrs::HIDDEN | attrs::SYSTEM, true, false));
        assert!(pin_shown(attrs::DIRECTORY | attrs::HIDDEN | attrs::SYSTEM, true, true));
        // attributes that cannot be read (0) keep the pin listed
        assert!(pin_shown(0, false, false));
    }
}

fn prune_recent_paths(recent: &mut Vec<Recent>, gone: &[PathBuf]) -> bool {
    if gone.is_empty() || recent.is_empty() {
        return false;
    }
    let norm_gone: Vec<String> = gone.iter().map(|p| rf_core::navtree::norm(p)).collect();
    let before = recent.len();
    recent.retain(|r| {
        let k = rf_core::navtree::norm(&r.target);
        !norm_gone.iter().any(|g| {
            if k == *g {
                return true;
            }
            let prefix = if g.ends_with('\\') { g.as_str() } else { "" };
            if !prefix.is_empty() {
                k.starts_with(prefix)
            } else {
                k.strip_prefix(g.as_str()).is_some_and(|rest| rest.starts_with('\\'))
            }
        })
    });
    recent.len() != before
}

#[cfg(test)]
mod drive_name_tests {
    use rf_win::{Drive, DriveKind};

    fn drive(letter: char, label: &str, kind: DriveKind) -> Drive {
        Drive { root: format!("{letter}:\\").into(), letter, label: label.into(), kind, total: 1, free: 1, fs: "NTFS".into(), external: false, no_media: false }
    }

    #[test]
    fn linux_unmounts_mounted_internal_drives_but_not_root_or_unmounted_ones() {
        let drive = |root: &str, kind: DriveKind, external: bool| Drive {
            root: root.into(),
            letter: 'D',
            label: String::new(),
            kind,
            total: 1,
            free: 1,
            fs: "ext4".into(),
            external,
            no_media: false,
        };
        let root = drive("/", DriveKind::Fixed, false);
        assert!(!super::ejectable(&root, true, true), "the system drive cannot be ejected");
        let mounted = drive("/run/media/user/DATA", DriveKind::Fixed, false);
        assert!(super::ejectable(&mounted, true, true));
        assert!(!super::ejectable(&mounted, false, true), "an unmounted internal partition has nothing to unmount");
        let usb = drive("/run/media/user/STICK", DriveKind::Removable, false);
        assert!(super::ejectable(&usb, false, true), "an unmounted USB stick can still be powered off");
        let net = drive("/mnt/share", DriveKind::Network, false);
        assert!(!super::ejectable(&net, true, true));
        let fixed = drive(r"D:\", DriveKind::Fixed, false);
        assert!(!super::ejectable(&fixed, true, false));
        let external = drive(r"F:\", DriveKind::Fixed, true);
        assert!(super::ejectable(&external, true, false));
    }

    #[test]
    fn a_drive_is_named_letter_first_and_listed_by_letter() {
        let drives = [drive('l', "Видео разное", DriveKind::Fixed), drive('K', " DOC PROJECTS ", DriveKind::Fixed), drive('C', "SYSTEMA", DriveKind::Fixed), drive('A', "", DriveKind::Network)];
        let names: Vec<String> = super::sorted_by_letter(&drives).into_iter().map(super::drive_name_letter_first).collect();
        assert_eq!(names, ["A:  Ağ Sürücüsü", "C:  SYSTEMA", "K:  DOC PROJECTS", "L:  Видео разное"]);
    }

    fn roots(letters: &str) -> Vec<std::path::PathBuf> {
        letters.chars().map(|l| format!("{l}:\\").into()).collect()
    }

    /// The letters as the sidebar lists the drives `present` with the order `saved`.
    fn listed(saved: &str, present: &str) -> String {
        let drives = present.chars().map(|l| drive(l, "", DriveKind::Fixed)).collect();
        super::in_drive_order(&roots(saved), drives).iter().map(|d| d.letter).collect()
    }

    fn moved(saved: &str, present: &str, from: char, to: char) -> Option<String> {
        let (from, to) = (roots(&from.to_string()), roots(&to.to_string()));
        super::moved_drive_order(&roots(saved), &roots(present), &from[0], &to[0]).map(|l| l.iter().map(|p| p.to_string_lossy().chars().next().unwrap()).collect())
    }

    /// Issue 2779: the sidebar's drives stand in the order the user gave them.
    #[test]
    fn drives_are_listed_in_the_users_order() {
        assert_eq!(listed("", "CDE"), "CDE", "nothing moved: by letter, as before");
        assert_eq!(listed("ECD", "CDE"), "ECD");
        assert_eq!(listed("DDC", "CD"), "DC", "a letter twice in the file counts once");
        // a drive that is away leaves no gap, and is back in its place when it returns
        assert_eq!(listed("ECD", "CD"), "CD");
        assert_eq!(listed("CED", "CDE"), "CED");
        // a drive that was never in the order goes where its letter puts it
        assert_eq!(listed("DC", "CDE"), "DCE");
        assert_eq!(listed("DC", "ACD"), "ADC");
        assert_eq!(listed("CDEF", "CDEFG"), "CDEFG");
        assert_eq!(listed("FCD", "CDEF"), "FCDE");
        assert_eq!(listed("CDG", "CDEFG"), "CDEFG");
        assert_eq!(listed("XY", "CD"), "CD", "an order of drives that are all away");
    }

    /// Issue 2779: down goes after the drive it is dropped on, up before it, and the drives that are away keep their places.
    #[test]
    fn a_dragged_drive_takes_the_place_it_is_dropped_on() {
        assert_eq!(moved("", "CDE", 'C', 'E').as_deref(), Some("DEC"));
        assert_eq!(moved("", "CDE", 'E', 'C').as_deref(), Some("ECD"));
        assert_eq!(moved("DEC", "CDE", 'C', 'D').as_deref(), Some("CDE"));
        // E is away: it stays behind D, and is there again when it is back
        assert_eq!(moved("CDEF", "CDF", 'F', 'C').as_deref(), Some("FCDE"));
        assert_eq!(listed("FCDE", "CDEF"), "FCDE");
        // a new drive (G) is written down with the first move
        assert_eq!(moved("DC", "CDG", 'G', 'D').as_deref(), Some("GDC"));
        assert_eq!(moved("", "CD", 'C', 'C'), None);
        assert_eq!(moved("", "CD", 'E', 'C'), None, "the drive was pulled out during the drag");
        assert_eq!(moved("", "CD", 'C', 'E'), None);
    }

    #[test]
    fn deleted_files_and_children_of_deleted_folders_leave_recent_items() {
        use std::path::PathBuf;
        let rec = |p: &str| super::Recent { name: p.into(), target: PathBuf::from(p), is_dir: false, used_ms: 0, size: None, created_ms: None, executable: false };
        let mut recent = vec![
            rec(r"C:\Work\a.txt"),
            rec(r"C:\Work\Folder\inside.pdf"),
            rec(r"C:\Work\Folder2\keep.pdf"),
            rec(r"C:\Work\b.txt"),
        ];
        assert!(super::prune_recent_paths(&mut recent, &[PathBuf::from(r"c:\work\A.TXT"), PathBuf::from(r"C:\Work\Folder")]));
        let left: Vec<&str> = recent.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(left, [r"C:\Work\Folder2\keep.pdf", r"C:\Work\b.txt"]);
        assert!(!super::prune_recent_paths(&mut recent, &[PathBuf::from(r"C:\Work\missing.txt")]));
    }
}
