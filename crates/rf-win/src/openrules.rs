//! Opening a file the way the user set it up: with their own program for its type when there is one (`rf_core::openrules`), else
//! with Windows' default. One table for the process, set from the settings; the opening itself happens on whatever thread asks
//! (never the UI thread: starting a program can take a moment).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use rf_core::openrules::{self, OpenRule};
use rf_core::{SortDir, SortKey, SortSpec};

static RULES: RwLock<Option<Arc<Vec<OpenRule>>>> = RwLock::new(None);

/// Whether a file Windows opens in one of its own packaged apps (Photos, Media Player) goes to that app on its own, without its
/// folder (settings `open_packaged_alone`; issues 936 and 1449). Off, the app is told about the folder's other files, so its
/// Previous and Next walk the folder as they do when Explorer opens the file, and Windows asks "Is this from a trusted source?"
/// for every file that carries a download mark. On, the file goes to the app through the shell, as "Open with" does, and the
/// question is not asked.
static OPEN_ALONE: AtomicBool = AtomicBool::new(false);

/// Sets [`OPEN_ALONE`] from the settings, beside the lists (`rf_win::openrules::set`).
pub fn set_open_alone(on: bool) {
    OPEN_ALONE.store(on, Ordering::Relaxed);
}

/// Whether this file is one a packaged app walks the folder with, as the settings have it now (`neighbours`, issue 70). False for
/// every other file, and for all of them when the settings ask for the file alone: those open through the shell.
pub fn opens_with_its_folder(path: &Path) -> bool {
    !OPEN_ALONE.load(Ordering::Relaxed) && crate::neighbours::opens_in_packaged_app(path)
}

/// The user's lists, as the settings have them now.
pub fn set(rules: Vec<OpenRule>) {
    if let Ok(mut r) = RULES.write() {
        *r = Some(Arc::new(rules));
    }
}

/// The lists the process follows.
pub fn rules() -> Arc<Vec<OpenRule>> {
    RULES.read().ok().and_then(|r| r.clone()).unwrap_or_default()
}

/// The user's programs for this file ("Open with"), in their order; empty when its type has no list.
pub fn programs_for(path: &Path) -> Vec<String> {
    match openrules::ext_of(path) {
        Some(ext) => openrules::programs_for(&rules(), &ext).to_vec(),
        None => Vec::new(),
    }
}

/// How a file was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    /// Windows' default for the type.
    Default,
    /// The user's program for the type.
    With(String),
    /// The user's program could not be started (moved, removed): Windows' default opened the file instead.
    Fallback { program: String, error: String },
}

/// What a double click on this file opens it with: the user's program, or `None` for Windows' default. A folder is never a rule's
/// (a folder can be called "notes.js").
pub fn default_for(path: &Path, rules: &[OpenRule], is_dir: impl Fn(&Path) -> bool) -> Option<String> {
    let ext = openrules::ext_of(path)?;
    let program = openrules::default_program(rules, &ext)?;
    (!is_dir(path)).then(|| program.to_string())
}

/// Opens a file as a double click does: with the user's program for its type when there is one, else with Windows' default. A
/// program that cannot be started does not leave the file unopened: Windows' default is used and the answer says so.
pub fn open(path: &Path) -> anyhow::Result<Opened> {
    open_in_order(path, rf_core::sort::SortKey::Name, true)
}

/// [`open`], for a file opened outside a folder's list (quick search, the Start panel, DirectLook): it goes to the recent items, as
/// it does from the list. Without Explorer as the shell Windows does not write it there by itself (issue 6596). Quick search and
/// Start open programs and shortcuts this way too: File Explorer keeps those out of its recent files, so they are left out here.
pub fn open_and_note(path: &Path) -> anyhow::Result<Opened> {
    let opened = open(path)?;
    if !is_program(path) {
        note_opened(path);
    }
    Ok(opened)
}

/// Whether opening `path` runs it (a program, a script, a shortcut) instead of showing a document. Pure.
fn is_program(path: &Path) -> bool {
    openrules::ext_of(path).is_some_and(|ext| openrules::runs_by_itself(&ext))
}

/// Puts the user's own file, opened a moment ago, in the recent items. Copies taken out of an archive or fetched from a server are
/// opened from the temporary folder: those are left out. A folder or an address is left out too.
pub fn note_opened(path: &Path) {
    if path.is_file() && !is_temporary(path, &std::env::temp_dir()) {
        crate::shell::note_recent(path);
    }
}

/// Whether `path` is inside the temporary folder `temp`, in any letter case. Pure.
fn is_temporary(path: &Path, temp: &Path) -> bool {
    let lower = |p: &Path| std::path::PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(temp))
}

/// [`open`], for a file shown in a folder sorted this way: a packaged app (Photos, Media Player) is told about the folder's other
/// files in this order, so its Previous and Next walk the folder as the list does (`neighbours`, issue 70), unless the settings ask
/// for the file alone.
pub fn open_in_order(path: &Path, key: rf_core::sort::SortKey, ascending: bool) -> anyhow::Result<Opened> {
    // Issue 5076: resolve trailing-dot/space paths once before checking rules, packaged-app neighbours, or the shell default.
    let path = crate::wide::openable_path(path)?;
    let path = path.as_path();
    let Some(program) = default_for(path, &rules(), |p| p.is_dir()) else {
        if opens_with_its_folder(path) {
            // Issue 2098: the helper query loses a descending order. Photos cannot read the query from the helper and lists the folder in its own order once the helper ends. The shell verb with the list order as its folder view site is the route Explorer takes. Ascending keeps the helper route that already walks the right way.
            // Issue 5975: a downloaded picture goes the site's way in both directions, because the helper has ended by the time Photos looks and Photos then asks "Is this file from a trusted source?"; through the site it does not ask, as from Explorer.
            // Issue 8449: so does every picture for an old Photos, which stays empty after the helper.
            if crate::neighbours::opens_in_photos(path) && takes_the_site(ascending, || crate::fileinfo::zone_blocked(path) || crate::neighbours::opens_in_old_photos(path)) {
                let item = path.to_path_buf();
                let property = crate::neighbours::sort_property(key);
                let done = crate::sta::call(std::time::Duration::from_secs(30), move || {
                    crate::ctxmenu::invoke_default_sorted(windows::Win32::Foundation::HWND::default(), &item, property, ascending)
                });
                match done {
                    Some(Ok(())) => return Ok(Opened::Default),
                    Some(Err(e)) => log::warn!("open {path:?} with its sort site: {e:#}. The helper query was tried next"),
                    None => log::warn!("open {path:?} with its sort site: the shell did not answer. The helper query was tried next"),
                }
            }
            match crate::neighbours::launch(path, crate::neighbours::sort_property(key), ascending) {
                Ok(()) => return Ok(Opened::Default),
                Err(e) => log::warn!("open {path:?} with its folder: {e:#}; opened alone"),
            }
        }
        crate::shell::open(path)?;
        return Ok(Opened::Default);
    };
    match open_in(&program, path) {
        Ok(()) => Ok(Opened::With(program)),
        Err(e) => {
            log::warn!("open rules: {program:?} could not be started for {path:?}: {e:#}");
            crate::shell::open(path)?;
            Ok(Opened::Fallback { program, error: format!("{e:#}") })
        }
    }
}

/// Whether a picture for Photos is opened through the shell with the list as its folder view site, not by the helper: a list sorted
/// descending (issue 2098), a file with a download mark (issue 5975), or an old Photos (issue 8449). `needs_it` reads the file and
/// asks for the app's version, so it is asked only when the order does not already decide. Pure.
fn takes_the_site(ascending: bool, needs_it: impl FnOnce() -> bool) -> bool {
    !ascending || needs_it()
}

/// Splits files opened at once into those that go to Windows' default together (as File Explorer hands a selection to one program:
/// issue 1363) and those opened one by one: a file `own` says has its own way (the user's program for its type, a picture Photos
/// opens with its folder). Fewer than two for Windows: all one by one, as before. Pure.
pub fn together_or_alone(files: Vec<std::path::PathBuf>, own: impl Fn(&Path) -> bool) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    if files.iter().filter(|f| !own(f)).count() < 2 {
        return (Vec::new(), files);
    }
    let (alone, together): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| own(f));
    (together, alone)
}

/// Takes the files Media Player opens (`plays`) out of a selection: it gets them together, apart from the files of other programs,
/// and plays them as a list (issues 5142 and 5250). One alone stays with the rest, to open with its folder. Pure.
fn for_the_player(files: Vec<std::path::PathBuf>, plays: impl Fn(&Path) -> bool) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    if files.iter().filter(|f| plays(f)).count() < 2 {
        return (Vec::new(), files);
    }
    files.into_iter().partition(|f| plays(f))
}

/// Opens files of one folder at once: those with Windows' default together, by the default command of their shared shell menu (a
/// player that keeps one copy running gets them all, not the first one or two: issue 1363), the others one by one. Blocks: call off
/// the UI thread.
pub fn open_many(files: Vec<std::path::PathBuf>, sort: SortSpec) {
    // Issue 5076: resolve trailing-dot/space paths before the shell menu or individual launches see them.
    let mut resolved = Vec::with_capacity(files.len());
    for f in files {
        match crate::wide::openable_path(&f) {
            Ok(p) => resolved.push(p),
            Err(e) => log::warn!("open {f:?}: {e:#}"),
        }
    }
    let rules = rules();
    let ruled = |f: &Path| default_for(f, &rules, |p| p.is_dir()).is_some();
    let (played, files) = for_the_player(resolved, |f| !ruled(f) && crate::neighbours::opens_in_media_player(f));
    let (together, alone) = together_or_alone(files, |f| ruled(f) || opens_with_its_folder(f));
    let left = open_together(played).into_iter().chain(open_together(together));
    // Photos gets a separate folder query for each picture. Each needs the order of the list it came from (issue 2098).
    open_each(alone.into_iter().chain(left), sort, |f, key, ascending| {
        match open_in_order(f, key, ascending) {
            Ok(_) if f.is_file() => crate::shell::note_recent(f),
            Ok(_) => {}
            Err(e) => log::warn!("open {f:?}: {e:#}"),
        }
    });
}

/// Hands `files` to Windows' default program at once, by the default command of their shared shell menu; gives back those that are
/// still to be opened (all of them when the shell did not do it).
fn open_together(files: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    if files.is_empty() {
        return files;
    }
    let items = files.clone();
    let done = crate::sta::call(std::time::Duration::from_secs(30), move || {
        crate::ctxmenu::invoke_default(windows::Win32::Foundation::HWND::default(), &crate::ctxmenu::ShellTarget::Items(items.into()))
    });
    match done {
        Some(Ok(())) => {
            // (the user's own files: recent files now, as one opened alone)
            files.iter().filter(|f| f.is_file()).for_each(|f| crate::shell::note_recent(f));
            return Vec::new();
        }
        Some(Err(e)) => log::warn!("open {} files together: {e:#}; opened one by one", files.len()),
        None => log::warn!("open {} files together: the shell did not answer; opened one by one", files.len()),
    }
    files
}

fn open_each(files: impl Iterator<Item = std::path::PathBuf>, sort: SortSpec, mut open: impl FnMut(&Path, SortKey, bool)) {
    for file in files {
        open(&file, sort.key, sort.dir == SortDir::Asc);
    }
}

/// Starts `program` with the file as its argument, in the file's folder (what "Open with" does for a program the user chose).
pub fn open_in(program: &str, file: &Path) -> anyhow::Result<()> {
    // Issue 5076: direct "Open with" calls bypass `open_in_order`, so resolve trailing-dot/space paths here too.
    let file = crate::wide::openable_path(file)?;
    crate::shell::run_program(Path::new(program), &openrules::file_argument(&file), file.parent())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_downloaded_or_descending_picture_takes_the_site() {
        use super::takes_the_site;
        assert!(takes_the_site(false, || false));
        assert!(takes_the_site(true, || true));
        assert!(!takes_the_site(true, || false));
    }

    use super::*;

    #[test]
    fn each_picture_keeps_the_sort_order_of_its_folder() {
        let files = [r"C:\photos\b.jpg", r"C:\photos\a.jpg"].map(std::path::PathBuf::from);
        for (key, dir, ascending) in [(SortKey::Name, SortDir::Desc, false), (SortKey::Modified, SortDir::Asc, true)] {
            let sort = SortSpec { key, dir, ..Default::default() };
            let mut seen = Vec::new();
            open_each(files.clone().into_iter(), sort, |path, column, asc| {
                seen.push((path.to_owned(), column, asc));
            });
            assert_eq!(seen, files.clone().map(|p| (p, key, ascending)));
        }
    }

    #[test]
    fn documents_opened_outside_a_list_are_recent_but_programs_are_not() {
        for doc in [r"C:\work\plan.pdf", r"C:\work\Drawing.DWG", r"C:\work\README", r"C:\work\.gitignore"] {
            assert!(!is_program(Path::new(doc)), "{doc} is a document");
        }
        for program in [r"C:\t\app.exe", r"C:\t\Setup.MSI", r"C:\t\Word.lnk", r"C:\t\run.bat"] {
            assert!(is_program(Path::new(program)), "{program} is run, not opened");
        }
    }

    #[test]
    fn copies_in_the_temporary_folder_are_not_recent() {
        let temp = Path::new(r"C:\Users\me\AppData\Local\Temp\");
        assert!(is_temporary(Path::new(r"c:\users\ME\appdata\local\temp\rustyfiles-arsiv\1\a.pdf"), temp));
        assert!(!is_temporary(Path::new(r"C:\Users\me\AppData\Local\Temporary\a.pdf"), temp));
        assert!(!is_temporary(Path::new(r"G:\My Drive\a.pdf"), temp));
    }

    /// Issue 1363: several songs opened at once reached the player one or two at a time: each was started on its own, and a player
    /// that keeps one copy running took only the first ones. The files that open with Windows' default go to it together, as in
    /// File Explorer; a file with the user's own program (or one Photos opens with its folder) keeps its own way.
    #[test]
    fn files_with_windows_default_open_together_the_rest_alone() {
        use std::path::PathBuf;
        let p = |s: &str| PathBuf::from(s);
        let own = |f: &Path| f.extension().is_some_and(|e| e == "txt");
        let (together, alone) = together_or_alone(vec![p("a.mp3"), p("b.mp3"), p("c.txt"), p("d.flac")], own);
        assert_eq!(together, [p("a.mp3"), p("b.mp3"), p("d.flac")]);
        assert_eq!(alone, [p("c.txt")]);
        // one file left for Windows: opened as before, on its own
        let (together, alone) = together_or_alone(vec![p("a.mp3"), p("c.txt")], own);
        assert!(together.is_empty());
        assert_eq!(alone, [p("a.mp3"), p("c.txt")]);
    }

    /// Issues 5142 and 5250: Media Player was given each song of a selection on its own and played one of them.
    #[test]
    fn songs_go_to_the_player_together_and_apart_from_the_rest() {
        use std::path::PathBuf;
        let list = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let plays = |f: &Path| f.extension().is_some_and(|e| e == "mp3");
        let (played, rest) = for_the_player(list(&["a.mp3", "b.jpg", "c.mp3", "d.txt"]), plays);
        assert_eq!((played, rest), (list(&["a.mp3", "c.mp3"]), list(&["b.jpg", "d.txt"])));
        // one song: opened with its folder, as before
        let (played, rest) = for_the_player(list(&["a.mp3", "b.jpg"]), plays);
        assert_eq!((played, rest), (list(&[]), list(&["a.mp3", "b.jpg"])));
    }

    /// Issues 936 and 1449: with "Windows' own apps open the one file, not its folder" on, no file is opened with its folder — the
    /// app is given the file alone, as "Open with" gives it — and with it off the folder comes back.
    #[test]
    fn with_the_setting_on_no_file_is_opened_with_its_folder() {
        use std::path::PathBuf;
        let picture = PathBuf::from(r"C:\a\b.jpg");
        set_open_alone(true);
        assert!(!opens_with_its_folder(&picture), "the setting asks for the file alone");
        set_open_alone(false);
        assert_eq!(opens_with_its_folder(&picture), crate::neighbours::opens_in_packaged_app(&picture), "off, the folder comes back");
    }

    fn rule(exts: &[&str], programs: &[&str], double_click: bool) -> OpenRule {
        OpenRule { exts: exts.iter().map(|s| s.to_string()).collect(), programs: programs.iter().map(|s| s.to_string()).collect(), double_click, ..Default::default() }
    }

    #[test]
    fn a_double_click_takes_the_users_program_only_for_a_file_of_a_listed_type() {
        let rules = [rule(&["dll"], &[r"C:\t\dnSpy.exe", r"C:\t\ghidra.bat"], true), rule(&["exe"], &[r"C:\t\ghidra.bat"], false)];
        let file = |_: &Path| false;
        assert_eq!(default_for(Path::new(r"C:\a\Lib.DLL"), &rules, file), Some(r"C:\t\dnSpy.exe".into()));
        assert_eq!(default_for(Path::new(r"C:\a\notes.txt"), &rules, file), None);
        assert_eq!(default_for(Path::new(r"C:\a\setup.exe"), &rules, file), None, "the list leaves the double click to Windows");
        assert_eq!(default_for(Path::new(r"C:\a\README"), &rules, file), None);
        // a folder whose name ends like a listed type is still a folder
        assert_eq!(default_for(Path::new(r"C:\a\backup.dll"), &rules, |_| true), None);
        assert_eq!(default_for(Path::new(r"C:\a\Lib.dll"), &[], file), None);
    }

    /// Issue 6187: a dotfile name (`.gitignore`) has its own list, as it has its own type in Windows.
    #[test]
    fn a_dotfile_takes_the_list_for_its_own_name() {
        let rules = [rule(&["gitignore"], &[r"C:\t\code.exe"], true)];
        let file = |_: &Path| false;
        assert_eq!(default_for(Path::new(r"C:\a\.gitignore"), &rules, file), Some(r"C:\t\code.exe".into()));
        assert_eq!(default_for(Path::new(r"C:\a\notes.txt"), &rules, file), None);
    }

    /// A program that is not there cannot be started: the error comes back and nothing else happens (the fallback to Windows'
    /// default is `open`'s, which would open a real file and is not run by a test).
    #[test]
    fn a_program_that_is_not_there_is_an_error() {
        let missing = std::env::temp_dir().join(format!("rf-openrules-{}", std::process::id())).join("no-such-program.exe");
        assert!(open_in(&missing.to_string_lossy(), Path::new(r"C:\Windows\win.ini")).is_err());
    }
}
