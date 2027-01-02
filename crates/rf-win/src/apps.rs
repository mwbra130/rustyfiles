//! Installed apps, as Windows' "All apps" lists them (the AppsFolder: classic programs and Store
//! apps alike), for the quick search: name, an id to start it with, and its icon.
//!
//! Blocks (shell enumeration, a few hundred ms): call from a worker thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_FASTPROPERTIESONLY, IPropertyStore, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName};
use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};
use windows::core::{Interface, PCWSTR, w};

use crate::shell::ensure_com;
use crate::wide::wide;

const APPS_FOLDER: &str = "shell:AppsFolder";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub name: String,
    /// The app's id in the AppsFolder (a Store app's AUMID, or a program's path / id).
    pub id: String,
}

impl App {
    /// What the shell takes to start it, or to draw its icon: its AppsFolder item, or the shortcut itself for an entry read from
    /// the Start menu's folders ([`unlisted_shortcuts`]).
    pub fn parsing(&self) -> String {
        parsing_of(&self.id)
    }
}

/// What the shell takes for the entry of id `id` (see [`App::parsing`]): also where its icon is drawn from.
pub fn parsing_of(id: &str) -> String {
    if is_link_file(id) { id.to_string() } else { format!("{APPS_FOLDER}\\{id}") }
}

/// Whether an entry's id is a shortcut file of the Start menu (an entry the AppsFolder does not list yet), not an AppsFolder id.
fn is_link_file(id: &str) -> bool {
    let p = Path::new(id);
    p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// The Start menu's shortcuts (`(name, file)`) under `roots`, three folders deep.
fn start_menu_shortcuts(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<(String, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() && depth > 0 => walk(&p, depth - 1, out),
                Ok(t) if t.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) => {
                    if let Some(stem) = p.file_stem() {
                        out.push((stem.to_string_lossy().into_owned(), p));
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for r in roots {
        walk(r, 3, &mut out);
    }
    out
}

/// The files of the Start menu's shortcuts, the user's and everybody's. Reads folders.
pub(crate) fn start_menu_links() -> Vec<PathBuf> {
    start_menu_shortcuts(&crate::apps_direct::start_menu_roots()).into_iter().map(|s| s.1).collect()
}

/// Creation dates of shortcuts, not install dates. An update can also add a shortcut.
/// Only return names: the caller matches them to live AppsFolder entries before offering a launch.
pub fn recent_shortcuts() -> Vec<(u64, String)> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now();
    start_menu_shortcuts(&crate::apps_direct::start_menu_roots()).into_iter().filter_map(|(name, path)| {
        let created = path.metadata().ok()?.created().ok()?;
        if now.duration_since(created).ok()?.as_secs() >= 30 * 86_400 { return None; }
        Some((created.duration_since(UNIX_EPOCH).ok()?.as_secs(), name))
    }).collect()
}

/// The shortcuts that "All apps" does not list, by name. Pure.
fn not_listed(apps: &[App], shortcuts: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    let names: std::collections::HashSet<String> = apps.iter().map(|a| a.name.trim().to_lowercase()).collect();
    let mut seen = std::collections::HashSet::new();
    shortcuts
        .into_iter()
        .filter(|(name, _)| !name.trim().is_empty() && !is_uninstaller(name) && !names.contains(&name.trim().to_lowercase()))
        .filter(|(name, _)| seen.insert(name.trim().to_lowercase()))
        .collect()
}

/// [`not_listed`], with each shortcut called what `shown` says Windows calls it (its file name where it says nothing). Pure.
///
/// WHY (issue 8185): Windows keeps many system shortcuts under English file names and shows them in the display language (the
/// folder's desktop.ini names them). Listed by file name, they stood in "All apps" in English beside a Russian Windows.
/// The file name is compared first, so only the few shortcuts left over are asked about.
fn not_listed_by_shown_name(apps: &[App], shortcuts: Vec<(String, PathBuf)>, shown: impl Fn(&Path) -> Option<String>) -> Vec<(String, PathBuf)> {
    let left = not_listed(apps, shortcuts).into_iter().map(|(stem, link)| (shown(&link).unwrap_or(stem), link)).collect();
    not_listed(apps, left)
}

/// The name Windows shows for a file: a shortcut without its `.lnk`, in the display language where its folder gives one.
fn shown_name(file: &Path) -> Option<String> {
    let w = wide(file);
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.ok()?;
    display(&item, SIGDN_NORMALDISPLAY)
}

type TargetArgs = (Option<PathBuf>, Option<String>);

/// Whether the program an entry points at has been uninstalled: a `.exe` on a lettered drive that is there, while the file is
/// not. Anything else is kept: no target (packaged apps, advertised installer shortcuts, whose target is under
/// `Windows\Installer`), a path with variables, a network share, a drive that is unplugged, a folder that may not be looked into.
///
/// WHY (issue 7546): with rustyfiles as the shell the AppsFolder kept an uninstalled program for minutes, as a blank white entry
/// in Start that did nothing when clicked.
pub(crate) fn program_is_gone(target: Option<&Path>) -> bool {
    let Some(t) = target else { return false };
    if !t.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) || t.components().any(|c| c.as_os_str().eq_ignore_ascii_case("Installer")) {
        return false;
    }
    let Some(std::path::Component::Prefix(drive)) = t.components().next() else { return false };
    let std::path::Prefix::Disk(letter) = drive.kind() else { return false };
    if !t.is_absolute() || !Path::new(&format!("{}:\\", letter as char)).try_exists().unwrap_or(false) {
        return false;
    }
    matches!(t.try_exists(), Ok(false))
}

/// Start menu shortcuts that "All apps" does not list yet, as entries of their own (their id is the shortcut file).
/// Also returns each shortcut's already-resolved `(target, args)` so deduplication does not re-open the `.lnk` file.
///
/// WHY: the AppsFolder takes in a new Start menu shortcut only while Explorer runs. With rustyfiles as the shell, inalterm's and
/// HyperTask's entries made at 02:27 were still missing from it minutes later (2026-12-16), so a program installed in shell mode
/// was never found by Start's search. A shortcut to a document or web page is left out, as in [`list`].
fn unlisted_shortcuts(apps: &[App], known: &mut HashMap<String, TargetArgs>) -> Vec<App> {
    not_listed_by_shown_name(apps, start_menu_shortcuts(&crate::apps_direct::start_menu_roots()), shown_name)
        .into_iter()
        .filter_map(|(name, link)| {
            let info = crate::shortcut::resolve(&link).ok()?;
            if is_document(&info.target.to_string_lossy()) || only_uninstalls(&name, Some(&info.target)) || program_is_gone(Some(&info.target)) {
                return None;
            }
            let id = link.to_string_lossy().into_owned();
            let target = (!info.target.as_os_str().is_empty()).then_some(info.target);
            let args = (!info.args.trim().is_empty()).then_some(info.args);
            known.insert(id.clone(), (target, args));
            Some(App { name, id })
        })
        .collect()
}

fn display(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(sigdn).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Entries of "All apps" that are documents or web links (a readme, a help file, a vendor's
/// web page), not something to start.
fn is_document(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    [".url", ".chm", ".pdf", ".txt", ".html", ".htm", ".rtf", ".doc", ".docx", ".hlp", ".ini", ".log"].iter().any(|e| l.ends_with(e))
        || l.starts_with("http://")
        || l.starts_with("https://")
}

/// An "Uninstall X" shortcut: nothing to start from a search.
fn is_uninstaller(name: &str) -> bool {
    let l = name.to_lowercase();
    l.starts_with("uninstall") || l.contains("kaldır") || l.ends_with(" uninstall")
}

/// Whether an entry only removes a program. "X Uninstaller" does not tell by its name: it can be the uninstaller of X, or a program
/// called so (IObit Uninstaller, Revo Uninstaller; issue 5613). What it starts tells: an installer leaves `unins000.exe`,
/// `uninst.exe`, `Uninstall X.exe` or a call of `msiexec`.
fn only_uninstalls(name: &str, target: Option<&Path>) -> bool {
    let removes = |target: &Path| {
        let file = target.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        file.starts_with("unins") || file == "msiexec.exe"
    };
    is_uninstaller(name) || (name.to_lowercase().ends_with(" uninstaller") && target.is_some_and(removes))
}

fn is_autogenerated(id: &str) -> bool {
    id.get(..24).is_some_and(|p| p.eq_ignore_ascii_case("microsoft.autogenerated."))
}

/// Sort apps by display name and merge entries that resolve to the same application.
#[cfg(test)]
fn sort_and_deduplicate(apps: &mut Vec<App>) {
    sort_and_deduplicate_with(apps, &HashMap::new());
}

fn sort_and_deduplicate_with(apps: &mut Vec<App>, known: &HashMap<String, TargetArgs>) {
    // Each name is folded once and carried through both sorts and the group scan: folding inside
    // the sort key repeated the work for every comparison, on a list of 400+ apps.
    let mut sorted: Vec<(String, App)> = std::mem::take(apps).into_iter().map(|a| (a.name.to_lowercase(), a)).collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::with_capacity(sorted.len());
    let mut sorted = sorted.into_iter().peekable();
    let mut group: Vec<(String, App)> = Vec::new();
    while let Some(first) = sorted.next() {
        group.push(first);
        while sorted.peek().is_some_and(|next| next.0 == group[0].0) {
            group.push(sorted.next().unwrap());
        }
        if group.len() == 1 || group.iter().all(|(_, a)| a.id.eq_ignore_ascii_case(&group[0].1.id)) {
            out.push(group.drain(..).next().unwrap());
        } else {
            let mut unique: Vec<(String, App, (bool, bool, bool))> = Vec::new();
            for (_, app) in &group {
                let (identity, target, args) = app_identity_with(app, known);
                let preference = icon_preference(app, target.as_deref(), args.as_deref());
                keep_best(&mut unique, identity, app.clone(), preference);
            }
            // When `shell:AppsFolder` returns both a real packaged/canonical entry and a synthetic
            // `Microsoft.AutoGenerated.*` fallback under the same display name (for example Microsoft Store
            // or Calculator), drop the autogenerated duplicates so Start search resolves the real icon.
            if unique.iter().any(|(_, app, _)| !is_autogenerated(&app.id)) {
                unique.retain(|(_, app, _)| !is_autogenerated(&app.id));
            }
            // Every entry of the group shares the one folded name.
            let folded = std::mem::take(&mut group[0].0);
            out.extend(unique.into_iter().map(|(_, app, _)| (folded.clone(), app)));
            group.clear();
        }
    }
    *apps = merge_same_app_under_two_names(out, known);
}

/// One app can stand twice under two names: its Start menu shortcut keeps the English file name
/// while All apps shows the translated name, and the name check in [`not_listed`] cannot see they
/// are one app (issue 4100). Entries that resolve to the same app are merged whatever they are
/// called, and the All apps entry wins over a shortcut entry so the translated name stays.
fn merge_same_app_under_two_names(apps: Vec<(String, App)>, known: &HashMap<String, TargetArgs>) -> Vec<App> {
    let mut kept: Vec<(String, App)> = Vec::with_capacity(apps.len());
    let mut places: HashMap<String, usize> = HashMap::new();
    for app in apps {
        let (identity, _, _) = app_identity_with(&app.1, known);
        match places.get(&identity) {
            Some(&at) => {
                if entry_rank(&app.1) > entry_rank(&kept[at].1) {
                    kept[at] = app;
                }
            }
            None => {
                places.insert(identity, kept.len());
                kept.push(app);
            }
        }
    }
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    kept.into_iter().map(|(_, app)| app).collect()
}

/// Which of two entries for one app stays: a real entry over a synthetic one, and the All apps
/// entry over a Start menu shortcut entry, so the name Windows shows is the name that stays.
fn entry_rank(app: &App) -> (bool, bool, bool) {
    (!is_autogenerated(&app.id), !is_link_file(&app.id), app.id.contains('!'))
}

/// Resolve an app entry to a package identity or a normalized shortcut launch identity.
fn app_identity_with(app: &App, known: &HashMap<String, TargetArgs>) -> (String, Option<PathBuf>, Option<String>) {
    if app.id.contains('!') {
        return (format!("aumid:{}", app.id.to_lowercase()), None, None);
    }
    let (target, args) = match known.get(&app.id) {
        Some(cached) => cached.clone(),
        None => target_and_arguments_of(&app.parsing()),
    };
    if let Some(target) = target.as_deref() {
        if let Some(id) = package_app_id_for_target(target) {
            return (format!("aumid:{}", id.to_lowercase()), Some(target.to_path_buf()), args);
        }
        // The same program with the same arguments is one app whatever the entry is called.
        // The arguments stay in the identity, so two shortcuts that start one program in two
        // ways (a browser profile, a script) both stay.
        let plain = args.as_deref().and_then(|args| args_without_app_id(args, &app.id));
        let shown = plain.as_deref().or(args.as_deref()).unwrap_or_default().trim().to_lowercase();
        let path = target.to_string_lossy().replace('/', "\\").to_lowercase();
        return (format!("launch:{path}|{shown}"), Some(target.to_path_buf()), args);
    }
    (format!("id:{}", app.id.to_lowercase()), None, args)
}

/// Cached property keys for `System.Link.TargetParsingPath` and `System.Link.Arguments`.
fn link_property_keys() -> Option<(PROPERTYKEY, PROPERTYKEY)> {
    static KEYS: OnceLock<Option<(PROPERTYKEY, PROPERTYKEY)>> = OnceLock::new();
    *KEYS.get_or_init(|| unsafe {
        let mut target = PROPERTYKEY::default();
        let mut args = PROPERTYKEY::default();
        PSGetPropertyKeyFromName(w!("System.Link.TargetParsingPath"), &mut target).ok()?;
        PSGetPropertyKeyFromName(w!("System.Link.Arguments"), &mut args).ok()?;
        Some((target, args))
    })
}

/// Reads `(target, args)` directly from an already-enumerated `shell:AppsFolder` item without
/// re-parsing or invoking slow out-of-process property handlers (`GPS_DEFAULT` on 400+ apps
/// stalls for >2 minutes when offline/network shortcuts are present, exceeding Start's 20 s limit).
fn item_target_and_arguments(item: &IShellItem) -> TargetArgs {
    let Some((key_target, key_args)) = link_property_keys() else { return (None, None) };
    let Ok(i2) = item.cast::<IShellItem2>() else { return (None, None) };
    let read_str = |key: &PROPERTYKEY| -> Option<String> {
        unsafe {
            let p = i2.GetString(key).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.filter(|t| !t.trim().is_empty())
        }
    };
    (read_str(&key_target).map(PathBuf::from), read_str(&key_args))
}

/// The program an entry starts and the arguments it carries, read without slow property handlers.
fn target_and_arguments_of(parsing: &str) -> TargetArgs {
    if is_link_file(parsing) {
        return match crate::shortcut::resolve(Path::new(parsing)) {
            Ok(info) => (
                (!info.target.as_os_str().is_empty()).then_some(info.target),
                (!info.args.trim().is_empty()).then_some(info.args),
            ),
            Err(_) => (None, None),
        };
    }
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    ensure_com();
    let Some((key_target, key_args)) = link_property_keys() else { return (None, None) };
    let path = wide(parsing);
    let read = |store: &IPropertyStore, key: &PROPERTYKEY| -> Option<String> {
        unsafe {
            let v = store.GetValue(key).ok()?;
            let text = PropVariantToStringAlloc(&v).ok()?;
            let out = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const _));
            out.filter(|t| !t.trim().is_empty())
        }
    };
    // GPS_FASTPROPERTIESONLY avoids invoking slow shell/network property handlers while still
    // reading AppsFolder's cached link target and arguments.
    let store: IPropertyStore = match unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(path.as_ptr()), None, GPS_FASTPROPERTIESONLY) } {
        Ok(store) => store,
        Err(_) => return (None, None),
    };
    (read(&store, &key_target).map(PathBuf::from), read(&store, &key_args))
}

/// Remove a standalone GUID from launch arguments while preserving the remaining text.
fn args_without_app_id(args: &str, id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    if !is_guid(&id) {
        return None;
    }
    args.char_indices().filter(|(start, _)| *start + id.len() <= args.len()).find_map(|(start, _)| {
        if !args.get(start..start + id.len())?.eq_ignore_ascii_case(&id) {
            return None;
        }
        let end = start + id.len();
        let boundary = |at: usize| args.as_bytes().get(at).map_or(true, |b| b.is_ascii_whitespace() || *b == b'"');
        if (start > 0 && !boundary(start - 1)) || !boundary(end) {
            return None;
        }
        let mut normalized = args.to_string();
        normalized.replace_range(start..end, "");
        Some(normalized.trim().to_string())
    })
}

/// Return whether a string has the standard 36-character GUID form.
fn is_guid(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Convert a package full name to its package family name.
pub(crate) fn package_family(full_name: &str) -> Option<String> {
    let parts: Vec<_> = full_name.split('_').collect();
    if parts.len() != 5 || parts[0].is_empty() || parts[4].is_empty() || !parts[1].bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    Some(format!("{}_{}", parts[0], parts[4]))
}

/// Find the package manifest that owns a target and resolve its application ID.
fn package_app_id_for_target(target: &Path) -> Option<String> {
    let (root, full_name) = target.ancestors().find_map(|root| {
        // Check the folder name in memory BEFORE touching the filesystem: only MSIX/Store package
        // directories have a 5-part package full name (`Name_1.2.3.4_arch_res_pubid`). Checking
        // `manifest.is_file()` first probes every ancestor of every installed app, which stalls for
        // >2 minutes when any shortcut points at an offline drive or unreachable network share.
        let full_name = root.file_name()?.to_str()?;
        package_family(full_name)?;
        let manifest = root.join("AppxManifest.xml");
        if !manifest.is_file() {
            return None;
        }
        Some((root.to_path_buf(), full_name.to_string()))
    })?;
    let relative = target.strip_prefix(&root).ok()?.to_string_lossy().replace('/', "\\").to_lowercase();
    let xml = std::fs::read_to_string(root.join("AppxManifest.xml")).ok()?;
    package_app_id(&full_name, &relative, &xml)
}

/// Map a package-relative executable path to its manifest application user model ID.
fn package_app_id(full_name: &str, relative: &str, xml: &str) -> Option<String> {
    manifest_app_id(full_name, relative, xml, false)
}

pub(crate) fn manifest_app_id(full_name: &str, relative: &str, xml: &str, unique: bool) -> Option<String> {
    let family = package_family(full_name)?;
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let entries: Vec<_> = doc.descendants().filter(|n| {
        n.is_element() && n.tag_name().name() == "Application" && n.attribute("Executable").is_some_and(|exe| exe.replace('/', "\\").eq_ignore_ascii_case(&relative))
    }).collect();
    let entry = if unique && entries.len() > 1 {
        // ChatGPT has a second entry for the same program that Start does not show (issue 6251): the one that it shows is the app
        let hidden = |n: &roxmltree::Node| n.descendants().any(|v| v.attribute("AppListEntry").is_some_and(|a| a.eq_ignore_ascii_case("none")));
        let mut shown = entries.iter().filter(|n| !hidden(n));
        let first = shown.next()?;
        if shown.next().is_some() {
            return None;
        }
        first
    } else {
        entries.first()?
    };
    let app_id = entry.attribute("Id")?;
    if unique && app_id.is_empty() {
        return None;
    }
    Some(format!("{family}!{app_id}"))
}

/// Keep one entry per identity, preferring the one with the better icon metadata.
fn keep_best(unique: &mut Vec<(String, App, (bool, bool, bool))>, identity: String, app: App, preference: (bool, bool, bool)) {
    if let Some((_, kept, kept_preference)) = unique.iter_mut().find(|(key, _, _)| *key == identity) {
        if preference > *kept_preference {
            *kept = app;
            *kept_preference = preference;
        }
    } else {
        unique.push((identity, app, preference));
    }
}

/// Rank an entry by explicit icon availability, package identity, and target availability.
fn icon_preference(app: &App, target: Option<&Path>, args: Option<&str>) -> (bool, bool, bool) {
    let packaged = app.id.contains('!');
    let Some((target, args)) = target.zip(args) else { return (false, packaged, false) };
    let roots = crate::apps_direct::start_menu_roots();
    let link = crate::apps_direct::find_shortcut_in(&roots, &app.name, &|path| {
        crate::shortcut::resolve(path).is_ok_and(|info| {
            crate::apps_direct::same_target(&info.target, target) && info.args.trim().eq_ignore_ascii_case(args.trim())
        })
    });
    let icon_file = link.and_then(|path| crate::shortcut::resolve(&path).ok()).is_some_and(|info| {
        // (one on another computer is not looked for: `folder_custom::icon_on_another_computer`)
        let icon = Path::new(&info.icon);
        !info.icon.is_empty() && !crate::folder_custom::icon_on_another_computer(icon, None) && icon.is_file()
    });
    (icon_file, packaged, target.is_file())
}

/// Everything in "All apps", sorted by name.
pub fn list() -> anyhow::Result<Vec<App>> {
    ensure_com();
    let w = wide(APPS_FOLDER);
    let folder: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)? };
    let en: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };
    let mut apps = Vec::new();
    let mut known: HashMap<String, TargetArgs> = HashMap::new();
    loop {
        let mut buf: [Option<IShellItem>; 64] = std::array::from_fn(|_| None);
        let mut got = 0u32;
        let _ = unsafe { en.Next(&mut buf, Some(&mut got)) };
        for item in buf.iter().take(got as usize).flatten() {
            let (Some(id), Some(name)) = (display(item, SIGDN_PARENTRELATIVEPARSING), display(item, SIGDN_NORMALDISPLAY)) else { continue };
            if !is_document(&id) && !is_uninstaller(&name) && !name.trim().is_empty() {
                if !id.contains('!') {
                    let target_args = item_target_and_arguments(item);
                    if only_uninstalls(&name, target_args.0.as_deref()) || program_is_gone(target_args.0.as_deref()) {
                        continue;
                    }
                    known.insert(id.clone(), target_args);
                }
                apps.push(App { name, id });
            }
        }
        if got < 64 {
            break;
        }
    }
    let extra = unlisted_shortcuts(&apps, &mut known);
    if !extra.is_empty() {
        log::info!("apps: {} Start menu shortcut(s) not in All apps yet, listed from the folder", extra.len());
        apps.extend(extra);
    }
    sort_and_deduplicate_with(&mut apps, &known);
    Ok(apps)
}

/// The AppsFolder id Windows gives its Start-menu "Run" entry, in every display language (issue 1075).
const RUN_DIALOG_APP_ID: &str = "Microsoft.Windows.Shell.RunDialog";

/// Whether an AppsFolder id names Windows' own "Run" entry.
pub(crate) fn is_run_dialog_app(id: &str) -> bool {
    id.trim().eq_ignore_ascii_case(RUN_DIALOG_APP_ID)
}

/// Starts `app`: through the shell's own "open" of its All-apps entry, and when the shell refuses, by ourselves.
///
/// With no Explorer running the shell answers that "open" with "class not registered" (0x80040154; seen while it
/// ran on our dock alone: every entry of Start said it could not be started). The entry still tells what is behind it, so then the
/// program or shortcut is started as a file, and a packaged app through its activation.
pub fn launch(app: &App) -> anyhow::Result<()> {
    // Issue 1075: Windows' "Run" entry hands off to Explorer's taskbar and silently does nothing when Explorer is not the shell;
    // open RunFileDlg directly so searching for "Run" in Start or Quick Search works too.
    if !crate::shell_switch::explorer_is_shell() && is_run_dialog_app(&app.id) {
        if crate::shell::open_run_dialog() {
            return Ok(());
        }
        anyhow::bail!("Windows' Run dialog could not be opened");
    }
    // A packaged app that Windows started ahead of time and kept suspended waits for Explorer to wake it. With no Explorer the shell's
    // open of its entry is synchronous (`SEE_MASK_NOASYNC`) and can wait on that very app: Notepad came up 30-60 s after a click in
    // Start in shell mode, while the Dock's icon opened it at once (Discord, 1.3.3-beta.1 to 1.3.5-beta.2; waking it before the open was
    // not enough). So Start goes the Dock's way there: the activation, which is waited for only shortly and wakes the app itself.
    if let Some(id) = activated_first(&app.id, crate::shell_switch::explorer_is_shell()) {
        match crate::activate::packaged_with(id, "", crate::activate::Late::Shell) {
            Ok(()) => return Ok(()),
            Err(e) => log::info!("apps: {:?} was not activated ({e}); the shell is asked", app.name),
        }
    }
    let first = match crate::shellfolder::open(&app.parsing()) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    match launch_directly(app) {
        Ok(()) => {
            log::info!("apps: the shell did not start {:?} ({first}); started directly", app.name);
            Ok(())
        }
        Err(second) => Err(anyhow::anyhow!("{first}; directly: {second}")),
    }
}

/// The id to activate before the shell is asked: a packaged app's, when Explorer is not the shell.
fn activated_first(id: &str, explorer_is_shell: bool) -> Option<&str> {
    (!explorer_is_shell && crate::plm::family_of_aumid(id).is_some()).then_some(id)
}

/// What is tried for an entry: its shortcut, the program with its arguments, or the packaged app's activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Direct {
    /// The Start-menu shortcut of the entry, run by the shell's "open" of a file path (its arguments, start folder, show state and
    /// AppUserModelID come along). See `apps_direct` for how it is found.
    Shortcut(std::path::PathBuf),
    /// The program the entry points at, with the arguments the entry carries and its own folder as the start folder.
    File { path: std::path::PathBuf, args: String },
    Packaged(String),
    Nothing,
}

/// The pure choice: the entry's shortcut wins (nothing is lost); else the program it names, with the arguments the entry carries;
/// else an id of the form `family!app` is a packaged app.
pub fn direct_way(id: &str, target: Option<std::path::PathBuf>, args: Option<String>, shortcut: Option<std::path::PathBuf>) -> Direct {
    if let Some(s) = shortcut.filter(|s| !s.as_os_str().is_empty()) {
        return Direct::Shortcut(s);
    }
    match target {
        Some(t) if !t.as_os_str().is_empty() => Direct::File { path: t, args: args.unwrap_or_default() },
        _ if id.contains('!') => Direct::Packaged(id.to_string()),
        _ => Direct::Nothing,
    }
}

/// The decision for an entry, from what the shell says about it (shell thread).
#[doc(hidden)]
pub fn direct_way_of(app: &App) -> Direct {
    let parsing = app.parsing();
    let target = crate::dock::startapps::target_of(&parsing);
    let args = crate::apps_direct::arguments_of(&parsing);
    let shortcut = target.as_deref().and_then(|t| crate::apps_direct::find_shortcut(&app.name, t, args.as_deref().unwrap_or_default()));
    direct_way(&app.id, target, args, shortcut)
}

/// For the probe example: the direct way alone.
#[doc(hidden)]
pub fn launch_directly_for_probe(app: &App) -> anyhow::Result<()> {
    launch_directly(app)
}

fn launch_directly(app: &App) -> anyhow::Result<()> {
    use crate::dock::model::Launch;
    match direct_way_of(app) {
        Direct::Shortcut(lnk) => crate::dock::launch::start(&Launch::Link(lnk)),
        Direct::File { path, args } => crate::dock::launch::start(&Launch::Exe { path, args }),
        Direct::Packaged(id) => crate::activate::packaged(&id, ""),
        Direct::Nothing => anyhow::bail!("the entry names no file and is not a packaged app"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_shortcut_is_listed_by_the_name_windows_shows() {
        let apps = [super::App { name: "Таблица символов".into(), id: "charmap".into() }];
        let links = vec![
            ("Character Map".to_string(), std::path::PathBuf::from(r"C:\s\Character Map.lnk")),
            ("Steps Recorder".to_string(), std::path::PathBuf::from(r"C:\s\Steps Recorder.lnk")),
            ("Tool".to_string(), std::path::PathBuf::from(r"C:\s\Tool.lnk")),
        ];
        let got = super::not_listed_by_shown_name(&apps, links, |p| match p.file_stem()?.to_str()? {
            "Character Map" => Some("Таблица символов".into()),
            "Steps Recorder" => Some("Средство записи действий".into()),
            _ => None,
        });
        let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Средство записи действий", "Tool"]);
    }

    #[test]
    fn a_store_app_is_activated_first_only_without_explorer() {
        let notepad = "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App";
        assert_eq!(activated_first(notepad, false), Some(notepad));
        assert_eq!(activated_first(notepad, true), None, "beside Explorer the shell's open stays the way");
        assert_eq!(activated_first("Chrome", false), None, "a desktop program");
    }

    #[test]
    fn a_start_menu_shortcut_all_apps_does_not_list_is_added_once() {
        use std::path::PathBuf;
        let apps = vec![super::App { name: "Sunbird".into(), id: r"C:\x\sunbird.exe".into() }];
        let found = vec![
            ("sunbird".to_string(), PathBuf::from(r"C:\sm\Sunbird.lnk")),
            ("inalterm".to_string(), PathBuf::from(r"C:\sm\inalterm.lnk")),
            ("inalterm".to_string(), PathBuf::from(r"C:\all\inalterm.lnk")),
            ("Uninstall Foo".to_string(), PathBuf::from(r"C:\sm\Uninstall Foo.lnk")),
        ];
        let got = super::not_listed(&apps, found);
        assert_eq!(got, vec![("inalterm".to_string(), PathBuf::from(r"C:\sm\inalterm.lnk"))]);
        let app = super::App { name: "inalterm".into(), id: r"C:\sm\inalterm.lnk".into() };
        assert_eq!(app.parsing(), r"C:\sm\inalterm.lnk", "started and drawn from the shortcut itself");
        assert_eq!(super::App { name: "a".into(), id: "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into() }.parsing(), r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App");
    }

    use super::*;

    #[test]
    fn what_is_started_when_the_shell_refuses() {
        use std::path::PathBuf;
        let exe = || PathBuf::from(r"C:\Program Files\Notepad++\notepad++.exe");
        let id = r"{6D809377-6AF0-444B-8957-A3773F02200E}\Notepad++\notepad++.exe";
        // the entry's shortcut wins over its target: the start folder, the show state and the identity come with it
        assert_eq!(direct_way(id, Some(exe()), Some("-multiInst".into()), Some(PathBuf::from(r"C:\x\Notepad++.lnk"))), Direct::Shortcut(PathBuf::from(r"C:\x\Notepad++.lnk")));
        // no shortcut found: the program, with the arguments the entry carries (a shortcut such as "pythonw.exe + a script")
        assert_eq!(direct_way(id, Some(exe()), Some("-multiInst".into()), None), Direct::File { path: exe(), args: "-multiInst".into() });
        assert_eq!(direct_way(id, Some(exe()), None, None), Direct::File { path: exe(), args: String::new() });
        // an empty shortcut path is no shortcut
        assert_eq!(direct_way(id, Some(exe()), None, Some(PathBuf::new())), Direct::File { path: exe(), args: String::new() });
        // a file the entry names wins over an id that looks packaged
        assert_eq!(direct_way("Vendor.App!Main", Some(PathBuf::from(r"C:\x\a.exe")), None, None), Direct::File { path: PathBuf::from(r"C:\x\a.exe"), args: String::new() });
        // a packaged app has no file: its activation
        assert_eq!(direct_way("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", None, None, None), Direct::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!(direct_way("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", Some(PathBuf::new()), None, None), Direct::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        // neither: nothing is guessed
        assert_eq!(direct_way("Some.Classic.Id", None, None, None), Direct::Nothing);
    }

    #[test]
    fn same_name_keeps_distinct_apps_but_merges_case_insensitive_ids() {
        let mut apps = vec![
            App { name: "Map".into(), id: "Browser.WebApp!Map".into() },
            App { name: "Map".into(), id: "Store.Map_8wekyb3d8bbwe!App".into() },
            App { name: "map".into(), id: "browser.webapp!map".into() },
        ];
        sort_and_deduplicate(&mut apps);
        assert_eq!(apps.iter().map(|app| app.id.as_str()).collect::<Vec<_>>(), ["Browser.WebApp!Map", "Store.Map_8wekyb3d8bbwe!App"]);
    }

    #[test]
    fn sorting_by_folded_name_keeps_unicode_names_and_ties_in_order() {
        let mut apps = vec![
            App { name: "banana".into(), id: "Vendor.Banana!App".into() },
            App { name: "ÄPFEL".into(), id: "Vendor.AppleTwo!App".into() },
            App { name: "İSTANBUL".into(), id: "Vendor.IstanbulTwo!App".into() },
            App { name: "apple".into(), id: "Vendor.AppleLow!App".into() },
            App { name: "äpfel".into(), id: "Vendor.AppleOne!App".into() },
            App { name: "Apple".into(), id: "Vendor.AppleUp!App".into() },
            App { name: "istanbul".into(), id: "Vendor.IstanbulOne!App".into() },
        ];
        sort_and_deduplicate(&mut apps);
        // Names that fold to the same text keep the order they came in; the dotted capital I
        // folds to i plus a combining dot, so it sorts after the plain istanbul.
        assert_eq!(
            apps.iter().map(|app| app.id.as_str()).collect::<Vec<_>>(),
            ["Vendor.AppleLow!App", "Vendor.AppleUp!App", "Vendor.Banana!App", "Vendor.IstanbulOne!App", "Vendor.IstanbulTwo!App", "Vendor.AppleTwo!App", "Vendor.AppleOne!App"]
        );
    }

    #[test]
    fn same_name_drops_autogenerated_entries_when_real_app_exists() {
        let mut apps = vec![
            App { name: "Microsoft Store".into(), id: "Microsoft.AutoGenerated.{AAAA-1111}".into() },
            App { name: "Microsoft Store".into(), id: "Microsoft.WindowsStore_8wekyb3d8bbwe!App".into() },
            App { name: "Legacy Tool".into(), id: "Microsoft.AutoGenerated.{BBBB-2222}".into() },
        ];
        sort_and_deduplicate(&mut apps);
        assert_eq!(
            apps.iter().map(|app| (app.name.as_str(), app.id.as_str())).collect::<Vec<_>>(),
            [
                ("Legacy Tool", "Microsoft.AutoGenerated.{BBBB-2222}"),
                ("Microsoft Store", "Microsoft.WindowsStore_8wekyb3d8bbwe!App"),
            ]
        );
    }

    #[test]
    fn one_app_under_two_names_is_listed_once() {
        // The English shortcut name and the translated All apps name of one packaged app.
        let mut apps = vec![
            App { name: "Calculator".into(), id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() },
            App { name: "Hesap Makinesi".into(), id: "microsoft.windowscalculator_8wekyb3d8bbwe!app".into() },
            App { name: "Paint".into(), id: "Microsoft.Paint_8wekyb3d8bbwe!App".into() },
        ];
        sort_and_deduplicate(&mut apps);
        assert_eq!(apps.len(), 2, "{apps:?}");
        assert!(apps.iter().any(|a| a.name == "Paint"));
        // The same classic entry id under two names is one app too.
        let mut apps = vec![
            App { name: "Notepad".into(), id: "Vendor.Notepad".into() },
            App { name: "Bloknot".into(), id: "vendor.notepad".into() },
            App { name: "Other".into(), id: "Vendor.Other".into() },
        ];
        sort_and_deduplicate(&mut apps);
        assert_eq!(apps.len(), 2, "{apps:?}");
    }

    #[test]
    fn package_folder_names_map_to_package_family_names() {
        assert_eq!(package_family("Sample.App_1.2.3.4_x64__publisherid").as_deref(), Some("Sample.App_publisherid"));
        assert_eq!(package_family("not-a-package-name"), None);
    }

    #[test]
    fn a_package_shortcut_resolves_to_its_manifest_app_id() {
        let manifest = r#"<Package><Applications><Application Id="Main" Executable="app/Main.exe" /><Application Id="Other" Executable="app/Other.exe" /></Applications></Package>"#;
        assert_eq!(package_app_id("Sample.App_1.2.3.4_x64__publisherid", r"app\Main.exe", manifest).as_deref(), Some("Sample.App_publisherid!Main"));
        assert_eq!(package_app_id("Sample.App_1.2.3.4_x64__publisherid", r"app\Missing.exe", manifest), None);
    }

    #[test]
    fn duplicate_identity_keeps_the_entry_with_the_better_icon() {
        let mut unique = Vec::new();
        let stale = App { name: "Sample".into(), id: "old-id".into() };
        let current = App { name: "Sample".into(), id: "new-id".into() };
        keep_best(&mut unique, "launch:https://example.com".into(), stale, (false, false, true));
        keep_best(&mut unique, "launch:https://example.com".into(), current.clone(), (true, false, true));
        assert_eq!(unique.len(), 1);
        assert_eq!(unique[0].1, current);
    }

    #[test]
    fn generated_ids_do_not_change_a_shortcuts_launch_identity() {
        let a = args_without_app_id(r#""-generated-id" "426706fb-8f49-4b61-a4f8-98567c08d7a8" "-open" "https://example.com" "-profile" "C:\\Browser Profile""#, "426706fb-8f49-4b61-a4f8-98567c08d7a8");
        let b = args_without_app_id(r#""-generated-id" "e0c0a11a-628a-4be0-88f4-3c251872dcf8" "-open" "https://example.com" "-profile" "C:\\Browser Profile""#, "e0c0a11a-628a-4be0-88f4-3c251872dcf8");
        assert_eq!(a, b);
        assert!(a.unwrap().contains("https://example.com"));
        assert!(!is_guid("not-an-id"));
        assert_eq!(args_without_app_id(r#""-url" "https://example.com/Case" "426706fb-8f49-4b61-a4f8-98567c08d7a8""#, "426706fb-8f49-4b61-a4f8-98567c08d7a8").as_deref(), Some(r#""-url" "https://example.com/Case" """#));
    }

    #[test]
    fn the_run_dialog_appsfolder_entry_is_recognised() {
        assert!(is_run_dialog_app("Microsoft.Windows.Shell.RunDialog"));
        assert!(is_run_dialog_app("  microsoft.windows.shell.rundialog "));
        assert!(!is_run_dialog_app("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!is_run_dialog_app(""));
    }

    #[test]
    fn a_program_whose_file_is_gone_is_not_listed_and_an_unsure_one_is() {
        let here = std::env::current_exe().unwrap();
        assert!(!program_is_gone(Some(&here)));
        assert!(program_is_gone(Some(&here.with_file_name("no-such-program-7546.exe"))));
        for kept in [r"%windir%\nothing.exe", r"\\server\share\nothing.exe", r"C:\Windows\Installer\{x}\nothing.exe", r"C:\nothing\readme.txt"] {
            assert!(!program_is_gone(Some(Path::new(kept))), "{kept}");
        }
        assert!(!program_is_gone(None));
    }

    #[test]
    fn documents_are_not_apps() {
        assert!(is_document(r"C:\Program Files\X\readme.txt"));
        assert!(is_document("https://example.com"));
        assert!(!is_document("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!is_document(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Notepad++\notepad++.exe"));
        assert!(is_uninstaller("Uninstall Notepad++"));
        assert!(is_uninstaller("WinRAR'ı kaldır"));
        assert!(!is_uninstaller("Notepad++"));
    }

    #[test]
    fn a_program_called_uninstaller_is_an_app_and_a_programs_own_uninstaller_is_not() {
        let is = |name: &str, target: &str| only_uninstalls(name, Some(Path::new(target)));
        // issue 5613: programs whose own name ends so
        assert!(!is("IObit Uninstaller", r"C:\Program Files (x86)\IObit\IObit Uninstaller\IObitUninstaler.exe"));
        assert!(!is("Revo Uninstaller", r"C:\Program Files\VS Revo Group\Revo Uninstaller\RevoUnin.exe"));
        assert!(!only_uninstalls("Geek Uninstaller", None), "a Store app has no target to read");
        // what an installer leaves next to its program
        for target in [r"C:\P\Foo\unins000.exe", r"C:\P\Foo\uninst.exe", r"C:\P\Foo\Uninstall.exe", r"C:\P\Foo\Uninstall Foo.exe", r"C:\Windows\SysWOW64\msiexec.exe"] {
            assert!(is("Foo Uninstaller", target), "{target}");
        }
        assert!(is("Uninstall Foo", r"C:\P\Foo\FooRemover.exe"), "the other names say it by themselves");
        assert!(!is("Foo", r"C:\P\Foo\foo.exe"));
    }

    #[test]
    fn a_shortcut_called_uninstaller_is_left_to_the_look_at_its_target() {
        let link = |name: &str| (name.to_string(), PathBuf::from(format!(r"C:\sm\{name}.lnk")));
        let got = not_listed(&[], vec![link("IObit Uninstaller"), link("Uninstall Foo")]);
        assert_eq!(got, vec![link("IObit Uninstaller")]);
    }

    /// Lists the apps of this PC (needs a desktop session; Explorer, Settings or Notepad is in
    /// every Windows install).
    #[test]
    fn lists_installed_apps() {
        let t = std::time::Instant::now();
        let apps = list().expect("apps folder");
        eprintln!("{} apps in {} ms", apps.len(), t.elapsed().as_millis());
        assert!(apps.len() > 5, "{apps:?}");
        assert!(apps.iter().all(|a| !a.id.is_empty() && !a.name.is_empty()));
    }

    #[test]
    fn cached_target_and_args_merge_two_names_without_shell_lookup() {
        let mut known = HashMap::new();
        known.insert("Vendor.App".into(), (Some(PathBuf::from(r"C:\Program Files\Vendor\app.exe")), Some("--flag".into())));
        known.insert(r"C:\Start\App.lnk".into(), (Some(PathBuf::from(r"c:/program files/vendor/APP.EXE")), Some(" --flag ".into())));
        known.insert("Vendor.Other".into(), (Some(PathBuf::from(r"C:\Program Files\Vendor\app.exe")), Some("--other".into())));
        let mut apps = vec![
            App { name: "앱".into(), id: "Vendor.App".into() },
            App { name: "App".into(), id: r"C:\Start\App.lnk".into() },
            App { name: "App Other".into(), id: "Vendor.Other".into() },
        ];
        sort_and_deduplicate_with(&mut apps, &known);
        assert_eq!(apps.len(), 2, "{apps:?}");
        // All apps entry wins over the .lnk entry so the translated name stays.
        assert!(apps.iter().any(|a| a.name == "앱" && a.id == "Vendor.App"), "{apps:?}");
        // Distinct arguments stay separate.
        assert!(apps.iter().any(|a| a.name == "App Other" && a.id == "Vendor.Other"), "{apps:?}");
    }

    #[test]
    fn non_package_network_path_skips_manifest_disk_probe() {
        let t = std::time::Instant::now();
        let res = package_app_id_for_target(Path::new(r"\\192.0.2.1\unreachable\Vendor\app.exe"));
        assert_eq!(res, None);
        assert!(t.elapsed() < std::time::Duration::from_millis(200), "probed network path: {:?}", t.elapsed());
    }
}

