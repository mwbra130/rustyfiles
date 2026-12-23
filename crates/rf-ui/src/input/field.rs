use super::{InputState, Menu, keys::word_at, layout::Text};
use crate::{FluentBuilder as _, Icon, IconName, Theme, h_flex, tokens::{BORDER, icon, input, radius, space, typography}};
use gpui::{AnyElement, App, Context, Div, Entity, Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Refineable, Render, RenderOnce, Stateful, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, div};

enum Button {
    Clear(&'static str),
    Password { show: &'static str, hide: &'static str },
}

impl Button {
    fn presentation(&self, empty: bool, masked: bool) -> Option<(IconName, &'static str)> {
        match *self {
            Self::Clear(_) if empty => None,
            Self::Clear(label) => Some((IconName::CircleX, label)),
            Self::Password { show, .. } if masked => Some((IconName::Eye, show)),
            Self::Password { hide, .. } => Some((IconName::EyeOff, hide)),
        }
    }
}

#[derive(IntoElement)]
pub struct Input {
    state: Entity<InputState>,
    style: StyleRefinement,
    prefix: Option<AnyElement>,
    suffix: Option<AnyElement>,
    frame: bool,
    button: Option<Button>,
    menu: Menu,
}

impl Styled for Input {
    fn style(&mut self) -> &mut StyleRefinement { &mut self.style }
}

impl Input {
    pub fn new(state: &Entity<InputState>, menu: Menu) -> Self {
        Self {
            state: state.clone(), style: StyleRefinement::default(), prefix: None, suffix: None,
            frame: true, button: None, menu,
        }
    }

    pub fn appearance(mut self, frame: bool) -> Self {
        self.frame = frame;
        self
    }

    pub fn form(self, background: Hsla) -> Self {
        self.h(input::FORM_HEIGHT).py(input::PAD_Y).bg(background)
    }

    /// A single hit target includes the padding around the text and icons.
    pub fn filled(self, height: Pixels, background: Hsla) -> Self {
        self.appearance(false).h(height).py(input::PAD_Y).rounded(radius::SMALL).bg(background)
    }

    /// Dialog validation owns the outline, even while the mouse is over it.
    pub fn dialog(self, background: Hsla, border: Hsla) -> Self {
        self.filled(input::DIALOG_HEIGHT, background).border(BORDER).border_color(border)
    }

    pub fn prefix(mut self, item: impl IntoElement) -> Self {
        self.prefix = Some(item.into_any_element());
        self
    }

    pub fn suffix(mut self, item: impl IntoElement) -> Self {
        self.suffix = Some(item.into_any_element());
        self
    }

    pub fn clear_button(mut self, label: &'static str) -> Self {
        self.button = Some(Button::Clear(label));
        self
    }

    pub fn mask_toggle(mut self, show: &'static str, hide: &'static str) -> Self {
        self.button = Some(Button::Password { show, hide });
        self
    }
}

impl RenderOnce for Input {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state;
        let s = state.read(cx);
        debug_assert!(s.rows.is_none());
        let focused = s.focus.is_focused(window);
        let theme = cx.global::<Theme>();
        let mut frame = frame(&state, self.menu, cx)
            .gap(space::BADGE_X).px(input::FIELD_X).py(input::FIELD_Y).h(input::FIELD_HEIGHT)
            .when(self.frame, |d| d.rounded(radius::SMALL).bg(theme.card).border(BORDER)
                .border_color(if focused { theme.accent } else { theme.border })
                .when(!focused, |d| d.hover(|d| d.border_color(theme.text_secondary))))
            .children(self.prefix)
            .child(state.clone());
        frame.style().refine(&self.style);

        if let Some(button) = self.button
            && let Some((name, label)) = button.presentation(s.value.text.is_empty(), s.masked) {
            let clear = matches!(button, Button::Clear(_));
            let input = state.clone();
            let hover = theme.text.opacity(input::HOVER);
            let pressed = theme.text.opacity(input::PRESS);
            frame = frame.child(h_flex().id("field-button").role(gpui::Role::Button).aria_label(label)
                .size(input::BUTTON).flex_shrink_0().justify_center().rounded(radius::SMALL).cursor_pointer()
                .hover(move |d| d.bg(hover)).active(move |d| d.bg(pressed))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    input.update(cx, |s, cx| {
                        s.focus(window, cx);
                        if clear {
                            s.edit(0..s.value.text.len(), "", false, window, cx);
                        } else {
                            s.masked = !s.masked;
                            s.changed(window, cx);
                        }
                    });
                    cx.stop_propagation();
                })
                .child(Icon::new(name).size(icon::SM).text_color(theme.text_secondary)));
        }
        frame.children(self.suffix)
    }
}

// Padding and glyphs belong to one hit target, even when a dialog supplies the border.
pub(super) fn frame(state: &Entity<InputState>, menu: Menu, cx: &App) -> Stateful<Div> {
    let theme = cx.global::<Theme>();
    let mouse = state.clone();
    let menu_enabled = state.read(cx).menu_enabled;
    h_flex().id(("field", state.entity_id())).w_full().min_w_0()
        .line_height(input::LINE).text_size(typography::BODY.size)
        .font_family(theme.font_family.clone()).text_color(theme.text).cursor_text()
        .on_any_mouse_down(move |ev, window, cx| {
            if ev.button == MouseButton::Left || (menu_enabled && ev.button == MouseButton::Right) {
                mouse.update(cx, |s, cx| s.press(ev, window, cx));
                cx.stop_propagation();
            }
        })
        .when(menu_enabled, |d| {
            let state = state.clone();
            d.on_mouse_up(MouseButton::Right, move |ev, window, cx| {
                menu(&state, ev.position, window, cx);
                cx.stop_propagation();
            })
        })
}

impl InputState {
    fn press(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        if ev.button == MouseButton::Right {
            // Keep the selection for Copy. Outside it, Paste belongs where
            // the menu was opened, including in a scrolled path.
            if let Some(layout) = &self.layout {
                let at = layout.hit(ev.position);
                if !self.selected_range().contains(&at) {
                    self.move_head(at, ev.position.y, false, window, cx);
                }
            }
            return;
        }
        window.request_virtual_keyboard();
        self.thumb_grab = None;
        let Some(l) = &self.layout else { return };
        if let Some((track, thumb)) = l.thumb(self.scroll.y, self.rows)
            && track.contains(&ev.position) {
            self.thumb_grab = thumb.grab(ev.position);
            self.dragging = self.thumb_grab.is_some();
            if !self.dragging {
                let page = if ev.position.y < thumb.bounds(track, crate::tokens::scroll::THUMB, true).top() {
                    -track.size.height
                } else { track.size.height };
                self.scroll.y = (self.scroll.y + page).clamp(Pixels::ZERO, l.scroll_limit());
                self.reveal = false;
            }
            cx.notify();
            return;
        }
        let at = l.hit(ev.position);
        if ev.modifiers.alt && self.rows.is_some() {
            self.add_carets(Some(at), false, window, cx);
            return;
        }
        match ev.click_count {
            1 => self.move_head(at, ev.position.y, ev.modifiers.shift, window, cx),
            2 => {
                let r = if self.masked { 0..self.value.text.len() } else { word_at(&self.value.text, at) };
                self.set_selected_range(r, cx);
                window.notify_text_selection_changed(&self.focus);
            }
            _ if self.rows.is_some() => {
                self.set_selected_range(super::textarea::line_at(&self.value.text, at), cx);
                window.notify_text_selection_changed(&self.focus);
            }
            _ => self.select_all(window, cx),
        }
        self.dragging = true;
    }
}

impl Render for InputState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = div().id("editor").flex_1().min_w_0()
            .key_context("Input RfField").track_focus(&self.focus)
            .on_action(cx.listener(Self::command))
            .child(Text(cx.entity()));
        self.accessible(field, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_show_the_action_available_now() {
        let clear = Button::Clear("clear");
        assert_eq!(clear.presentation(true, false), None);
        assert_eq!(clear.presentation(false, false), Some((IconName::CircleX, "clear")));
        let eye = Button::Password { show: "show", hide: "hide" };
        assert_eq!(eye.presentation(true, true), Some((IconName::Eye, "show")));
        assert_eq!(eye.presentation(false, false), Some((IconName::EyeOff, "hide")));
    }
}
