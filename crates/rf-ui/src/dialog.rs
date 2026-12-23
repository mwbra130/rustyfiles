//! An inline form. The owner keeps one view for its lifetime, including failed submissions.

use std::time::Instant;
use gpui::*;
use crate::{FluentBuilder as _, Theme, h_flex, v_flex, input::{NextField, PreviousField}, keys::{self, Answer},
    motion::fade, scrollbar::{Scrollbar, ScrollbarMode}, tokens::{self, BORDER, dialog, input, motion, radius, space, typography}};

/// The same window-specific fills as the owner's other prompts.
pub struct Colors {
    pub card: Hsla,
    pub text: Hsla,
    pub border: Hsla,
    pub danger: Hsla,
    pub normal: [Hsla; 3],
    pub accent: [Hsla; 3],
    pub accent_text: Hsla,
}

pub trait Form: Focusable + Sized + 'static {
    /// Each direct child is a scroll target. Only the viewport can shrink.
    fn body(&self, window: &Window, cx: &mut Context<Dialog<Self>>) -> (Div, Colors);
    fn field_row(&self, window: &Window, cx: &App) -> Option<usize>;
    fn submit(&self, cx: &mut App) -> Result<(), &'static str>;
}

pub struct Dialog<F> {
    pub form: F,
    title: &'static str,
    cancel: &'static str,
    ok: &'static str,
    error: Option<&'static str>,
    scope: FocusHandle,
    cancel_focus: FocusHandle,
    ok_focus: FocusHandle,
    restore: Option<FocusHandle>,
    scroll: ScrollHandle,
    mode: ScrollbarMode,
    started: Instant,
    closing: Option<f32>,
    remove: Option<Box<dyn FnOnce(&mut App)>>,
}

impl<F: Form> Dialog<F> {
    pub fn open(form: F, title: &'static str, cancel: &'static str, ok: &'static str, mode: ScrollbarMode,
        window: &mut Window, cx: &mut App, remove: impl FnOnce(&mut App) + 'static) -> AnyView {
        let restore = window.focused(cx);
        form.focus_handle(cx).focus(window, cx);
        cx.new(|cx| Self {
            form, title, cancel, ok, mode, restore, error: None,
            scope: cx.focus_handle(), cancel_focus: cx.focus_handle().tab_stop(true), ok_focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(), started: Instant::now(), closing: None, remove: Some(Box::new(remove)),
        }).into()
    }

    fn tab(&self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.form.focus_handle(cx);
        // Wrap at the two ends without visiting the tab stops behind the veil.
        if back && (first.is_focused(window) || self.scope.is_focused(window)) {
            self.ok_focus.focus(window, cx);
        } else if !back && (self.ok_focus.is_focused(window) || self.scope.is_focused(window)) {
            first.focus(window, cx);
        } else if back {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if self.ok_focus.is_focused(window) || self.cancel_focus.is_focused(window) {
            // The footer stays in sight even when the form is scrolled.
            return;
        }
        if let Some(row) = self.form.field_row(window, cx) {
            self.scroll.scroll_to_item(row);
        } else {
            // The form's remaining controls follow its last text field.
            self.scroll.scroll_to_bottom();
        }
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() { return; }
        if answer == Answer::Submit && let Err(message) = self.form.submit(cx) {
            self.error = Some(message);
            cx.notify();
            return;
        }
        if let Some(handle) = self.restore.take().filter(|f| f.is_rendered(window)) {
            handle.focus(window, cx);
        } else {
            window.blur(cx);
        }
        let animate = !cx.reduce_motion() && (cx.global::<Theme>().animations)();
        self.closing = Some(fade(0., 1., self.started.elapsed(), motion::STANDARD, animate));
        self.started = Instant::now();
        if !animate && let Some(remove) = self.remove.take() {
            remove(cx);
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        // GPUI delivers this after editing actions. A composing field consumes
        // Enter and Escape itself. Buttons get their own click on key release.
        let default = stroke.key == "enter" && (self.scope.is_focused(window) || self.form.field_row(window, cx).is_some());
        if let Some(answer) = keys::answer(&stroke.key, stroke.modifiers.modified(), event.is_held, default) {
            cx.stop_propagation();
            self.answer(answer, window, cx);
        }
    }

    fn button(&self, answer: Answer, colors: &Colors, cx: &Context<Self>) -> Stateful<Div> {
        let primary = answer == Answer::Submit;
        let (id, label, fills, ink) = if primary {
            ("ok", self.ok, colors.accent, colors.accent_text)
        } else {
            ("cancel", self.cancel, colors.normal, colors.text)
        };
        let [rest, hover, pressed] = fills;
        typography::BODY.apply(h_flex()).id(id).role(Role::Button).aria_label(label)
            .track_focus(if primary { &self.ok_focus } else { &self.cancel_focus })
            .justify_center().h(input::FIELD_HEIGHT).px(space::LG).rounded(radius::SMALL)
            .border(BORDER).border_color(if primary { rest } else { colors.border })
            .bg(rest).text_color(ink).cursor_pointer()
            .hover(|s| s.bg(hover)).active(|s| s.bg(pressed))
            .focus_visible(|s| s.border_color(colors.text))
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| this.answer(answer, window, cx)))
    }
}

fn placement(view: Size<Pixels>, margin: Pixels) -> (Point<Pixels>, Size<Pixels>) {
    let width = dialog::WIDTH.min((view.width - margin * 2.).max(px(0.)));
    let height = (view.height - margin * 2.).max(px(0.));
    (point((view.width - width) / 2., view.height * dialog::TOP), size(width, height))
}

impl<F: Form> Render for Dialog<F> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let family = theme.font_family.clone();
        let animate = !cx.reduce_motion() && (theme.animations)();
        let elapsed = self.started.elapsed();
        let opacity = match self.closing {
            None => fade(0., 1., elapsed, motion::STANDARD, animate),
            Some(from) => fade(from, 0., elapsed, motion::QUICK, animate),
        };
        if self.closing.is_some() && opacity == 0. {
            if let Some(remove) = self.remove.take() { cx.defer(remove); }
            return div().into_any_element();
        }
        if self.closing.is_some() || opacity < 1. { window.request_animation_frame(); }

        let (rows, colors) = self.form.body(window, cx);
        let margin = space::LG.to_pixels(window.rem_size());
        let (mut origin, limit) = placement(window.viewport_size(), margin + window.client_inset().unwrap_or_default());
        origin.y -= margin * (1. - opacity);
        let card = tokens::raised(typography::BODY.apply(v_flex()))
            .w(limit.width).max_h(limit.height).py(space::LG).gap(space::SM)
            .bg(colors.card).border_color(colors.border).font_family(family).text_color(colors.text)
            .child(typography::TITLE.apply(div()).px(space::LG).flex_none().child(self.title))
            .child(v_flex().relative().min_h_0()
                .child(rows.id("fields").min_h_0().px(space::LG).overflow_y_scroll()
                    .restrict_scroll_to_axis().track_scroll(&self.scroll))
                .child(Scrollbar::vertical("form-scroll", &self.scroll, self.mode)))
            .children(self.error.map(|message| div().id("validation").role(Role::Alert).aria_label(message)
                .when(window.is_a11y_active(), |d| d.a11y_synthetic_children(|builder| builder.parent_node().set_live(accesskit::Live::Assertive)))
                .flex_none().px(space::LG).text_color(colors.danger).child(message)))
            .child(h_flex().justify_end().flex_none().gap(space::SM).pt(space::SM).px(space::LG)
                .child(self.button(Answer::Cancel, &colors, cx))
                .child(self.button(Answer::Submit, &colors, cx)));

        div().id("form-dialog").absolute().inset_0().occlude().bg(dialog::VEIL).opacity(opacity)
            .role(Role::AlertDialog).aria_label(self.title)
            .when(window.is_a11y_active(), |d| d.a11y_synthetic_children(|builder| builder.parent_node().set_modal()))
            .track_focus(&self.scope).tab_group().key_context(keys::CONTEXT)
            .on_action(cx.listener(|this, _: &NextField, window, cx| this.tab(false, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousField, window, cx| this.tab(true, window, cx)))
            .on_key_down(cx.listener(Self::key))
            .on_any_mouse_down(|_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(anchored().position(origin).snap_to_window_with_margin(Edges::all(margin)).child(card))
            // Ignore a second press while the old controls fade away.
            .when(self.closing.is_some(), |d| d.child(div().absolute().inset_0().occlude()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::placement;
    use gpui::{point, px, size};

    #[test]
    fn the_card_keeps_its_width_and_offset_until_it_runs_out_of_room() {
        let (origin, limit) = placement(size(px(900.), px(800.)), px(16.));
        assert_eq!(origin, point(px(200.), px(80.)));
        assert_eq!(limit, size(px(500.), px(768.)));
        let (origin, limit) = placement(size(px(430.), px(320.)), px(20.));
        assert_eq!(origin.x, px(20.));
        assert_eq!(limit, size(px(390.), px(280.)));
        assert_eq!(placement(size(px(10.), px(10.)), px(16.)).1, size(px(0.), px(0.)));
    }
}
