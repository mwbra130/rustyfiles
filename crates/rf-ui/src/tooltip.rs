//! GPUI owns hover, long press, placement and dismissal. Build the card only on show.

use gpui::{AnyView, App, AppContext, Context, Div, InteractiveElement, IntoElement, ParentElement, Pixels,
    Render, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, px};

use crate::Theme;
use crate::tokens::{self, space, tooltip::INSET, typography};

/// Localized labels already live for the duration of the application.
pub fn label(label: &'static str, cx: &mut App) -> AnyView {
    text(SharedString::new_static(label), cx)
}

pub fn text(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    let text = text.into();
    live(move |_| text.clone(), cx)
}

/// Keep the builder in the view itself so a slider can read its current value at paint time.
pub fn live<E: IntoElement>(content: impl FnMut(&App) -> E + 'static, cx: &mut App) -> AnyView {
    cx.new(|_| Tooltip { content, menu: None }).into()
}

pub fn menu(text: SharedString, width: Pixels, compact: bool, cx: &mut App) -> AnyView {
    cx.new(|_| Tooltip { content: move |_: &App| text.clone(), menu: Some((width, compact)) }).into()
}

/// A preview that already observes its image cache can draw the card in its own view.
pub fn card(cx: &App) -> Stateful<Div> {
    let theme = cx.global::<Theme>();
    tokens::tooltip::card(div().id("rf-tooltip").role(Role::Tooltip))
        .font_family(theme.font_family.clone())
        .text_color(theme.text)
        .bg(theme.card)
        .border_color(theme.border)
}

struct Tooltip<F> {
    content: F,
    menu: Option<(Pixels, bool)>,
}

// GPUI measures tooltips at their natural width. Reserve the shadow and pointer gap
// on both sides before it decides which side fits (issues 162 and 1878).
fn card_width(viewport: Pixels, panel: Option<Pixels>, rem: Pixels) -> Pixels {
    let width = panel.map_or(viewport, |w| w.min(viewport));
    (width - INSET.to_pixels(rem) * 2. - space::XS.to_pixels(rem)).max(px(0.))
}

impl<E: IntoElement, F: FnMut(&App) -> E + 'static> Render for Tooltip<F> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = card_width(window.viewport_size().width, self.menu.map(|m| m.0), window.rem_size());
        let style = if matches!(self.menu, Some((_, true))) { typography::CAPTION } else { typography::BODY };
        let card = style.apply(card(cx)).max_w(width).child((self.content)(cx));
        // Include the inset in GPUI's measured bounds even when the card is the root.
        div().p(INSET).child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_hints_fit_the_smaller_of_menu_and_window() {
        let rem = px(16.);
        assert_eq!(card_width(px(800.), Some(px(280.)), rem), px(252.));
        assert_eq!(card_width(px(240.), Some(px(280.)), rem), px(212.));
        assert_eq!(card_width(px(240.), None, rem), px(212.));
        assert_eq!(card_width(px(10.), None, rem), px(0.));
    }

    #[test]
    fn the_gap_scales_with_the_menu_text() {
        assert_eq!(card_width(px(375.), Some(px(350.)), px(20.)), px(315.));
    }
}
