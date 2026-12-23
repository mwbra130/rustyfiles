//! A toolbar button keeps the editor's focus. Its owner supplies the current
//! state and the icon, which can be a Windows glyph or an SVG.

use gpui::{AnyElement, App, ClickEvent, Div, Hsla, InteractiveElement, ParentElement, Pixels, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Toggled, Window, transparent_black};

use crate::{FluentBuilder as _, h_flex, tokens::{BORDER, radius, space, typography}};

/// Use the palette of the window that owns the bar, including its custom selection colours.
pub struct Colors {
    pub idle: Hsla,
    pub disabled: Hsla,
    pub accent: Hsla,
    pub selection: Hsla,
    pub selection_border: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
}

impl Colors {
    pub fn button(
        &self,
        id: &'static str,
        name: &'static str,
        on: bool,
        enabled: bool,
        icon: Option<AnyElement>,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let ink = if !enabled { self.disabled } else if on { self.accent } else { self.idle };
        h_flex()
            .id(id)
            .role(Role::Button)
            .aria_label(SharedString::new_static(name))
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .aria_disabled(!enabled)
            .justify_center()
            .rounded(radius::SMALL)
            .text_color(ink)
            .border(BORDER)
            .border_color(if on { self.selection_border } else { transparent_black() })
            .when(on, |d| d.bg(self.selection))
            .when(enabled, |d| {
                // Keep the selection fill under the pointer, even with accent icons (issue 413).
                d.hover(|s| if on { s.border_color(self.accent) } else { s.bg(self.hover) })
                    .active(|s| s.bg(self.pressed))
                    .on_click(click)
            })
            .children(icon)
    }
}

/// Pinned commands can have a word beside or instead of the icon (issue 374).
/// Count the stroke inside the usual command padding so the row keeps its width.
pub fn labelled(button: Stateful<Div>, word: &'static str, text: Hsla, rem: Pixels) -> Stateful<Div> {
    button.px(space::SM.to_pixels(rem) - BORDER).gap(space::BADGE_X)
        .child(gpui::div().text_size(typography::BODY.size).text_color(text).whitespace_nowrap().child(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{black, blue, px, white};

    fn colors() -> Colors {
        Colors { idle: black(), disabled: black().opacity(0.4), accent: blue(), selection: white().opacity(0.2),
            selection_border: blue().opacity(0.6), hover: white().opacity(0.1), pressed: white().opacity(0.3) }
    }

    #[test]
    fn selection_uses_the_window_fill_and_keeps_the_icon_in_place() {
        let p = colors();
        let mut off = p.button("off", "Search", false, true, None, |_, _, _| {});
        let mut on = p.button("on", "Search", true, true, None, |_, _, _| {});
        assert_eq!(off.text_style().color, Some(p.idle));
        assert_eq!(on.text_style().color, Some(p.accent));
        assert!(off.style().background.is_none());
        assert_eq!(on.style().background, Some(p.selection.into()));
        assert_eq!(on.style().border_color, Some(p.selection_border));
        assert_eq!(off.style().border_widths.left, on.style().border_widths.left);
    }

    #[test]
    fn disabled_wins_over_accent_icons() {
        let mut p = colors();
        p.idle = p.accent;
        let mut filter = p.button("filter", "Filter", false, false, None, |_, _, _| {});
        assert_eq!(filter.text_style().color, Some(p.disabled));
    }

    #[test]
    fn labelled_commands_keep_the_same_inset_at_each_text_size() {
        for (rem, pad) in [(px(16.), px(7.)), (px(20.), px(9.))] {
            let button = colors().button("shelf", "Shelf", true, true, None, |_, _, _| {});
            let mut button = labelled(button, "Shelf", black(), rem);
            assert_eq!(button.style().padding.left, Some(pad.into()));
            assert_eq!(button.style().padding.right, Some(pad.into()));
            assert_eq!(button.style().border_widths.left, Some(BORDER.into()));
        }
    }
}
