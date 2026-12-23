use gpui::{App, Entity, Window};
use rf_ui::input::InputState;
pub use rf_ui::input::{first_strong_is_rtl, has_rtl};

pub fn display_text(text: &str) -> String {
    if text.starts_with('\u{2067}') && text.ends_with('\u{2069}') {
        return text.to_owned();
    }
    if first_strong_is_rtl(text) {
        format!("\u{2067}{text}\u{2069}")
    } else {
        text.to_owned()
    }
}

/// The text a rename box holds for `name` and the byte offset of the name inside it. The box holds the same isolate the
/// committed row shows the name in. Without it a Persian name put its Latin extension on the left in the box and on the
/// right in the row. Every F2 flipped the name. (issue 3527)
pub fn edit_text(name: &str) -> (String, usize) {
    // The box always adds its own pair around a right-to-left name, even when the name carries a pair of its own:
    // that is what lets strip_edit_marks take out exactly the pair added here and leave the name's own marks alone.
    if first_strong_is_rtl(name) {
        (format!("\u{2067}{name}\u{2069}"), '\u{2067}'.len_utf8())
    } else {
        (name.to_owned(), 0)
    }
}

/// `text` from a rename box with the isolate pair of [`edit_text`] taken out. The pair guides the layout only and
/// must never reach the file name itself; isolate marks that are part of the name stay.
pub fn strip_edit_marks(text: &str) -> String {
    let mut name = text.to_owned();
    for at in box_marks(text).into_iter().rev() {
        name.remove(at);
    }
    name
}

/// Byte offsets, in order, of the marks in `text` that are the box's own.
fn box_marks(text: &str) -> Vec<usize> {
    let last = text.len().saturating_sub('\u{2069}'.len_utf8());
    if text.starts_with('\u{2067}') && text.ends_with('\u{2069}') {
        return vec![0, last];
    }
    // End or Home puts the caret outside the pair, and what is typed there lands beyond a mark. The pair still is the
    // box's: it holds a right to left text and one of its marks is still at its edge of the box. Left in, both marks
    // went into the file name. (issue 4751)
    let mut open = Vec::new();
    for (at, c) in text.char_indices() {
        match c {
            '\u{2066}' | '\u{2067}' | '\u{2068}' => open.push((at, c)),
            '\u{2069}' => {
                let Some((from, mark)) = open.pop() else { continue };
                if mark != '\u{2067}' || !first_strong_is_rtl(&text[from + mark.len_utf8()..at]) {
                    continue;
                }
                // a name's own pair at its end, such as after "clip ", stands behind a space: nothing typed at Home does
                let before = &text[..from];
                let own_tail = before.ends_with(char::is_whitespace) && !before.trim().is_empty();
                if from == 0 || (at == last && !own_tail) {
                    return vec![from, at];
                }
            }
            _ => {}
        }
    }
    // The pair is broken: an edit took one of the box's two marks out (End, then Backspace, deletes the closing one and nothing
    // on the screen changes). The half that is left is still the box's and must not reach the name. It is told from a mark of
    // the name's own by having no partner: an opening mark at the very start of a text with more openers than closers, or a
    // closing mark at the very end of one with more closers than openers.
    let opens = text.chars().filter(|c| matches!(c, '\u{2066}' | '\u{2067}' | '\u{2068}')).count();
    let closes = text.chars().filter(|c| *c == '\u{2069}').count();
    if opens > closes && text.starts_with('\u{2067}') {
        return vec![0];
    }
    if closes > opens && text.ends_with('\u{2069}') {
        return vec![last];
    }
    Vec::new()
}

/// Puts the isolate of [`edit_text`] back around a rename box text that an edit left without it. Typing a Persian name
/// over a Latin stem is that edit. The selection keeps its place in the name. (issue 3527)
pub fn keep_edit_isolate(state: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let val = state.read(cx).value();
    let plain = strip_edit_marks(&val);
    let (shown, offset) = edit_text(&plain);
    if shown == val.as_str() {
        return;
    }
    let range = state.read(cx).selected_range();
    let reversed = state.read(cx).is_selection_reversed();
    // the caret keeps its place in the name, so one that stood outside the pair comes back inside it
    let marks = box_marks(&val);
    let at = |i: usize| {
        let gone: usize = marks.iter().filter(|&&m| m < i).count() * '\u{2069}'.len_utf8();
        (i.saturating_sub(gone) + offset).min(shown.len())
    };
    let range = at(range.start)..at(range.end);
    state.update(cx, |s, cx| {
        s.set_value(shown, window, cx);
        s.set_selected_range_with_direction(range, reversed, cx);
    });
}

/// The drive card capacity line with its free word between the two sizes. The line opens with the free size and its Latin unit is the first strong character. A plain line is then laid out left to right and the Arabic free word pulls the number and unit pairs apart. Each pair keeps its own left to right isolate here. The whole line takes a right to left isolate when the free word needs one so it reads in Arabic order. (issue 2588)
pub fn capacity_line(free: &str, free_word: &str, total: &str) -> String {
    if has_rtl(free_word) {
        format!("\u{2067}\u{2066}{free}\u{2069} {free_word} / \u{2066}{total}\u{2069}\u{2069}")
    } else {
        format!("{free} {free_word} / {total}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolates_only_rtl_first_strong_display_text() {
        assert_eq!(display_text("سلام"), "\u{2067}سلام\u{2069}");
        assert_eq!(display_text("\u{2067}سلام\u{2069}"), "\u{2067}سلام\u{2069}");
        assert_eq!(display_text("Folder سلام"), "Folder سلام");
        assert_eq!(display_text("123 سلام"), "\u{2067}123 سلام\u{2069}");
    }

    #[test]
    fn a_rename_box_holds_the_row_isolate_and_gives_the_name_back() {
        let (shown, offset) = edit_text("سلام.mp4");
        assert_eq!(shown, "\u{2067}سلام.mp4\u{2069}");
        assert_eq!(offset, 3);
        assert_eq!(strip_edit_marks(&shown), "سلام.mp4");
        let (shown, offset) = edit_text("clip.mp4");
        assert_eq!((shown.as_str(), offset), ("clip.mp4", 0));
        assert_eq!(strip_edit_marks(&shown), "clip.mp4");
    }

    #[test]
    fn a_rename_box_gives_back_a_name_with_its_own_isolate_marks() {
        // F2 then Enter without typing must not rename the file: only the pair the box added comes out,
        // the marks that are part of the name itself stay, wherever they sit in it
        for name in [
            "\u{2067}سلام\u{2069}.mp4",
            "سلام \u{2066}clip\u{2069}.mp4",
            "clip \u{2067}سلام\u{2069}.mp4",
            "\u{2066}clip\u{2069}.mp4",
        ] {
            let (shown, _) = edit_text(name);
            assert_eq!(strip_edit_marks(&shown), name, "{name:?}");
        }
    }

    #[test]
    fn half_of_the_boxes_pair_never_reaches_the_name() {
        // End, then Backspace: the closing mark is gone and the box looks the same. Enter must not leave the opening one in the name.
        assert_eq!(strip_edit_marks("\u{2067}سلام.mp4"), "سلام.mp4");
        // Home, then Delete: the opening mark is gone
        assert_eq!(strip_edit_marks("سلام.mp4\u{2069}"), "سلام.mp4");
        // the same with a name that has a pair of its own: only the box's half goes
        assert_eq!(strip_edit_marks("\u{2067}سلام \u{2066}clip\u{2069}.mp4"), "سلام \u{2066}clip\u{2069}.mp4");
        // and a text the box never wrapped is left as it is
        assert_eq!(strip_edit_marks("clip.mp4"), "clip.mp4");
        assert_eq!(strip_edit_marks("clip \u{2067}سلام\u{2069}.mp4"), "clip \u{2067}سلام\u{2069}.mp4");
    }

    #[test]
    fn text_typed_outside_the_boxes_pair_does_not_save_the_marks() {
        // F2, End, "1" (issue 4751)
        assert_eq!(strip_edit_marks("\u{2067}ملف.txt\u{2069}1"), "ملف.txt1");
        // F2, Home, "x" and Home, space
        assert_eq!(strip_edit_marks("x\u{2067}ملف.txt\u{2069}"), "xملف.txt");
        assert_eq!(strip_edit_marks(" \u{2067}ملف.txt\u{2069}"), " ملف.txt");
        // a name that ends in a pair of its own keeps it
        assert_eq!(strip_edit_marks("clip \u{2067}سلام\u{2069}"), "clip \u{2067}سلام\u{2069}");
    }

    #[test]
    fn a_capacity_line_keeps_each_size_with_its_unit_in_arabic() {
        assert_eq!(capacity_line("120 GB", "فارغ", "1.00 TB"), "\u{2067}\u{2066}120 GB\u{2069} فارغ / \u{2066}1.00 TB\u{2069}\u{2069}");
        assert_eq!(capacity_line("120 GB", "free", "1.00 TB"), "120 GB free / 1.00 TB");
    }
}
