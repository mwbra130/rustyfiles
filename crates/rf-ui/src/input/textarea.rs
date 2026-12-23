//! A list accepts hard breaks. An inline name only wraps to fit the tile (issue 1700).

use super::{InputState, Menu, field::frame};
use crate::{Theme, size::RenameSize, tokens::{BORDER, input, radius, space, typography}};
use gpui::{App, Entity, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, RenderOnce, Styled, Window};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(super) enum Rows {
    List { min: usize, max: usize },
    Name { max: usize },
}

impl Rows {
    pub(super) fn limits(self) -> (usize, usize) {
        let (min, max) = match self {
            Self::List { min, max } => (min.max(1), max),
            Self::Name { max } => (1, max),
        };
        (min, max.max(min))
    }
}

impl InputState {
    pub fn rows(self, count: usize) -> Self { self.auto_grow(count, count) }

    pub fn auto_grow(mut self, min: usize, max: usize) -> Self {
        self.rows = Some(Rows::List { min, max });
        self
    }

    pub fn wrapped_name(mut self, max: usize) -> Self {
        self.rows = Some(Rows::Name { max });
        self
    }
}

enum Surface {
    Dialog { background: Hsla, border: Option<Hsla> },
    Rename { size: RenameSize, tile_line: Option<Pixels>, lift: Pixels },
}

#[derive(IntoElement)]
pub struct Textarea {
    state: Entity<InputState>,
    menu: Menu,
    surface: Surface,
}

impl Textarea {
    /// Validation can pin the outline while the user corrects a list.
    pub fn dialog(state: &Entity<InputState>, menu: Menu, background: Hsla, border: Option<Hsla>) -> Self {
        Self { state: state.clone(), menu, surface: Surface::Dialog { background, border } }
    }

    pub fn rename(state: &Entity<InputState>, menu: Menu, size: RenameSize, tile_line: Option<Pixels>, lift: Pixels) -> Self {
        Self { state: state.clone(), menu, surface: Surface::Rename { size, tile_line, lift } }
    }
}

impl RenderOnce for Textarea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state;
        let s = state.read(cx);
        debug_assert!(s.rows.is_some());
        let frame = frame(&state, self.menu, cx).font_weight(typography::BODY.weight);
        let frame = match self.surface {
            Surface::Dialog { background, border } => {
                let theme = cx.global::<Theme>();
                let frame = frame.rounded(radius::SMALL).bg(background).border(BORDER)
                    .px(input::FIELD_X).py(space::SM);
                if let Some(border) = border {
                    frame.border_color(border)
                } else if s.focus.is_focused(window) {
                    frame.border_color(theme.accent)
                } else {
                    frame.border_color(theme.border).hover(|d| d.border_color(theme.text_secondary))
                }
            }
            Surface::Rename { size, tile_line, lift } => size.multiline(frame, tile_line, window.rem_size()).mt(-lift),
        };
        frame.child(state.clone()).on_scroll(move |ev, _, cx| {
            state.update(cx, |s, cx| {
                let Some(l) = &s.layout else { return };
                let delta = ev.delta.pixel_delta(l.line_height()).y;
                let y = (s.scroll.y - delta).clamp(Pixels::ZERO, l.scroll_limit());
                if y != s.scroll.y {
                    s.scroll.y = y;
                    s.reveal = false;
                    cx.notify();
                    cx.stop_propagation();
                }
            });
        })
    }
}

// A triple click selects one entry, including any soft wraps, without its separator.
pub(super) fn line_at(text: &str, at: usize) -> Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_counts_visual_rows_and_keeps_fixed_lists_fixed() {
        let rows = Rows::List { min: 2, max: 8 };
        let (min, max) = rows.limits();
        assert_eq!([0usize, 1, 5, 8, 9].map(|n| n.clamp(min, max)), [2, 2, 5, 8, 8]);
        assert_eq!(Rows::List { min: 8, max: 8 }.limits(), (8, 8));
        assert_eq!(Rows::List { min: 3, max: 1 }.limits(), (3, 3));
        assert_eq!(Rows::Name { max: 4 }.limits(), (1, 4));
        assert_eq!(Rows::Name { max: 0 }.limits(), (1, 1));
    }

    #[test]
    fn triple_click_selects_one_name_even_on_an_empty_line() {
        let names = "one\n猫 😀\n\nlast\n";
        assert_eq!(&names[line_at(names, 3)], "one");
        assert_eq!(&names[line_at(names, 8)], "猫 😀");
        assert_eq!(line_at(names, 13), 13..13);
        assert_eq!(line_at(names, names.len()), names.len()..names.len());
        assert_eq!(line_at("", 0), 0..0);
    }
}
