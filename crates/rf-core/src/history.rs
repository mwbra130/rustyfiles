use std::path::{Path, PathBuf};
use crate::hyperdrive::{CloudPath, is_cloud};

/// Where a tab is pointing.
/// The Home page is named "This PC" (the app sets it from its settings).
pub static HOME_AS_THIS_PC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Location {
    Home,
    Path(PathBuf),
    RecycleBin,
    Search { root: PathBuf, query: String },
    Settings,
    /// All files carrying a tag (see `tags::TagStore`).
    Tag(u32),
    /// A Windows library (`.library-ms`), shown as the merged contents of its folders.
    Library { file: PathBuf, name: String },
    /// A folder of the shell namespace without a file-system path (an MTP phone under This PC,
    /// Phone Link's mobile devices, Network…). `parsing` is the desktop-absolute parsing name
    /// the shell takes back; `name` is what it shows (may be empty: then the last part of
    /// `parsing` stands in until the shell has been asked).
    Shell { parsing: String, name: String },
    /// Where the space goes under a folder or drive (the disk usage view).
    DiskUsage(PathBuf),
    /// HyperDownload's page: what is downloading and what was downloaded.
    Downloads,
    /// The "What's new" page a window shows once after an update (not saved in a session: it is only ever shown once).
    WhatsNew,
}

impl Location {
    pub fn this_pc() -> Self {
        Self::Shell { parsing: THIS_PC_PARSING.into(), name: String::new() }
    }

    /// Is this the shell's This PC folder itself (not a phone or another folder under it)?
    pub fn is_this_pc(&self) -> bool {
        matches!(self, Self::Shell { parsing, .. } if parsing.trim_end_matches('\\').eq_ignore_ascii_case(THIS_PC_PARSING))
    }

    pub fn from_shell_name(s: &str) -> Option<Location> {
        if let Some(search) = Location::from_search_ms(s) {
            return Some(search);
        }
        // A saved Windows search is a shell folder, even though its parsing name is the path of a file.
        #[cfg(windows)]
        if !s.trim().trim_matches('"').ends_with(['\\', '/'])
            && let Some(place) = Self::from_saved_search_file(Path::new(s.trim().trim_matches('"')))
        {
            return Some(place);
        }
        let s = s.trim().trim_matches('"').trim_end_matches('\\').to_ascii_lowercase();
        match s.as_str() {
            THIS_PC_PARSING | "shell:mycomputerfolder" | "shell:::{20d04fe0-3aea-1069-a2d8-08002b30309d}" => Some(Self::this_pc()),
            HOME_SHELL_PARSING
            | "::{679f85cb-0220-4080-b29b-5540cc05aab6}"
            | "shell:home"
            | "shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"
            | "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}" => Some(Self::Home),
            "::{645ff040-5081-101b-9f08-00aa002f954e}" | "shell:recyclebinfolder" | "shell:::{645ff040-5081-101b-9f08-00aa002f954e}" => {
                Some(Location::RecycleBin)
            }
            // (HyperDownload's page, as a saved session names it)
            "rustyfiles:downloads" => Some(Location::Downloads),
            // (the Settings page, as a saved session names it)
            "rustyfiles:settings" => Some(Location::Settings),
            _ => None,
        }
    }

    /// A saved search is opened through its file's parsing name: the shell keeps its query and scope.
    /// No disk look here; the shell folder's worker opens it and reports a missing or invalid file.
    pub fn from_saved_search_file(path: &Path) -> Option<Location> {
        if !cfg!(windows) || !path.is_absolute() || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("search-ms")) {
            return None;
        }
        let name = path.file_stem()?.to_string_lossy().into_owned();
        Some(Self::Shell { parsing: path.to_string_lossy().into_owned(), name })
    }

    /// A Windows search link, as Explorer, the Start menu and other apps hand one to the file
    /// manager: `search-ms:query=rapor&crumb=location:C%3A%5CUsers` (percent-encoded, `crumb`
    /// may repeat; the first `location:` is the folder searched). `None` without a query or a
    /// location.
    pub fn from_search_ms(s: &str) -> Option<Location> {
        let s = s.trim().trim_matches('"');
        let rest = s.get(..10).filter(|p| p.eq_ignore_ascii_case("search-ms:")).map(|_| &s[10..])?;
        let (mut query, mut root) = (None, None);
        for part in rest.split('&') {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let v = percent_decode(v);
            match k.to_ascii_lowercase().as_str() {
                "query" => query = Some(v),
                "crumb" if root.is_none() => {
                    if let Some(loc) = v.get(..9).filter(|p| p.eq_ignore_ascii_case("location:")).map(|_| &v[9..]) {
                        root = Some(PathBuf::from(loc));
                    }
                }
                _ => {}
            }
        }
        let query = query.filter(|q| !q.trim().is_empty())?;
        Some(Location::Search { root: root?, query: query.trim().to_string() })
    }

    /// The link [`from_search_ms`](Self::from_search_ms) reads this search back from: a second launch hands it to the running window.
    /// A `+` is escaped because it is read as a space (issue #8550: a search for "c++" became one for "c", and one in `D:\C++` looked
    /// in a folder that is not there).
    pub fn search_ms_link(root: &Path, query: &str) -> String {
        let enc = |s: &str| s.replace('%', "%25").replace('&', "%26").replace('+', "%2B");
        format!("search-ms:query={}&crumb=location:{}", enc(query), enc(&root.to_string_lossy()))
    }

    /// The same place with its path tidied (see [`clean_path`]).
    pub fn cleaned(self) -> Location {
        match self {
            Location::Path(p) => Location::Path(clean_path(&p)),
            Location::Search { root, query } => Location::Search { root: clean_path(&root), query },
            Location::DiskUsage(p) => Location::DiskUsage(clean_path(&p)),
            other => other,
        }
    }

    pub fn cloud_address(&self) -> Option<&Path> {
        match self {
            Location::Path(p) if cfg!(windows) && is_cloud(p) => Some(p),
            _ => None,
        }
    }

    /// Cloud entries have no filesystem or FTP path. Only navigation and the
    /// add-on may consume their address, even when it is invalid or disabled.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Location::Path(p) | Location::Search { root: p, .. } if cfg!(windows) && is_cloud(p) => None,
            Location::Path(p) => Some(p),
            // (a search with no folder, started on Home, has no folder for commands: issue 377; one in a library neither, as the
            // library itself)
            Location::Search { root, .. } if !root.as_os_str().is_empty() && !is_library_file(root) => Some(root),
            _ => None,
        }
    }

    /// The place a search with this `root` was started from: Home for a search with no folder (issue 377), the library for one in a
    /// library (its root is the `.library-ms` file), else the folder.
    pub fn searched(root: PathBuf) -> Location {
        if root.as_os_str().is_empty() {
            return Location::Home;
        }
        if is_library_file(&root) {
            let name = root.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            return Location::Library { file: root, name };
        }
        Location::Path(root)
    }

    /// Parent for the "Up" button.
    pub fn parent(&self) -> Option<Location> {
        if let Some(p) = self.cloud_address() {
            return Some(CloudPath::parse(p).and_then(|c| c.parent()).map_or(Self::Home, |c| Self::Path(c.address())));
        }
        match self {
            // `\\server\share` → `\\server` (lists the server's shares)
            Location::Path(p) if unc_share_root(p).is_some() => unc_share_root(p).map(Location::Path),
            // the host of an FTP site is its top, however the site is opened (ftp, ftps, sftp)
            Location::Path(p) if is_site_root(p) => Some(Location::Home),
            Location::Path(p) => match p.parent() {
                Some(par) if !par.as_os_str().is_empty() => Some(Location::Path(par.to_path_buf())),
                _ if p.has_root() && matches!(p.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))) => Some(Self::this_pc()),
                _ => Some(Location::Home),
            },
            Location::Search { root, .. } => Some(Self::searched(root.clone())),
            Location::DiskUsage(p) => Some(Location::Path(p.clone())),
            Location::RecycleBin | Location::Settings | Location::Tag(_) | Location::Library { .. } | Location::Downloads | Location::WhatsNew => {
                Some(Location::Home)
            }
            Location::Shell { parsing, .. } if Self::from_saved_search_file(Path::new(parsing)).is_some() => {
                Path::new(parsing).parent().map(|p| Location::Path(p.to_path_buf()))
            }
            Location::Shell { parsing, .. } => Some(shell_parent(parsing)),
            Location::Home => None,
        }
    }

    pub fn title(&self) -> String {
        match self {
            // (Settings > Appearance > Home: the page can be named "This PC"; the interface translates either)
            Location::Home if HOME_AS_THIS_PC.load(std::sync::atomic::Ordering::Relaxed) => "Bu bilgisayar".into(),
            Location::Home => "Ana Sayfa".into(),
            Location::RecycleBin => "Geri Dönüşüm Kutusu".into(),
            Location::Settings => "Ayarlar".into(),
            Location::Tag(_) => "Etiket".into(),
            Location::Search { query, .. } => crate::tr::tr("Arama: {query}").replace("{query}", query),
            Location::Library { name, .. } => name.clone(),
            Location::Shell { parsing, name } if name.is_empty() && parsing.eq_ignore_ascii_case(THIS_PC_PARSING) => "Bu bilgisayar".into(),
            Location::Shell { parsing, name } if name.is_empty() => shell_last_segment(parsing).to_string(),
            Location::Shell { name, .. } => name.clone(),
            Location::DiskUsage(p) => crate::tr::tr("Disk kullanımı — {name}").replace("{name}", &display_name(p)),
            Location::Downloads => "HyperDownload".into(),
            Location::WhatsNew => "Yenilikler".into(),
            Location::Path(p) => display_name(p),
        }
    }
}

/// Whether `path` names a Windows library (`.library-ms`), by its name only.
pub fn is_library_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("library-ms"))
}

/// Last part of a shell parsing name (`::{GUID}\Foo` → `Foo`).
pub fn shell_last_segment(parsing: &str) -> &str {
    let t = parsing.trim_end_matches('\\');
    t.rsplit('\\').next().unwrap_or(t)
}

pub const HOME_SHELL_PARSING: &str = "::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}";
const THIS_PC_PARSING: &str = "::{20d04fe0-3aea-1069-a2d8-08002b30309d}";

/// The folder above a shell parsing name, by its text: `…\Internal storage\DCIM` →
/// `…\Internal storage`. A device's own name starts with `\\?\` (`::{This PC}\\?\usb#…`), so a
/// cut that would land inside that prefix goes to what precedes it. This PC and the roots of
/// the namespace go to Home.
pub fn shell_parent(parsing: &str) -> Location {
    let t = parsing.trim_end_matches('\\');
    let up = match t.rfind('\\') {
        None => "",
        Some(cut) => {
            let head = &t[..cut];
            if head.ends_with(r"\\?") || head.ends_with('\\') {
                head.trim_end_matches(['?', '\\'])
            } else {
                head
            }
        }
    };
    if up.is_empty() {
        return Location::Home;
    }
    if up.eq_ignore_ascii_case(THIS_PC_PARSING) {
        return Location::this_pc();
    }
    Location::Shell { parsing: up.to_string(), name: String::new() }
}

/// Whether `p` is the host at the top of a file-transfer site: `ftp://host`, `ftps://host/`,
/// `sftp://user@host:22`. All three schemes open a site, and none of them has anything above the
/// host: `ftp:` is not a folder.
fn is_site_root(p: &Path) -> bool {
    let Some(s) = p.to_str() else { return false };
    let s = s.replace('\\', "/");
    let Some((scheme, rest)) = s.split_once("://") else { return false };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "ftp" | "ftps" | "sftp") {
        return false;
    }
    !rest.is_empty() && !rest.trim_end_matches('/').contains('/')
}

/// For exactly `\\server\share` (optionally with a trailing separator) returns `\\server`.
/// WSL (`\\wsl$`, `\\wsl.localhost`) has no share list: going up from a distro goes Home.
fn unc_share_root(p: &Path) -> Option<PathBuf> {
    let s = p.to_str()?.trim_end_matches('\\');
    let rest = s.strip_prefix(r"\\")?;
    if rest.starts_with(['?', '.']) {
        return None;
    }
    let (server, share) = rest.split_once('\\')?;
    if server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost") {
        return None;
    }
    (!server.is_empty() && !share.is_empty() && !share.contains('\\')).then(|| PathBuf::from(format!(r"\\{server}")))
}

/// A pinned folder's label: [`display_name`], except that a share root (`\\server\docker`) is called by its share's name, the
/// way Explorer's Quick access does. `Path::file_name` has nothing for a share root, so the label used to be the whole path (discussion 1581).
pub fn pin_name(p: &Path) -> String {
    let share = p.to_str().and_then(|s| {
        let rest = s.trim_end_matches('\\').strip_prefix(r"\\")?;
        if rest.starts_with(['?', '.']) {
            return None;
        }
        let (server, share) = rest.split_once('\\')?;
        (!server.is_empty() && !share.is_empty() && !share.contains('\\')).then(|| share.to_string())
    });
    share.or_else(|| address_name(p)).unwrap_or_else(|| display_name(p))
}

/// The name in a network address kept as a path (`smb://nas/docs/Relat%C3%B3rios` → "Relatórios", issue 6358); the server's without
/// the user, and so without a password written there. `None` for anything else.
pub fn address_name(p: &Path) -> Option<String> {
    let rest = p.to_str()?.strip_prefix("smb://")?.trim_end_matches('/');
    match rest.rsplit_once('/') {
        // (a + in a name is a +, not the space it is in a search)
        Some((_, name)) => Some(percent_decode(&name.replace('+', "%2B"))),
        None => rest.rsplit('@').next().filter(|s| !s.is_empty()).map(str::to_string),
    }
}

/// "C:\" → "C:", "C:\Users\x" → "x"; on Unix "/" stays "/".
pub fn display_name(p: &Path) -> String {
    if cfg!(windows) && let Some(folder) = CloudPath::parse(p) {
        return folder.name().to_string();
    }
    match p.file_name() {
        Some(n) => redact_credentials(&n.to_string_lossy()),
        None => {
            let trimmed = p.to_string_lossy();
            let trimmed = trimmed.trim_end_matches(['\\', '/']);
            // the Unix root has no name and nothing left once its "/" is trimmed (Windows
            // keeps its own answers: "C:\" → "C:")
            #[cfg(unix)]
            if trimmed.is_empty() && !p.as_os_str().is_empty() {
                return "/".to_string();
            }
            redact_credentials(trimmed)
        }
    }
}

/// Drops a password from URL-style text: `ftp://user:pw@host/x` → `ftp://user@host/x`, and a
/// bare `user:pw@host` (a path component) → `user@host`. Anything else is returned unchanged.
pub fn redact_credentials(s: &str) -> String {
    let (scheme, rest) = match s.find("://") {
        Some(i) => (&s[..i + 3], &s[i + 3..]),
        None => ("", s),
    };
    let auth_end = rest.find(['/', '\\']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    match authority.rfind('@') {
        Some(at) => {
            let userinfo = &authority[..at];
            match userinfo.find(':') {
                Some(colon) => format!("{scheme}{}{}", &userinfo[..colon], &rest[at..]),
                None => s.to_string(),
            }
        }
        None => s.to_string(),
    }
}

/// The name to select in `to` after leaving `from`: the folder one came out of, when `to` is the folder it is in. That is going
/// up, and going BACK to the folder one came down from (issue 40: "Back navigation does not restore selection of the previously
/// opened subfolder"). `None` when `to` is another place, or `from` has no name in it (a drive's root, a place that is no path).
pub fn came_from(from: &Location, to: &Location) -> Option<String> {
    if from.cloud_address().is_some() && from.parent().as_ref() == Some(to) {
        return child_toward(from, to);
    }
    let (child, parent) = (from.path()?, to.path()?);
    let spelled = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    if spelled(child.parent()?) != spelled(parent) {
        return None;
    }
    Some(child.file_name()?.to_string_lossy().into_owned())
}

/// The name of the folder of `from`'s path that is right inside `to`, when `to` is a folder above `from` (any number of levels): the
/// one to select after going up to `to` in one step, as a click on a folder of the address bar does (issue 1003). `None` when `to`
/// is not above `from`.
pub fn child_toward(from: &Location, to: &Location) -> Option<String> {
    if let Some(address) = from.cloud_address() {
        let from = CloudPath::parse(address)?;
        let to = CloudPath::parse(to.cloud_address()?)?;
        if from.remote() != to.remote() {
            return None;
        }
        let rest = if to.path().is_empty() { from.path() } else { from.path().strip_prefix(to.path())?.strip_prefix('/')? };
        return rest.split('/').next().filter(|s| !s.is_empty()).map(str::to_owned);
    }
    let (from, to) = (from.path()?, to.path()?);
    let spelled = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let target = spelled(to);
    from.ancestors().find(|a| a.parent().is_some_and(|p| spelled(p) == target)).and_then(|a| Some(a.file_name()?.to_string_lossy().into_owned()))
}

/// Browser-style back/forward history.
#[derive(Debug, Clone)]
pub struct History {
    back: Vec<Location>,
    current: Location,
    forward: Vec<Location>,
}

impl History {
    pub fn new(start: Location) -> Self {
        Self { back: Vec::new(), current: start.cleaned(), forward: Vec::new() }
    }
    pub fn current(&self) -> &Location {
        &self.current
    }
    pub fn navigate(&mut self, to: Location) {
        let to = to.cleaned();
        if to == self.current {
            return;
        }
        let prev = std::mem::replace(&mut self.current, to);
        self.back.push(prev);
        if self.back.len() > 200 {
            self.back.remove(0);
        }
        self.forward.clear();
    }
    /// Puts `to` in the place of the current entry (nothing is cut off): a place the program never stays on, as This PC with
    /// "This PC opens Home", is not left in the history for Back or Forward to land on. When the entry before is `to` already the
    /// two are one (else Back would "go" nowhere).
    pub fn replace_current(&mut self, to: Location) {
        self.current = to.cleaned();
        if self.back.last() == Some(&self.current) {
            self.back.pop();
        }
    }
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
    pub fn back(&mut self) -> Option<&Location> {
        let prev = self.back.pop()?;
        let cur = std::mem::replace(&mut self.current, prev);
        self.forward.push(cur);
        Some(&self.current)
    }
    /// Back entries, most recent first.
    pub fn back_entries(&self) -> impl Iterator<Item = &Location> {
        self.back.iter().rev()
    }
    /// Forward entries, nearest first.
    pub fn forward_entries(&self) -> impl Iterator<Item = &Location> {
        self.forward.iter().rev()
    }
    /// Goes `n` steps back (1 = like `back`).
    pub fn back_n(&mut self, n: usize) -> bool {
        let mut moved = false;
        for _ in 0..n {
            moved |= self.back().is_some();
        }
        moved
    }
    pub fn forward_n(&mut self, n: usize) -> bool {
        let mut moved = false;
        for _ in 0..n {
            moved |= self.forward().is_some();
        }
        moved
    }
    pub fn forward(&mut self) -> Option<&Location> {
        let next = self.forward.pop()?;
        let cur = std::mem::replace(&mut self.current, next);
        self.back.push(cur);
        Some(&self.current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_pc_is_only_the_folder_itself() {
        assert!(Location::this_pc().is_this_pc());
        assert!(Location::Shell { parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\".into(), name: "Bu bilgisayar".into() }.is_this_pc());
        assert!(!Location::Shell { parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#phone".into(), name: String::new() }.is_this_pc());
        assert!(!Location::Home.is_this_pc());
        assert!(!Location::Path(PathBuf::from(r"C:\")).is_this_pc());
    }

    #[test]
    fn a_replaced_entry_leaves_no_trace_for_back() {
        let c = Location::Path(PathBuf::from(r"C:\"));
        let mut h = History::new(Location::Home);
        h.navigate(c.clone());
        h.navigate(Location::this_pc());
        h.replace_current(Location::Home);
        assert_eq!(h.current(), &Location::Home);
        assert!(h.back().is_some());
        assert_eq!(h.current(), &c, "Back from Home goes to the drive, not into This PC again");
        // Home, This PC: the replaced entry is the Home before it
        let mut h = History::new(Location::Home);
        h.navigate(Location::this_pc());
        h.replace_current(Location::Home);
        assert!(!h.can_back(), "no Home -> Home step");
    }

    #[test]
    fn desktop_icons_open_here() {
        assert_eq!(Location::from_shell_name("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), Some(Location::this_pc()));
        assert_eq!(Location::from_shell_name("\"::{645FF040-5081-101B-9F08-00AA002F954E}\""), Some(Location::RecycleBin));
        assert_eq!(Location::from_shell_name("shell:RecycleBinFolder"), Some(Location::RecycleBin));
        assert_eq!(Location::from_shell_name("shell:MyComputerFolder"), Some(Location::this_pc()));
        assert_eq!(Location::from_shell_name("::{679F85CB-0220-4080-B29B-5540CC05AAB6}"), Some(Location::Home));
        // Control Panel etc. stay with Explorer
        assert_eq!(Location::from_shell_name("::{26EE0668-A00A-44D7-9371-BEB064C98683}"), None);
        assert_eq!(Location::from_shell_name(r"C:\Windows"), None);
    }

    #[test]
    fn shell_locations_go_up_the_namespace() {
        let sh = |p: &str| Location::Shell { parsing: p.into(), name: String::new() };
        let pc = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        // a root of the namespace → Home
        assert_eq!(sh("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}").parent(), Some(Location::Home));
        let dev = format!(r"{pc}\\?\usb#vid_04e8&pid_6860#abc#{{6ac27878-a6fa-4155-ba85-f98f491d4f33}}");
        assert_eq!(sh(&dev).parent(), Some(Location::this_pc()));
        // storage and folders on it go up one level at a time
        let storage = format!(r"{dev}\SID-{{10001,,128}}");
        let dcim = format!(r"{storage}\{{0001}}");
        assert_eq!(sh(&dcim).parent(), Some(sh(&storage)));
        assert_eq!(sh(&storage).parent(), Some(sh(&dev)));
        assert_eq!(sh(&format!(r"{storage}\")).parent(), Some(sh(&dev)));
        assert_eq!(sh(r"::{A}\Docs").parent(), Some(sh("::{A}")));
    }

    #[cfg(windows)]
    #[test]
    fn saved_search_files_are_shell_locations() {
        let path = r"C:\Users\x\Saved Searches\Pictures.SEARCH-MS";
        let loc = Location::Shell { parsing: path.into(), name: "Pictures".into() };
        assert_eq!(Location::from_shell_name(path), Some(loc.clone()));
        assert_eq!(loc.parent(), Some(Location::Path(PathBuf::from(r"C:\Users\x\Saved Searches"))));
        assert_eq!(Location::from_shell_name(r"C:\Users\x\Pictures.search-ms.txt"), None);
        assert_eq!(Location::from_shell_name("Pictures.search-ms"), None);
        assert_eq!(Location::from_shell_name(r"C:\Users\x\Pictures.search-ms\"), None);
        assert_eq!(Location::from_shell_name(r#""C:\Users\x\Saved Searches\Pictures.SEARCH-MS""#), Some(loc.clone()));
        assert_eq!(Location::from_shell_name(r"C:\Users\x\Pictures.library-ms"), None);
        // a search in a library has no folder of its own, and Up goes back to the library
        let file = Path::new("libs").join("Pictures.library-ms");
        let search = Location::Search { root: file.clone(), query: "cat".into() };
        assert_eq!(search.path(), None);
        assert_eq!(search.parent(), Some(Location::Library { file, name: "Pictures".into() }));
        assert_eq!(Location::searched(PathBuf::new()), Location::Home);
    }

    #[test]
    fn shell_titles() {
        let l = |name: &str| Location::Shell { parsing: r"::{A}\Foo".into(), name: name.into() };
        assert_eq!(l("Internal storage").title(), "Internal storage");
        assert_eq!(l("").title(), "Foo");
        assert_eq!(l("x").path(), None);
        assert_eq!(l("x").cleaned(), l("x"));
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn non_ascii_paths_do_not_panic() {
        let up = |s: &str| Location::Path(PathBuf::from(s)).parent();
        assert_eq!(up(r"C:\Öğrenci\x"), Some(Location::Path(PathBuf::from(r"C:\Öğrenci"))));
        assert_eq!(up(r"C:\aaç"), Some(Location::Path(PathBuf::from(r"C:\"))));
        assert_eq!(up(r"\\wsl.localhost\Ubuntu"), Some(Location::Home));
        assert_eq!(up("ftp://host"), Some(Location::Home));
    }

    #[cfg(windows)]
    #[test]
    fn cloud_history_keeps_the_root_out_of_file_operations() {
        let root = Location::Path("rclone:Work:".into());
        let photos = Location::Path("rclone:Work:Photos".into());
        let mut history = History::new(root.clone());
        history.navigate(Location::Path(r"RCLONE:Work:\Photos\İzmir".into()));
        assert_eq!(history.current().parent(), Some(photos.clone()));
        assert_eq!(photos.parent(), Some(root.clone()));
        assert_eq!(root.parent(), Some(Location::Home));
        assert_eq!(child_toward(history.current(), &root).as_deref(), Some("Photos"));
        assert_eq!(came_from(history.current(), &photos).as_deref(), Some("İzmir"));
        assert_eq!(photos.title(), "Photos");
        history.back();
        assert_eq!(history.current(), &root);
        history.forward();
        assert_eq!(history.current(), &Location::Path("rclone:Work:Photos/İzmir".into()));
        assert!(history.current().path().is_none());
        assert!(Location::Path("rclone:C:foo".into()).path().is_none());
    }

    #[test]
    fn a_search_goes_up_to_where_it_was_started() {
        let search = |root: &str| Location::Search { root: root.into(), query: "a".into() };
        assert_eq!(search("").parent(), Some(Location::Home));
        assert_eq!(search("/docs").parent(), Some(Location::Path("/docs".into())));
    }

    #[test]
    fn url_site_roots_go_home() {
        let up = |s: &str| Location::Path(PathBuf::from(s)).parent();
        // FTP sites are opened by more than one scheme: FTP, its TLS form, and SFTP.
        for root in ["ftp://host", "ftps://host/", "sftp://user@host:22", "SFTP://HOST"] {
            assert_eq!(up(root), Some(Location::Home), "{root} is the top of a site");
        }
        assert_eq!(up("ftps://host/dir"), Some(Location::Path(PathBuf::from("ftps://host"))));
        assert_eq!(up("sftp://host/a/b"), Some(Location::Path(PathBuf::from("sftp://host/a"))));
    }

    #[test]
    fn redacts() {
        assert_eq!(redact_credentials("ftp://u:pw@h/x"), "ftp://u@h/x");
        assert_eq!(redact_credentials("ftp://u@h/x"), "ftp://u@h/x");
        assert_eq!(redact_credentials("u:pw@h"), "u@h");
        assert_eq!(redact_credentials(r"C:\a@b:c"), r"C:\a@b:c");
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn unc_up() {
        let up = |s: &str| Location::Path(PathBuf::from(s)).parent();
        assert_eq!(up(r"\\nas\share"), Some(Location::Path(PathBuf::from(r"\\nas"))));
        assert_eq!(up(r"\\nas\share\"), Some(Location::Path(PathBuf::from(r"\\nas"))));
        assert_eq!(up(r"\\nas\share\dir"), Some(Location::Path(PathBuf::from(r"\\nas\share\"))));
        assert_eq!(up(r"C:\x"), Some(Location::Path(PathBuf::from(r"C:\"))));
    }

    #[test]
    fn back_forward() {
        let mut h = History::new(Location::Home);
        h.navigate(Location::Path("C:\\".into()));
        h.navigate(Location::Path("C:\\Users".into()));
        assert_eq!(h.back(), Some(&Location::Path("C:\\".into())));
        assert!(h.can_forward());
        h.navigate(Location::Path("D:\\".into()));
        assert!(!h.can_forward());
        assert_eq!(h.back(), Some(&Location::Path("C:\\".into())));
        assert_eq!(h.back(), Some(&Location::Home));
        assert_eq!(h.back(), None);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn parent_of_drive_root_is_this_pc() {
        assert_eq!(Location::Path("C:\\".into()).parent(), Some(Location::this_pc()));
        assert_eq!(
            Location::Path("C:\\Users".into()).parent(),
            Some(Location::Path("C:\\".into()))
        );
        assert_eq!(display_name(Path::new("C:\\")), "C:");
    }

    #[test]
    fn a_pinned_share_root_is_called_by_its_share() {
        // (discussion 1581: the pin read "\\DXP6800PRO-314B\docker")
        assert_eq!(pin_name(Path::new(r"\\DXP6800PRO-314B\docker")), "docker");
        assert_eq!(pin_name(Path::new(r"\\nas\media\")), "media");
        // deeper folders, drives and device paths keep display_name's answer
        assert_eq!(pin_name(Path::new(r"\\nas\media\Films")), display_name(Path::new(r"\\nas\media\Films")));
        assert_eq!(pin_name(Path::new(r"\\?\C:\x")), display_name(Path::new(r"\\?\C:\x")));
        assert_eq!(pin_name(Path::new(r"\\nas")), display_name(Path::new(r"\\nas")));
    }
}

/// Tidies a path typed, pasted or passed in, the way Explorer reads it: `/` becomes a
/// backslash, doubled separators collapse, `.` and `..` resolve lexically, the drive letter
/// is upper case, and there's no trailing separator except on a root. URLs (`ftp://…`),
/// shell names (`shell:…`, `::{…}`), device / verbatim paths and relative paths are left
/// as they are.
pub fn clean_path(p: &Path) -> PathBuf {
    const B: char = '\\';
    let Some(s) = p.to_str() else { return p.to_path_buf() };
    if cfg!(windows) && is_cloud(p) {
        return CloudPath::parse(p).map_or_else(|| p.to_path_buf(), |c| c.address());
    }
    let verbatim = s.starts_with("\\\\?\\") || s.starts_with("\\\\.\\");
    if s.contains("://") || s.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("shell:")) || s.starts_with("::") || verbatim {
        return p.to_path_buf();
    }
    // On Linux and macOS `/` is the separator and `\` may be part of a name: turning `/home/me`
    // into `\home\me` made it a relative path, and every folder opened as "not found" (#2)
    #[cfg(unix)]
    if s.starts_with('/') {
        return clean_unix_path(s);
    } else if !s.starts_with("\\\\") && !(s.len() >= 2 && s.as_bytes()[1] == b':') {
        return p.to_path_buf(); // relative: nothing to anchor `..` to
    }
    if is_clean_windows_path(s) {
        return p.to_path_buf();
    }
    let s = s.replace('/', "\\");
    // the prefix: `C:` or a UNC `\\server\share`
    let (prefix, rest) = if let Some(body) = s.strip_prefix("\\\\") {
        let mut it = body.split(B).filter(|x| !x.is_empty());
        match (it.next(), it.next()) {
            (Some(server), Some(share)) => {
                // look for the share after the server: a share whose name is part of the server's
                // (`\\wsl.localhost\wsl`, `\\nas\a`) would otherwise be found inside the server name
                let after_server = body.find(server).map_or(body.len(), |i| i + server.len());
                let after_share = body[after_server..].find(share).map_or(body.len(), |i| after_server + i + share.len());
                (format!("{B}{B}{server}{B}{share}"), body[after_share..].to_string())
            }
            (Some(server), None) => return PathBuf::from(format!("{B}{B}{server}")),
            _ => return p.to_path_buf(),
        }
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic() {
        (s[..2].to_ascii_uppercase(), s[2..].to_string())
    } else {
        return PathBuf::from(s); // relative: nothing to anchor `..` to
    };
    let mut parts: Vec<&str> = Vec::new();
    for c in rest.split(B) {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    let mut out = prefix;
    let unc = out.starts_with(B);
    if parts.is_empty() && !unc {
        out.push(B);
    }
    for c in parts {
        out.push(B);
        out.push_str(c);
    }
    PathBuf::from(out)
}

/// Whether a Windows path is already in the tidied form `clean_path` would return.
fn is_clean_windows_path(s: &str) -> bool {
    if s.contains('/') {
        return false;
    }
    let rest = if let Some(body) = s.strip_prefix("\\\\") {
        if body.is_empty() {
            return false;
        }
        body
    } else if s.len() >= 3 && s.as_bytes()[0].is_ascii_uppercase() && s.as_bytes()[1] == b':' && s.as_bytes()[2] == b'\\' {
        &s[3..]
    } else {
        return false;
    };
    // No empty, "." or ".." component, and no trailing separator unless it is the root.
    rest.is_empty() || rest.split('\\').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// [`clean_path`] for an absolute Unix path: doubled `/` collapse, `.` and `..` resolve
/// lexically (`..` stops at `/`), and there's no trailing `/` except on the root.
#[cfg(unix)]
fn clean_unix_path(s: &str) -> PathBuf {
    if s == "/"
        || (!s.ends_with('/')
            && !s.contains("//")
            && !s.contains("/./")
            && !s.contains("/../")
            && !s.ends_with("/.")
            && !s.ends_with("/.."))
    {
        return PathBuf::from(s);
    }
    let mut parts: Vec<&str> = Vec::new();
    for c in s.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        return PathBuf::from("/");
    }
    let mut out = String::with_capacity(s.len());
    for c in parts {
        out.push('/');
        out.push_str(c);
    }
    PathBuf::from(out)
}

#[cfg(test)]
mod clean_tests {
    use super::*;

    #[test]
    fn clean_paths() {
        let c = |s: &str| clean_path(Path::new(s)).to_string_lossy().replace('\\', "|");
        assert_eq!(c("C:/Users/x/./y/../z/"), "C:|Users|x|z");
        assert_eq!(c("c:||a||b".replace('|', "\\").as_str()), "C:|a|b");
        assert_eq!(c("d:"), "D:|");
        assert_eq!(c("D:/"), "D:|");
        assert_eq!(c("C:|..|..".replace('|', "\\").as_str()), "C:|");
        assert_eq!(c("||server|share".replace('|', "\\").as_str()), "||server|share");
        assert_eq!(c("||server".replace('|', "\\").as_str()), "||server");
        // a share named like a part of the server: a WSL distro called "wsl", a share "a" on "nas"
        assert_eq!(c("||wsl.localhost|wsl".replace('|', "\\").as_str()), "||wsl.localhost|wsl");
        assert_eq!(c("||wsl.localhost|wsl|home|dev".replace('|', "\\").as_str()), "||wsl.localhost|wsl|home|dev");
        assert_eq!(c("||wsl$|wsl|home".replace('|', "\\").as_str()), "||wsl$|wsl|home");
        assert_eq!(c("||nas|a|b".replace('|', "\\").as_str()), "||nas|a|b");
        assert_eq!(c("ftp://host/a/b"), "ftp://host/a/b");
        assert_eq!(c("shell:Downloads"), "shell:Downloads");
        assert_eq!(c("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
        assert_eq!(c("||?|C:|a/b".replace('|', "\\").as_str()), "||?|C:|a/b");
        assert_eq!(c("C:/Fotoğraflar/Tatil"), "C:|Fotoğraflar|Tatil");
    }

    // `//server/share` and a relative `a/b` are Windows forms on Windows only: elsewhere `/` is
    // the separator (#2)
    #[test]
    #[cfg(windows)]
    fn clean_paths_windows_slashes() {
        let c = |s: &str| clean_path(Path::new(s)).to_string_lossy().replace('\\', "|");
        assert_eq!(c("//server/share/a/b/"), "||server|share|a|b");
        assert_eq!(c("klasör/alt"), "klasör|alt");
    }

    #[test]
    #[cfg(unix)]
    fn clean_paths_unix() {
        let c = |s: &str| clean_path(Path::new(s)).to_string_lossy().into_owned();
        assert_eq!(c("/home/me/projects"), "/home/me/projects");
        assert_eq!(c("/home//me/./a/../b/"), "/home/me/b");
        assert_eq!(c("/"), "/");
        assert_eq!(c("//"), "/");
        assert_eq!(c("/.."), "/");
        assert_eq!(c("/home/../../etc"), "/etc");
        assert_eq!(c("//server/share/a"), "/server/share/a");
        // a backslash is an ordinary character in a Unix name
        assert_eq!(c("/tmp/a\\b"), "/tmp/a\\b");
        assert_eq!(c("/home/me/Fotoğraflar/Tatil"), "/home/me/Fotoğraflar/Tatil");
        // relative paths stay as they are
        assert_eq!(c("klasör/alt"), "klasör/alt");
        assert_eq!(c("a/../b"), "a/../b");
    }
}

/// `%XX` escapes (and `+` for a space, as search links write queries) to text; invalid escapes
/// stay as they are.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod search_ms_tests {
    use super::Location;
    use std::path::PathBuf;

    #[test]
    fn search_links_open_a_search() {
        let l = Location::from_search_ms("search-ms:query=rapor&crumb=location:C%3A%5CUsers%5Calex");
        assert_eq!(l, Some(Location::Search { root: PathBuf::from(r"C:\Users\alex"), query: "rapor".into() }));
        // plain path, other parameters, a spaced query, the first location wins
        let l = Location::from_search_ms(r#""search-ms:displayname=Ara&crumb=location:D:\İş Klasörü&query=yıl+sonu%20raporu&crumb=location:E:\""#);
        assert_eq!(l, Some(Location::Search { root: PathBuf::from(r"D:\İş Klasörü"), query: "yıl sonu raporu".into() }));
        // the folder is decoded once: a name holding %20 or + keeps them
        let l = Location::from_search_ms("search-ms:query=rapor&crumb=location:C%3A%5Cmy%2520folder");
        assert_eq!(l, Some(Location::Search { root: PathBuf::from(r"C:\my%20folder"), query: "rapor".into() }));
        let l = Location::from_search_ms("search-ms:query=rapor&crumb=location:C%3A%5Ca%2Bb");
        assert_eq!(l, Some(Location::Search { root: PathBuf::from(r"C:\a+b"), query: "rapor".into() }));
        // through the launch parser too
        assert!(matches!(Location::from_shell_name("SEARCH-MS:query=x&crumb=location:C:%5C"), Some(Location::Search { .. })));
        // no query or no location: not a search we can show
        assert_eq!(Location::from_search_ms("search-ms:crumb=location:C:%5C"), None);
        assert_eq!(Location::from_search_ms("search-ms:query=x"), None);
        assert_eq!(Location::from_search_ms(r"C:\Users"), None);
    }

    #[test]
    fn a_search_handed_to_the_running_window_keeps_its_words_and_folder() {
        // the first launch reads the link, the running window reads the one made from it (#8550)
        for link in [
            "search-ms:query=c%2B%2B&crumb=location:D%3A%5CBooks",
            "search-ms:query=rapor&crumb=location:D%3A%5CC%2B%2B",
            "search-ms:query=100%25%20R%26D&crumb=location:D%3A%5Cmy%2520folder",
        ] {
            let Some(Location::Search { root, query }) = Location::from_search_ms(link) else { panic!("{link}") };
            let handed = Location::search_ms_link(&root, &query);
            assert_eq!(Location::from_search_ms(&handed), Some(Location::Search { root, query }), "{link} was handed on as {handed}");
        }
    }
}

#[cfg(test)]
mod came_from_tests {
    use super::{came_from, child_toward};
    use crate::Location;
    use std::path::PathBuf;

    fn at(p: &str) -> Location {
        Location::Path(PathBuf::from(p))
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn the_folder_one_came_out_of_is_named_in_the_folder_it_is_in() {
        assert_eq!(came_from(&at(r"C:\A\B"), &at(r"C:\A")), Some("B".to_string()));
        assert_eq!(came_from(&at(r"C:\A\B\"), &at(r"c:\a\")), Some("B".to_string()), "however the two are spelled");
        assert_eq!(came_from(&at(r"C:\A"), &at(r"C:\")), Some("A".to_string()), "out of a folder in a drive's root");
        // back to another place: nothing to select
        assert_eq!(came_from(&at(r"C:\A\B"), &at(r"C:\X")), None);
        assert_eq!(came_from(&at(r"C:\A\B\C"), &at(r"C:\A")), None, "two levels up is not the folder it is in");
        assert_eq!(came_from(&at(r"C:\A"), &at(r"C:\A\B")), None, "forward into a folder");
        assert_eq!(came_from(&at(r"C:\A\B"), &Location::Home), None);
        assert_eq!(came_from(&Location::Home, &at(r"C:\A")), None);
        assert_eq!(came_from(&at(r"C:\"), &at(r"C:\")), None, "a drive's root has no name");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_folder_above_names_the_one_inside_it_on_the_way() {
        assert_eq!(child_toward(&at(r"C:\A\B"), &at(r"C:\A")), Some("B".to_string()), "one level up");
        assert_eq!(child_toward(&at(r"C:\A\B\C\D"), &at(r"C:\A")), Some("B".to_string()), "several levels up");
        assert_eq!(child_toward(&at(r"C:\A\B\C"), &at(r"C:\")), Some("A".to_string()), "up to the drive's root");
        assert_eq!(child_toward(&at(r"C:\A\B\"), &at(r"c:\a")), Some("B".to_string()), "however the two are spelled");
        // not above: an ordinary visit
        assert_eq!(child_toward(&at(r"C:\A\B"), &at(r"C:\A\B")), None, "the folder itself");
        assert_eq!(child_toward(&at(r"C:\A"), &at(r"C:\A\B")), None, "down");
        assert_eq!(child_toward(&at(r"C:\AB\C"), &at(r"C:\A")), None, "a name that only starts the same");
        assert_eq!(child_toward(&at(r"D:\A\B"), &at(r"C:\A")), None, "another drive");
        assert_eq!(child_toward(&at(r"C:\A\B"), &Location::Home), None);
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;

    #[test]
    fn going_up_on_unix() {
        assert_eq!(Location::Path("/".into()).parent(), Some(Location::Home));
        assert_eq!(Location::Path("/Users".into()).parent(), Some(Location::Path("/".into())));
        assert_eq!(Location::Path("/Users/ali/Belgeler".into()).parent(), Some(Location::Path("/Users/ali".into())));
    }

    #[test]
    fn names_on_unix() {
        assert_eq!(display_name(Path::new("/")), "/");
        assert_eq!(display_name(Path::new("/Users/ali/Öğrenci")), "Öğrenci");
        assert_eq!(display_name(Path::new("/Volumes/Yedek/")), "Yedek");
    }

    #[test]
    fn a_pinned_network_address_reads_as_a_name() {
        assert_eq!(pin_name(Path::new("smb://ana@nas:4450/docs/Relat%C3%B3rios%20%231")), "Relatórios #1");
        assert_eq!(pin_name(Path::new("smb://nas/docs/a+b%2525")), "a+b%25");
        assert_eq!(pin_name(Path::new("smb://nas/docs/")), "docs");
        assert_eq!(pin_name(Path::new("smb://ana:secret@nas/")), "nas");
        assert_eq!(pin_name(Path::new("/home/ana/50%25")), "50%25");
    }
}
