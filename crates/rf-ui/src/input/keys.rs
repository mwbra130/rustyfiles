use super::{InputEvent, InputState, Rows, visual::{self, VisualDirection}};
use gpui::{ClipboardItem, Context, EntityInputHandler, KeyBinding, Window};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

gpui::actions!(rf_field, [NextField, PreviousField]);

// Menus and keys go through the same permission checks, even for a password
// revealed and hidden again while the menu is open.
#[derive(Clone, Copy, PartialEq, gpui::Action)]
#[action(namespace = rf_field, no_json)]
pub enum Edit {
    Copy, Cut, Paste, SelectAll, Undo, Redo, Escape, AddAbove, AddBelow,
    Delete { back: bool, word: bool },
    CutOrDelete,
    Enter { secondary: bool, shift: bool },
    Move { key: &'static str, extend: bool },
}

pub(crate) fn bindings() -> impl Iterator<Item = KeyBinding> {
    use Edit::*;
    let field = Some("RfField");
    let shortcuts = [
        KeyBinding::new("tab", NextField, field),
        KeyBinding::new("shift-tab", PreviousField, field),
        KeyBinding::new("enter", Enter { secondary: false, shift: false }, field),
        KeyBinding::new("shift-enter", Enter { secondary: false, shift: true }, field),
        KeyBinding::new("ctrl-enter", Enter { secondary: true, shift: false }, field),
        KeyBinding::new("escape", Escape, field),
        KeyBinding::new("ctrl-alt-up", AddAbove, field),
        KeyBinding::new("ctrl-alt-down", AddBelow, field),
        KeyBinding::new("shift-alt-left", Move { key: "left", extend: true }, field),
        KeyBinding::new("shift-alt-right", Move { key: "right", extend: true }, field),
        KeyBinding::new("ctrl-a", SelectAll, field),
        KeyBinding::new("ctrl-c", Copy, field),
        KeyBinding::new("ctrl-x", Cut, field),
        KeyBinding::new("ctrl-v", Paste, field),
        // Keep both Windows clipboard chords in the field instead of the file list (issue 2037).
        KeyBinding::new("ctrl-insert", Copy, field),
        KeyBinding::new("shift-insert", Paste, field),
        // Undo's old key, as Shift+Delete below is Cut's (discussion 1179). Not on a Mac, where these two delete.
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-backspace", Undo, field),
        KeyBinding::new("ctrl-z", Undo, field),
        KeyBinding::new("ctrl-y", Redo, field),
        KeyBinding::new("ctrl-shift-z", Redo, field),
    ];
    let deletions = [
        ("backspace", "shift-backspace", "ctrl-backspace", true),
        ("delete", "shift-delete", "ctrl-delete", false),
    ].into_iter().flat_map(move |(key, shift, ctrl, back)| {
        [
            KeyBinding::new(key, Delete { back, word: false }, field),
            KeyBinding::new(shift, if back || cfg!(target_os = "macos") { Delete { back, word: false } } else { CutOrDelete }, field),
            KeyBinding::new(ctrl, Delete { back, word: true }, field),
        ]
    });
    let movements = [
        ("left", "shift-left"), ("right", "shift-right"), ("up", "shift-up"), ("down", "shift-down"),
        ("pageup", "shift-pageup"), ("pagedown", "shift-pagedown"), ("home", "shift-home"), ("end", "shift-end"),
        ("ctrl-home", "ctrl-shift-home"), ("ctrl-end", "ctrl-shift-end"),
        ("ctrl-left", "ctrl-shift-left"), ("ctrl-right", "ctrl-shift-right"),
    ].into_iter().flat_map(move |(key, shift)| {
        [
            KeyBinding::new(key, Move { key, extend: false }, field),
            KeyBinding::new(shift, Move { key, extend: true }, field),
        ]
    });
    shortcuts.into_iter().chain(deletions).chain(movements)
}

pub fn step(text: &str, at: usize, back: bool, word: bool) -> usize {
    if back {
        if word {
            text[..at].split_word_bound_indices().rev().find(|(_, s)| !s.trim().is_empty()).map_or(0, |(i, _)| i)
        } else {
            text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
        }
    } else if word {
        text[at..].split_word_bound_indices().find(|(_, s)| !s.trim().is_empty()).map_or(text.len(), |(i, s)| at + i + s.len())
    } else {
        at + text[at..].graphemes(true).next().map_or(0, str::len)
    }
}

pub fn word_at(text: &str, at: usize) -> Range<usize> {
    text.split_word_bound_indices().find(|(i, s)| i + s.len() > at.min(text.len().saturating_sub(1)))
        .map_or(0..0, |(i, s)| i..i + s.len())
}

fn newline(rows: Option<Rows>, secondary: bool) -> bool {
    !secondary && matches!(rows, Some(Rows::List { .. }))
}

impl InputState {
    pub(super) fn command(&mut self, command: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        use Edit::*;
        let mut range = self.selected_range();
        match *command {
            Escape => {
                if self.value.extra.take().is_some() {
                    cx.notify();
                } else if self.composition.is_some() {
                    self.unmark_text(window, cx);
                } else {
                    cx.propagate();
                }
            }
            AddAbove | AddBelow => {
                if self.rows.is_none() { cx.propagate(); return; }
                self.add_carets(None, *command == AddAbove, window, cx);
            }
            Copy | Cut => {
                if self.masked { return; }
                if self.value.extra.is_some() {
                    let text = self.value.copied();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        if *command == Cut { self.batch("", false, None, window, cx); }
                    }
                    return;
                }
                if range.is_empty() { return; }
                cx.write_to_clipboard(ClipboardItem::new_string(self.value.text[range.clone()].to_string()));
                if *command == Cut { self.edit(range, "", false, window, cx); }
            }
            Paste => {
                if let Some(item) = cx.read_from_clipboard() { self.paste(item, window, cx); }
            }
            SelectAll => self.select_all(window, cx),
            Undo | Redo => self.history(*command == Redo, window, cx),
            // Shift+Delete cuts what is selected. With nothing to cut it deletes the next character, and it never copies from a password.
            CutOrDelete => {
                let cuts = !self.masked && if self.value.extra.is_some() { !self.value.copied().is_empty() } else { !range.is_empty() };
                self.command(if cuts { &Cut } else { &Delete { back: false, word: false } }, window, cx);
            }
            Delete { back, word } => {
                if self.value.extra.is_some() {
                    self.batch("", false, Some((back, word)), window, cx);
                    return;
                }
                if range.is_empty() {
                    let other = step(&self.value.text, self.cursor(), back, word);
                    range = other.min(self.cursor())..other.max(self.cursor());
                }
                if !range.is_empty() { self.edit(range, "", false, window, cx); }
            }
            Enter { secondary, shift } => {
                if self.composition.is_some() {
                    self.unmark_text(window, cx);
                    return;
                }
                if newline(self.rows, secondary) {
                    if self.value.extra.is_some() {
                        self.batch("\n", false, None, window, cx);
                    } else {
                        self.edit(range, "\n", false, window, cx);
                    }
                } else {
                    self.typing = None;
                    cx.propagate();
                }
                cx.emit(InputEvent::PressEnter { secondary, shift });
            }
            Move { key, extend } => {
                if self.rows.is_none() && matches!(key, "up" | "down" | "pageup" | "pagedown") {
                    cx.propagate();
                    return;
                }
                let extra = self.value.extra.as_ref().map(|items| items.iter().map(|&(a, b)| {
                    let (a, b, _, _) = self.moved(a, b, key, extend, None);
                    (a, b)
                }).collect());
                let (a, b, goal, upstream) = self.moved(self.value.anchor, self.cursor(), key, extend, self.goal_x);
                self.set_selected_range_with_direction(a.min(b)..a.max(b), b < a, cx);
                if let Some(extra) = extra { self.value.set_extra(extra); }
                self.goal_x = goal;
                if upstream && let Some(l) = &mut self.layout { l.set_upstream(Some(b)); }
                window.notify_text_selection_changed(&self.focus);
            }
        }
    }

    /// Whether → still does something in this field: it moves the caret or lets go of a selection. At the end of the text it does
    /// neither, and a view may use the key for something else. (In a right-to-left text that is the right edge, where the text begins.)
    pub fn right_moves(&self) -> bool {
        moves_right(&self.value.text, self.path(), self.value.range(), self.cursor())
    }

    /// The caret's places from left to right: as drawn, or worked out from the text before it is.
    fn path(&self) -> &[usize] {
        if self.masked { return &[]; }
        self.layout.as_ref().and_then(|l| l.path())
            .unwrap_or_else(|| self.visual_path.get_or_init(|| visual::path(&self.value.text)))
    }

    fn moved(&self, anchor: usize, head: usize, key: &str, extend: bool, goal: Option<gpui::Pixels>) -> (usize, usize, Option<gpui::Pixels>, bool) {
        let range = anchor.min(head)..anchor.max(head);
        let mut column = None;
        let mut upstream = key == "end";
        let next = match key {
            "left" | "right" => {
                let left = key == "left";
                let dir = if left { VisualDirection::Left } else { VisualDirection::Right };
                let path = self.path();
                if !path.is_empty() {
                    // Ctrl+End can leave the caret on the far side of a mark, which is the same place on the screen
                    let near = |at: usize| path.iter().copied().min_by_key(|p| p.abs_diff(at)).unwrap_or(at);
                    let (anchor, head) = (near(anchor), near(head));
                    let range = anchor.min(head)..anchor.max(head);
                    let (r, reversed) = visual::move_on_path(path, range, head, head < anchor, dir, extend);
                    return if reversed { (r.end, r.start, None, false) } else { (r.start, r.end, None, false) };
                }
                if !extend && !range.is_empty() {
                    if left { range.start } else { range.end }
                } else {
                    step(&self.value.text, head, left, false)
                }
            }
            "ctrl-left" | "ctrl-right" => step(&self.value.text, head, key == "ctrl-left", true),
            "ctrl-home" => 0,
            "ctrl-end" => self.value.text.len(),
            "home" | "end" => self.layout.as_ref().map_or_else(
                || if key == "home" { 0 } else { self.value.text.len() },
                |l| l.edge(head, key == "home")),
            _ => {
                let Some(l) = self.layout.as_ref() else { return (anchor, head, goal, false) };
                let (index, x, at_end) = l.vertical(head, goal, key);
                upstream = at_end;
                column = Some(x);
                index
            }
        };
        (if extend { anchor } else { next }, next, column, upstream)
    }

    pub(super) fn move_head(&mut self, next: usize, y: gpui::Pixels, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let upstream = self.layout.as_ref().is_some_and(|l| l.at_row_end(next, y));
        let anchor = if extend { self.value.anchor } else { next };
        self.set_selected_range_with_direction(anchor.min(next)..anchor.max(next), next < anchor, cx);
        if upstream && let Some(l) = &mut self.layout { l.set_upstream(Some(next)); }
        window.notify_text_selection_changed(&self.focus);
    }
}

/// See [`InputState::right_moves`]. `path`: the caret's places from left to right, empty for a text without right-to-left letters.
fn moves_right(text: &str, path: &[usize], range: std::ops::Range<usize>, head: usize) -> bool {
    if !range.is_empty() {
        true
    } else if path.is_empty() {
        head < text.len()
    } else {
        visual::move_on_path(path, range, head, false, VisualDirection::Right, false).0 != (head..head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_is_free_only_where_the_caret_has_nowhere_to_go() {
        let free = |text: &str, range: std::ops::Range<usize>, head| !super::moves_right(text, &super::visual::path(text), range, head);
        assert!(free("", 0..0, 0), "an empty box");
        assert!(free("chrome", 6..6, 6), "after the last letter");
        assert!(!free("chrome", 0..0, 0), "after Home");
        assert!(!free("chrome", 5..5, 5), "after Left");
        assert!(!free("chrome", 0..6, 6), "a selection is let go first");
        // right to left: the text begins at the right edge
        assert!(!free("ابت", 6..6, 6));
        assert!(free("ابت", 0..0, 0));
    }

    #[test]
    fn arrows_and_delete_step_over_whole_graphemes() {
        let s = "e\u{301}👩‍💻";
        assert_eq!(step(s, 0, false, false), 3);
        assert_eq!(step(s, s.len(), true, false), 3);
        assert_eq!(step("one  two", 5, true, true), 0);
        assert_eq!(step("one  two", 3, false, true), 8);
        assert_eq!(word_at("a 猫", 5), 2..5);
    }

    #[test]
    fn enter_submits_a_name_and_adds_a_row_to_a_list() {
        let names = Some(Rows::List { min: 8, max: 8 });
        assert!(!newline(None, false));
        assert!(!newline(Some(Rows::Name { max: 3 }), false));
        assert!(newline(names, false));
        assert!(!newline(names, true));
    }
}
