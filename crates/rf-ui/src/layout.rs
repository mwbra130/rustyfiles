use gpui::{Div, Styled, div};

/// A horizontal row with vertically centered children.
#[inline]
#[track_caller]
pub fn h_flex() -> Div {
    div().flex().flex_row().items_center()
}

/// A column leaves alignment unset so children without a width fill the column.
#[inline]
#[track_caller]
pub fn v_flex() -> Div {
    div().flex().flex_col()
}

#[cfg(test)]
mod tests {
    use super::{h_flex, v_flex};
    use gpui::{AlignItems, Display, FlexDirection, Styled};

    #[test]
    fn row_centers_children_vertically() {
        let mut row = h_flex();
        let style = row.style();
        assert_eq!(style.display, Some(Display::Flex));
        assert_eq!(style.flex_direction, Some(FlexDirection::Row));
        assert_eq!(style.align_items, Some(AlignItems::Center));
    }

    #[test]
    fn panes_can_stretch_to_the_full_row_height() {
        let mut row = h_flex().items_stretch();
        assert_eq!(row.style().align_items, Some(AlignItems::Stretch));
    }

    #[test]
    fn column_leaves_children_free_to_fill_its_width() {
        let mut column = v_flex();
        let style = column.style();
        assert_eq!(style.display, Some(Display::Flex));
        assert_eq!(style.flex_direction, Some(FlexDirection::Column));
        assert_eq!(style.align_items, None);
    }

    #[test]
    fn column_can_center_its_children_horizontally() {
        let mut column = v_flex().items_center();
        assert_eq!(column.style().align_items, Some(AlignItems::Center));
    }
}
