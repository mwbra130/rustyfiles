//! "New › Folders from a list…": a box for names, one per line, that makes a folder of each (issue 2428: "create multiple folders
//! ... one name per line, that way you can create folder names with spacing").

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rf_ui::input::InputState;
use gpui::*;
use rf_core::rename::RenameError;

use crate::prompt::{Body, Button, Kind};
use crate::t;
use crate::theme::Palette;

/// Why a list of lines makes no folders.
#[derive(Debug, PartialEq)]
pub(crate) enum ListError {
    /// No line has a name in it.
    Empty,
    /// This line (as typed, without its edges) is no folder name Windows takes.
    Bad(String, RenameError),
}

/// The folder names a text stands for: one per line, a line's edges trimmed, empty lines left out, and a name given twice (Windows'
/// names ignore case) made once. The first line that is no name stops it, so that nothing is made from a list with a mistake in it.
/// Pure.
pub(crate) fn names_from_text(text: &str) -> Result<Vec<String>, ListError> {
    let mut names: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        rf_core::rename::validate(name).map_err(|e| ListError::Bad(name.to_string(), e))?;
        if seen.insert(name.to_lowercase()) {
            names.push(name.to_string());
        }
    }
    if names.is_empty() { Err(ListError::Empty) } else { Ok(names) }
}

fn say(e: &ListError) -> String {
    match e {
        ListError::Empty => t!("Her satıra bir klasör adı yazın.").to_string(),
        ListError::Bad(name, why) => format!("{name}: {why}"),
    }
}

/// The dialog's own box: a text area for the names.
struct Names {
    names: Entity<InputState>,
}

impl Render for Names {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::text_menu::textarea(&self.names, &Palette::for_window(window), None)
    }
}

/// Opens the dialog for the folder `dir`; `done` is told when the folders are made (the list is read again).
pub(crate) fn show(dir: PathBuf, done: Rc<dyn Fn(&mut App)>, window: &mut Window, cx: &mut App) {
    let names: Rc<std::cell::RefCell<Option<Entity<InputState>>>> = Rc::default();
    let made = names.clone();
    let body: crate::prompt::MakeBody = Box::new(move |_submit, window, cx| {
        let state = cx.new(|cx| InputState::new(window, cx).rows(8).placeholder(t!("Her satıra bir ad")));
        let handle = state.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        *made.borrow_mut() = Some(state.clone());
        let view = cx.new(|_| Names { names: state.clone() });
        let (keys, enter) = (state.clone(), state);
        Body {
            view: view.into(),
            has_keys: Rc::new(move |window: &Window, cx: &App| keys.read(cx).focus_handle(cx).is_focused(window)),
            enter: Rc::new(move |_first: bool, window: &mut Window, cx: &mut App| {
                let handle = enter.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }),
        }
    });
    let shown = rf_core::history::display_name(&dir);
    let create = Button::new(t!("Oluştur"), Kind::Primary, move |_, _, cx| {
        let Some(state) = names.borrow().clone() else { return Ok(()) };
        let text = state.read(cx).value().to_string();
        let list = names_from_text(&text).map_err(|e| say(&e))?;
        make(dir.clone(), list, done.clone(), cx);
        Ok(())
    });
    crate::prompt::show_form(t!("Listeden klasörler"), Some(t!("Klasörler burada oluşturulur: {dir}").replace("{dir}", &shown)), body, vec![create, Button::cancel()], window, cx);
}

/// Makes the folders in `dir` on a worker (a name already taken gets " (2)", as New folder does), then one Ctrl+Z takes them all away.
fn make(dir: PathBuf, list: Vec<String>, done: Rc<dyn Fn(&mut App)>, cx: &mut App) {
    let made: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let (work_made, end_made) = (made.clone(), made);
    crate::status_center::start_with(
        cx,
        t!("Yeni klasörler").to_string(),
        move |_| {
            for name in &list {
                let path = rf_win::fileops::new_folder(&dir, name)?;
                work_made.lock().unwrap().push(path);
            }
            Ok(true)
        },
        Some(Box::new(move |_, cx| {
            let paths = std::mem::take(&mut *end_made.lock().unwrap());
            if !paths.is_empty() {
                crate::undo::push(crate::undo::UndoOp::CreatedAll { paths });
            }
            done(cx);
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::{ListError, names_from_text};
    use rf_core::rename::RenameError;

    /// Issue 2428: one name per line, so a name may have spaces; the edges of a line and empty lines are no part of a name.
    #[test]
    fn each_line_is_a_name_with_its_spaces_and_without_its_edges() {
        assert_eq!(names_from_text("Photos 2026\n  Tax papers  \r\n\n\nReceipts\n"), Ok(vec!["Photos 2026".into(), "Tax papers".into(), "Receipts".into()]));
        assert_eq!(names_from_text("one"), Ok(vec!["one".into()]));
    }

    /// A name given twice is made once, whatever the case (Windows' names ignore it); the first spelling stays.
    #[test]
    fn a_name_given_twice_is_made_once() {
        assert_eq!(names_from_text("Music\nmusic\nMUSIC\nVideos"), Ok(vec!["Music".into(), "Videos".into()]));
    }

    #[test]
    fn repeated_names_keep_their_first_spelling_and_place_in_the_list() {
        let names = names_from_text(" Été \r\nTwo\nÉTÉ\nİ\ntwo\ni\u{307}\nLast").unwrap();
        assert_eq!(names, ["Été", "Two", "İ", "Last"]);
    }

    #[test]
    fn even_a_repeated_name_must_fit() {
        // These lines have the same lowercase form, but only the first fits in 255 UTF-16 units.
        let long = "i\u{307}".repeat(128);
        let list = format!("{}\n{long}\nCON", "İ".repeat(128));
        assert_eq!(names_from_text(&list), Err(ListError::Bad(long, RenameError::TooLong)));
    }

    /// Nothing is made from a list with a name Windows refuses; the answer names the line.
    #[test]
    fn a_list_with_a_bad_name_makes_nothing() {
        assert_eq!(names_from_text("fine\na/b\nalso fine"), Err(ListError::Bad("a/b".into(), RenameError::InvalidChars)));
        assert_eq!(names_from_text("CON"), Err(ListError::Bad("CON".into(), RenameError::Reserved)));
        assert_eq!(names_from_text("dots..."), Err(ListError::Bad("dots...".into(), RenameError::TrailingDotSpace)));
    }

    #[test]
    fn a_list_without_a_name_is_empty() {
        assert_eq!(names_from_text(""), Err(ListError::Empty));
        assert_eq!(names_from_text("  \n\t\n"), Err(ListError::Empty));
    }
}
