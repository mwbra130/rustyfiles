//! Keep the text commands in the app's language and return focus to the field
//! before dispatching them, including during inline rename (issue 628).

use rf_ui::{Icon, IconName as L, tokens::{icon, input as field}};
use rf_ui::input::{Input, InputState, Edit, Textarea};
use gpui::*;

use crate::fluent_menu::{Item, Menu, MenuIcon};
use crate::t;
use crate::theme::Palette;

pub fn input(state: &Entity<InputState>) -> Input {
    Input::new(state, show_at)
}

fn search_field(state: &Entity<InputState>, p: &Palette) -> Input {
    input(state)
        .prefix(Icon::new(L::Search).size(icon::SM).text_color(p.text_secondary))
        .clear_button(t!("Temizle"))
}

pub(crate) fn search(state: &Entity<InputState>, p: &Palette) -> Input {
    search_field(state, p).form(p.hover)
}

/// The same box moves between the page and the command bar.
pub(crate) fn bin_search(state: &Entity<InputState>, p: &Palette) -> Input {
    search_field(state, p).filled(field::TOOLBAR_HEIGHT, p.hover).w(px(220.))
}

pub(crate) fn palette_input(state: &Entity<InputState>, p: &Palette, symbol: L) -> Input {
    input(state).filled(field::PALETTE_HEIGHT, p.hover)
        .prefix(Icon::new(symbol).size(icon::SM).text_color(p.text_secondary))
}

pub(crate) fn textarea(state: &Entity<InputState>, p: &Palette, border: Option<Hsla>) -> Textarea {
    Textarea::dialog(state, show_at, p.content_bg, border)
}

pub(crate) fn rename_area(name: String, window: &mut Window, cx: &mut Context<InputState>) -> InputState {
    InputState::new(window, cx)
        .wrapped_name(crate::folder_view::grid_rename_max_rows())
        .default_value(name)
}

/// What the menu offers for a box: whether it can be changed, and whether it has a selection that may be copied.
fn offers(editable: bool, masked: bool, selected: bool) -> (bool, bool, bool) {
    let copy = selected && !masked;
    (copy && editable, copy, editable)
}

pub(crate) fn show_at(state: &Entity<InputState>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let s = state.read(cx);
    let (cut, copy, paste) = offers(true, s.is_masked(), !s.selected_range().is_empty());
    // each command goes to the box itself: it takes the keyboard back first (the menu had it)
    let act = |action: Edit| {
        let st = state.clone();
        move |window: &mut Window, cx: &mut App| {
            st.update(cx, |s, cx| s.focus(window, cx));
            window.dispatch_action(Box::new(action), cx);
        }
    };
    let items = vec![
        Item::action(t!("Kes"), MenuIcon::Lucide(L::Scissors), act(Edit::Cut)).hint("Ctrl+X").enabled(cut),
        Item::action(t!("Kopyala"), MenuIcon::Lucide(L::Copy), act(Edit::Copy)).hint("Ctrl+C").enabled(copy),
        Item::action(t!("Yapıştır"), MenuIcon::Lucide(L::ClipboardPaste), act(Edit::Paste)).hint("Ctrl+V").enabled(paste),
        Item::Separator,
        Item::action(t!("Tümünü seç"), MenuIcon::None, act(Edit::SelectAll)).hint("Ctrl+A"),
    ];
    crate::fluent_menu::show(Menu { quick: Vec::new(), items }, at, window, cx);
}

#[cfg(test)]
mod tests {
    use super::offers;

    #[test]
    fn a_selection_is_cut_and_copied_where_the_box_allows_it() {
        assert_eq!(offers(true, false, true), (true, true, true));
        assert_eq!(offers(true, false, false), (false, false, true), "nothing selected: paste only");
        assert_eq!(offers(false, false, true), (false, true, false), "read-only: copy only");
        assert_eq!(offers(true, true, true), (false, false, true), "a hidden password is never copied out");
    }
}
