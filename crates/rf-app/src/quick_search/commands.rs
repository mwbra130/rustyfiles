//! Short commands for the open folder in HyperSearch (`Settings::quick_search_commands`): "mkdir name", "sel *.jpg", "..".
//!
//! WHY no row of a command ever takes the place of a file: a file may be called what a command is ("path.txt", "tab.png"). While the
//! open folder has an item that begins with what is typed, the command stands under what the search found.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui::*;
use rf_ui::IconName as L;
use rf_win::look::target::TargetKind;
use serde::{Deserialize, Serialize};

use super::{Item, Section, Target, fold};
use crate::folder_view::FolderView;
use crate::settings::Settings;
use crate::t;

const MOST_NAMES: usize = 5000;

/// What a command does that is more than opening a folder (that is a target every result has).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Does {
    /// The command waits for a name: it is written into the search box.
    Fill(String),
    NewFolder(String),
    NewFile(String),
    /// Selects the open folder's items that match.
    Select(String),
    Terminal { folder: PathBuf, admin: bool },
    CopyPath(PathBuf),
    NewTab(PathBuf),
}

impl Does {
    pub(crate) fn icon(&self) -> L {
        match self {
            Does::Fill(_) => L::TextCursorInput,
            Does::NewFolder(_) => L::FolderPlus,
            Does::NewFile(_) => L::FilePlus,
            Does::Select(_) => L::ListChecks,
            Does::Terminal { .. } => L::SquareTerminal,
            Does::CopyPath(_) => L::ClipboardCopy,
            Does::NewTab(_) => L::Plus,
        }
    }
}

/// The folder HyperSearch was opened from, as it was listed then: a rustyfiles window's, or the desktop's or an Explorer window's.
#[derive(Clone)]
pub(super) struct Here {
    pub view: WeakEntity<FolderView>,
    pub folder: PathBuf,
    pub entries: Arc<Vec<rf_core::Entry>>,
    pub visible: Arc<Vec<u32>>,
    /// No rustyfiles window shows it: there is no `view`.
    pub outside: bool,
}

impl Here {
    /// (asked before the search window opens: it takes the front)
    pub fn of(cx: &App) -> Option<Here> {
        let s = cx.try_global::<Settings>()?;
        if !s.quick_search_commands && !s.quick_search_here {
            return None;
        }
        let view = crate::workspace::folder_in_front(cx)?;
        let v = view.read(cx);
        let (entries, visible) = v.shown_entries();
        Some(Here { view: view.downgrade(), folder: v.location().path()?.to_path_buf(), entries, visible: Arc::new(visible), outside: false })
    }

    /// The window in front when it is the desktop or an Explorer window: a new folder goes there then ([`Self::outside`]). With any other
    /// program in front there is no folder that is meant for sure, and nothing is offered. (asked before the search window opens too)
    pub fn window_outside(cx: &App) -> Option<(TargetKind, isize)> {
        if !cx.try_global::<Settings>()?.quick_search_commands {
            return None;
        }
        #[cfg(windows)]
        if cx.active_window().is_some_and(|w| w.downcast::<crate::shell::desktop::DesktopView>().is_some()) {
            return Some((TargetKind::Desktop, 0));
        }
        Some(rf_win::look::target::foreground_target()).filter(|(kind, _)| matches!(kind, TargetKind::Desktop | TargetKind::Explorer))
    }

    /// Its folder (asks the shell and the disk: not on the interface's thread).
    pub fn outside((kind, hwnd): (TargetKind, isize)) -> Option<Here> {
        let folder = rf_win::look::target::folder_of(kind, hwnd)?;
        // (only the names matter: whether a file is called what a command is)
        let names = std::fs::read_dir(&folder).into_iter().flatten().flatten().take(MOST_NAMES);
        let entries: Vec<_> = names.map(|e| rf_core::Entry::new(&e.file_name().to_string_lossy(), rf_core::EntryKind::File, 0, 0, 0, 0)).collect();
        let visible = (0..entries.len() as u32).collect();
        Some(Here { view: WeakEntity::new_invalid(), folder, entries: Arc::new(entries), visible: Arc::new(visible), outside: true })
    }

    pub fn shown(&self) -> impl Iterator<Item = &rf_core::Entry> {
        self.visible.iter().filter_map(|&i| self.entries.get(i as usize))
    }
}

/// The rows for what is typed.
#[derive(Default)]
pub(super) struct Commands {
    pub rows: Vec<Item>,
    /// An item of the open folder could be meant: they go under what is found.
    pub after: bool,
    /// A command with what it needs ("mkdir Reports"): nothing else is meant, so nothing is looked for.
    pub alone: bool,
}

fn row(title: String, detail: String, target: Target) -> Item {
    Item { target, title, detail, section: Section::Command, score: 0 }
}

fn does(title: String, detail: String, does: Does) -> Item {
    row(title, detail, Target::Command { does })
}

/// The name typed after "mkdir" or "touch", with `\` between folders. None when Windows takes no such name, or when it would leave the
/// folder.
fn new_name(typed: &str) -> Option<String> {
    let typed = typed.trim().trim_matches('"').replace('/', std::path::MAIN_SEPARATOR_STR);
    let mut parts = Vec::new();
    for part in Path::new(typed.trim_end_matches(std::path::MAIN_SEPARATOR)).components() {
        let Component::Normal(p) = part else { return None };
        let p = p.to_string_lossy();
        // (Windows drops spaces and dots at the end, and the item would then be looked for under a name it does not have)
        let p = p.trim().trim_end_matches(['.', ' ']);
        if p.is_empty() || p.contains(['<', '>', ':', '"', '|', '?', '*']) || p.contains(char::is_control) || (cfg!(windows) && rf_core::rename::is_device_name(p)) {
            return None;
        }
        parts.push(p.to_string());
    }
    (!parts.is_empty()).then(|| parts.join(std::path::MAIN_SEPARATOR_STR))
}

/// The commands: the word, what follows it (empty: nothing), and what it does.
pub(crate) fn list() -> [(&'static str, &'static str, &'static str); 9] {
    [
        ("..", "", t!("Üst klasör")),
        ("~", "", t!("Kullanıcı klasörü")),
        ("mkdir", t!("ad"), t!("Yeni klasör")),
        ("touch", t!("ad"), t!("Yeni dosya")),
        ("sel", "*.jpg", t!("Eşleşenleri seç")),
        ("cmd", "", t!("Burada terminal aç")),
        ("cmda", "", t!("Burada yönetici olarak terminal aç")),
        ("path", "", t!("Klasörün yolunu kopyala")),
        ("tab", "", t!("Bu klasörü yeni sekmede aç")),
    ]
}

/// Whether `query` begins with a command, so that its rows depend on the folder.
pub(super) fn names_one(query: &str) -> bool {
    let word = query.split_whitespace().next().unwrap_or_default();
    word == "?" || list().iter().any(|(w, ..)| w.eq_ignore_ascii_case(word))
}

/// The row of the command `word` with `text` after it; None when it is no command or cannot be done here.
fn command(word: &str, text: &str, here: Option<&Here>) -> Option<Item> {
    let (word, follows, says) = list().into_iter().find(|(w, ..)| *w == word)?;
    if follows.is_empty() && !text.is_empty() {
        return None;
    }
    if word == "~" {
        let path = PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?);
        return Some(row(says.into(), path.display().to_string(), Target::Path { path, dir: true }));
    }
    let here = here?;
    let folder = here.folder.clone();
    let place = folder.display().to_string();
    if word == ".." {
        let path = folder.parent()?.to_path_buf();
        return Some(row(says.into(), path.display().to_string(), Target::Path { path, dir: true }));
    }
    // (nothing of it works on an FTP server or in an archive as it does in a folder)
    if !crate::ctx_menu::can_open_terminal(&folder) {
        return None;
    }
    // (these two are for a folder rustyfiles shows)
    if here.outside && matches!(word, "sel" | "tab") {
        return None;
    }
    if !follows.is_empty() && text.is_empty() {
        return Some(does(format!("{word} {follows}"), says.into(), Does::Fill(format!("{word} "))));
    }
    Some(match word {
        "mkdir" | "touch" => {
            let name = new_name(text)?;
            // (said before Enter: nothing new is made then, and the item is only selected)
            let place = if folder.join(&name).exists() { format!("{}: {place}", t!("Zaten var")) } else { place };
            does(format!("{says}: {name}"), place, if word == "mkdir" { Does::NewFolder(name) } else { Does::NewFile(name) })
        }
        "sel" => does(format!("{says}: {text}"), format!("{} {}", matching(text, here), t!("öğe")), Does::Select(text.to_string())),
        "cmd" => does(says.into(), place, Does::Terminal { folder, admin: false }),
        "cmda" => does(says.into(), place, Does::Terminal { folder, admin: true }),
        "path" => does(says.into(), place, Does::CopyPath(folder)),
        _ => does(says.into(), place, Does::NewTab(folder)),
    })
}

fn matching(pattern: &str, here: &Here) -> usize {
    let is = rf_win::search::name_matcher(pattern);
    here.shown().filter(|e| is(&e.name)).count()
}

/// What `query` commands (looks at the disk: not on the interface's thread).
pub(super) fn found(query: &str, here: Option<&Here>) -> Commands {
    let typed = query.trim();
    if typed == "?" {
        let rows = list().into_iter().filter_map(|(word, follows, _)| {
            let mut row = command(word, "", here)?;
            if follows.is_empty() {
                (row.title, row.detail) = (word.to_string(), format!("{}: {}", row.title, row.detail));
            }
            Some(row)
        });
        return Commands { rows: rows.collect(), after: false, alone: true };
    }
    let (word, text) = typed.split_once(' ').unwrap_or((typed, ""));
    let Some(row) = command(&word.to_lowercase(), text.trim(), here) else { return Commands::default() };
    let q = fold(typed);
    let after = here.is_some_and(|h| h.shown().any(|e| fold(&e.name).starts_with(&q)));
    Commands { rows: vec![row], after, alone: !after && !text.trim().is_empty() }
}

/// The rows of the commands among those the search `found`.
pub(super) fn with(commands: Commands, mut found: Vec<Item>) -> Vec<Item> {
    found.retain(|i| !commands.rows.iter().any(|c| c.target.key() == i.target.key()));
    // (not under the web search, which is the last row always)
    let at = if commands.after { found.iter().position(|i| i.section == Section::Web).unwrap_or(found.len()) } else { 0 };
    found.splice(at..at, commands.rows);
    found
}

/// Does it, for the folder the search was opened from. (`Fill` is the search's own: it stays open.)
pub(super) fn run(what: Does, here: Option<&Here>, cx: &mut App) {
    match what {
        Does::Fill(_) => {}
        Does::Terminal { folder, admin: false } => crate::ctx_menu::open_terminal(folder),
        Does::Terminal { folder, admin: true } => crate::ctx_menu::open_terminal_admin(folder),
        Does::CopyPath(folder) => cx.write_to_clipboard(ClipboardItem::new_string(folder.display().to_string())),
        Does::NewFolder(name) if here.is_some_and(|h| h.outside) => crate::ops::make_outside(here.unwrap().folder.clone(), name, true, cx),
        Does::NewFile(name) if here.is_some_and(|h| h.outside) => crate::ops::make_outside(here.unwrap().folder.clone(), name, false, cx),
        Does::NewFolder(_) | Does::NewFile(_) | Does::Select(_) | Does::NewTab(_) => {
            // (the tab may have gone elsewhere meanwhile: then it is another folder that would get the item)
            let view = here.and_then(|h| h.view.upgrade()).filter(|v| here.is_some_and(|h| v.read(cx).location().path() == Some(h.folder.as_path())));
            let Some(view) = view else { return };
            view.update(cx, |v, cx| match what {
                Does::NewFolder(name) => v.make_named(name, true, cx),
                Does::NewFile(name) => v.make_named(name, false, cx),
                Does::Select(pattern) => {
                    let is = rf_win::search::name_matcher(&pattern);
                    let (entries, visible) = v.shown_entries();
                    let names = visible.iter().filter_map(|&i| entries.get(i as usize)).filter(|e| is(&e.name)).map(|e| e.name.to_string()).collect();
                    v.select_names_now(names, cx);
                }
                Does::NewTab(folder) => cx.emit(crate::folder_view::FolderEvent::OpenInNewTab(rf_core::Location::Path(folder))),
                _ => {}
            });
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    // (by name: `gpui::*` brings its own `test`)
    use super::{Commands, Does, Here, Item, Path, Section, Target, found, list, names_one, new_name, with};
    use gpui::WeakEntity;
    use std::sync::Arc;

    fn here(folder: &Path, names: &[&str]) -> Here {
        let entries: Vec<rf_core::Entry> = names.iter().map(|n| rf_core::Entry::new(n, rf_core::EntryKind::File, 0, 0, 0, 0)).collect();
        let visible = (0..entries.len() as u32).collect();
        Here { view: WeakEntity::new_invalid(), folder: folder.to_path_buf(), entries: Arc::new(entries), visible: Arc::new(visible), outside: false }
    }

    fn done(items: &[Item]) -> Vec<Does> {
        items.iter().filter_map(|i| match &i.target { Target::Command { does } => Some(does.clone()), _ => None }).collect()
    }

    #[test]
    fn what_is_in_the_open_folder_comes_first_and_once() {
        use super::super::{Ranking, search, search_here, place_below};
        use crate::settings::WebSearch;
        let folder = Path::new(r"C:\Demo\Open");
        let unused = Ranking::default();
        let mut open = here(folder, &["old budget.txt", "Budget.txt", "notes.txt"]);
        assert_eq!(search_here("budget", &open, false, &unused).iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Budget.txt", "old budget.txt"], "the nearest name first");
        assert_eq!(search_here("*.txt", &open, false, &unused).len(), 3);
        let found = search("budget", WebSearch::Google, false, false, false, None, Some(&open)).items;
        assert_eq!(found.iter().map(|i| i.section).take(2).collect::<Vec<_>>(), [Section::Here, Section::Here]);
        assert_eq!(found.last().map(|i| i.section), Some(Section::Web));
        assert!(search("budget", WebSearch::Google, false, false, false, None, None).items.iter().all(|i| i.section != Section::Here), "only when it is asked for");
        // (what the folder does not show is not offered from its listing)
        open.visible = Arc::new(vec![2]);
        assert!(search_here("budget", &open, false, &unused).is_empty());
        assert_eq!(place_below(folder, Path::new(r"c:\demo\open\A\B\x.txt")).as_deref(), Some(r"A\B"));
        assert!(place_below(folder, &folder.join("x.txt")).is_none() && place_below(folder, folder).is_none());
    }

    #[test]
    fn a_command_never_stands_before_a_file_of_that_name() {
        let temp = std::env::temp_dir();
        let free = found("path", Some(&here(&temp, &["a.txt"])));
        assert_eq!((done(&free.rows), free.after), (vec![Does::CopyPath(temp.clone())], false));
        assert!(found("path", Some(&here(&temp, &["Path.txt"]))).after);
        let named = found("mkdir a", Some(&here(&temp, &["mkdir a.txt"])));
        assert!(named.after && !named.alone, "the file is still looked for");
        // no folder, no command for it
        assert!(found("mkdir a", None).rows.is_empty() && found("mkdirs a", Some(&here(&temp, &[]))).rows.is_empty());
    }

    #[test]
    fn the_rows_go_where_they_belong() {
        let item = |title: &str, section| Item { target: Target::Calc { result: title.into() }, title: title.into(), detail: String::new(), section, score: 0 };
        let titles = |after| {
            let commands = Commands { rows: vec![item("command", Section::Command)], after, alone: false };
            with(commands, vec![item("file", Section::Files), item("web", Section::Web)]).into_iter().map(|i| i.title).collect::<Vec<_>>()
        };
        assert_eq!(titles(false), ["command", "file", "web"]);
        assert_eq!(titles(true), ["file", "command", "web"]);
    }

    #[test]
    fn commands_take_what_follows_them() {
        let temp = std::env::temp_dir();
        let here = here(&temp, &["a.jpg", "b.JPG", "c.txt"]);
        let does = |q: &str| done(&found(q, Some(&here)).rows);
        assert_eq!(does("mkdir"), [Does::Fill("mkdir ".into())]);
        assert_eq!(does("MkDir New reports"), [Does::NewFolder("New reports".into())]);
        assert_eq!(does(r"mkdir a\b\c"), [Does::NewFolder(r"a\b\c".into())]);
        assert_eq!(does("touch notes.md"), [Does::NewFile("notes.md".into())]);
        assert_eq!(found("sel *.jpg", Some(&here)).rows[0].detail.split(' ').next(), Some("2"));
        assert!(does("cmd now").is_empty() && does("mkdir a:b").is_empty());
        assert_eq!(found("..", Some(&here)).rows[0].target, Target::Path { path: temp.parent().unwrap().into(), dir: true });
        assert_eq!(found("?", Some(&here)).rows.len(), list().len());
    }

    #[test]
    fn on_the_desktop_only_what_needs_no_rustyfiles_window_is_offered() {
        let temp = std::env::temp_dir();
        let desktop = Here { outside: true, ..here(&temp, &["a.jpg"]) };
        let does = |q: &str| done(&found(q, Some(&desktop)).rows);
        assert_eq!(does("mkdir Reports"), [Does::NewFolder("Reports".into())]);
        assert_eq!(found("mkdir Reports", Some(&desktop)).rows[0].detail, temp.display().to_string(), "the place is said before Enter");
        assert!(does("sel *.jpg").is_empty() && does("tab").is_empty());
        assert_eq!(found("?", Some(&desktop)).rows.len(), list().len() - 2);
        assert!(names_one("MKDIR a") && names_one("?") && !names_one("mkdirs a") && !names_one(""), "only these wait for the folder");
    }

    #[test]
    fn a_new_name_stays_in_the_folder_and_is_one_windows_takes() {
        assert_eq!(new_name(r#" "2026/Invoices\May" "#).as_deref(), Some(r"2026\Invoices\May"));
        assert_eq!(new_name("notes. ").as_deref(), Some("notes"));
        for bad in ["", "..", r"..\x", r"C:\x", r"\x", "a?b", "a|b", "...", "con", "a/NUL.txt", "Com1"] {
            assert_eq!(new_name(bad), None, "{bad:?}");
        }
    }
}
