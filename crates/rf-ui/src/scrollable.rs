//! A height-limited column. Its content sets the natural height of the enclosing card.

use gpui::{App, Div, ElementId, InteractiveElement, IntoElement, ParentElement, Pixels, RenderOnce,
    ScrollHandle, StatefulInteractiveElement, Styled, Window};

use crate::{scrollbar::{Scrollbar, ScrollbarMode}, v_flex};

#[derive(IntoElement)]
pub struct Vertical {
    pub id: ElementId,
    pub max_height: Pixels,
    pub content: Div,
    pub mode: ScrollbarMode,
}

impl RenderOnce for Vertical {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window.with_global_id(self.id.clone(), |id, window| {
            window.with_element_state_mut::<ScrollHandle, _>(id, |slot, _| slot.get_or_insert_default().clone())
        });
        let mode = match self.mode {
            ScrollbarMode::Scrolling if cfg!(target_os = "windows") || !cx.should_auto_hide_scrollbars() => ScrollbarMode::Hover,
            mode => mode,
        };
        // Only the viewport can shrink. Otherwise the rows compress to fit the cap
        // and GPUI never sees an overflow to scroll (issue 296).
        let area = v_flex().id("rows").min_h_0().overflow_y_scroll().restrict_scroll_to_axis()
            .track_scroll(&handle).child(self.content.flex_none());
        v_flex().id(self.id).relative().w_full().max_h(self.max_height).min_h_0()
            .child(area).child(Scrollbar::vertical("bar", &handle, mode))
    }
}
