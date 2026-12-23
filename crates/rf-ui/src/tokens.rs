//! Text and spacing follow the window's rem size. Corners and strokes stay in logical pixels.

use gpui::{Pixels, Styled, px};

pub mod radius {
    use gpui::{Pixels, px};

    pub const SMALL: Pixels = px(6.);
    pub const MEDIUM: Pixels = px(8.);
    pub const LARGE: Pixels = px(12.);
    pub const PILL: Pixels = px(9999.);
}

pub mod space {
    use gpui::{Rems, rems};

    pub const XXS: Rems = rems(0.125);
    pub const XS: Rems = rems(0.25);
    pub const BADGE_X: Rems = rems(0.375);
    pub const SM: Rems = rems(0.5);
    pub const MD: Rems = rems(0.75);
    pub const LG: Rems = rems(1.);
}

pub const BORDER: Pixels = px(1.);

#[cfg(any(target_os = "linux", test))]
pub(crate) mod frame {
    use gpui::{BoxShadow, Pixels, hsla, px};

    pub const INSET: Pixels = px(20.);
    pub const RESIZE: Pixels = px(4.);

    pub fn shadow(active: bool) -> [BoxShadow; 2] {
        let shade = hsla(0., 0., 0., if active { 0.18 } else { 0.126 });
        [
            BoxShadow::new(px(0.), px(2.), shade).blur_radius(px(10.)).spread_radius(px(-1.)),
            BoxShadow::new(px(0.), px(1.), shade).blur_radius(px(3.)),
        ]
    }
}

pub mod dialog {
    use gpui::{Hsla, Pixels, hsla, px};

    pub const WIDTH: Pixels = px(500.);
    pub const TOP: f32 = 0.1;
    pub const VEIL: Hsla = hsla(0., 0., 0., 0.35);
}

pub mod selection {
    use gpui::{Pixels, Point, px};

    pub const SCROLL_EDGE: Pixels = px(20.);
    const CLICK_SLOP: Pixels = px(3.);

    pub fn dragged(delta: Point<Pixels>) -> bool {
        delta.x.abs() > CLICK_SLOP || delta.y.abs() > CLICK_SLOP
    }
}

pub mod document {
    use gpui::{FontWeight, Pixels, px};

    pub const STRONG: FontWeight = FontWeight::BOLD;
    pub const RULE: Pixels = px(3.);
    pub const CELL_Y: Pixels = px(7.);
    pub const CODE_Y: Pixels = px(14.);
    pub const CODE_LINE: f32 = 1.6;
    pub const TABLE_SCALE: f32 = 14. / 15.;
    pub const INDENT: f32 = 1.4;
    pub const MARKER_GAP: f32 = 0.42;
    pub const ITEM_GAP: f32 = 0.25;

    /// Size relative to the surrounding text, line height and space above in em.
    pub fn heading(level: u8) -> (f32, f32, f32) {
        match level {
            1 => (1.8, 1.25, 1.1),
            2 => (4. / 3., 1.35, 1.6),
            3 => (17. / 15., 1.35, 1.4),
            4 => (1., 1.35, 1.4),
            5 => (TABLE_SCALE, 1.35, 1.4),
            _ => (13. / 15., 1.35, 1.4),
        }
    }
}

pub mod caption {
    use gpui::{Hsla, Pixels, Rems, hsla, px, rems};

    pub const HEIGHT: Pixels = px(40.);
    pub const COMPACT_HEIGHT: Pixels = px(32.);
    pub const BUTTON: Pixels = px(34.);
    pub const START: Pixels = px(12.);
    pub const MIN_TITLE: Pixels = px(80.);
    pub const TRAFFIC_LIGHTS: Pixels = px(80.);
    pub const LIGHT_OFFSET: Pixels = px(9.);
    pub const ICON: Rems = rems(0.875);
    pub const OVERLAY_ICON: Pixels = px(15.);
    pub const OVERLAY: Hsla = hsla(0., 0., 0., 0.55);
    pub const OVERLAY_HOVER: Hsla = hsla(0., 0., 1., 0.14);
    pub const OVERLAY_PRESSED: Hsla = hsla(0., 0., 1., 0.20);
}

pub mod window {
    use gpui::{Hsla, hsla};

    pub const SELECTION_LIGHT: f32 = 0.32;
    pub const SELECTION_DARK: f32 = 0.45;
    // Windows caption colours stay the same over either backdrop.
    pub const CLOSE_HOVER: u32 = 0xC42B1C;
    pub const CLOSE_PRESSED: u32 = 0xB3271A;
    pub const CLOSE_ICON: Hsla = gpui::white();

    /// Opaque ink and paper for editing and rich text, independent of the glass wash.
    #[derive(Clone, Copy)]
    pub struct Document {
        pub ink: Hsla,
        pub muted: Hsla,
        pub paper: Hsla,
        pub code: Hsla,
        pub rule: Hsla,
    }

    const fn gray(level: u8) -> Hsla {
        hsla(0., 0., level as f32 / 255., 1.)
    }

    pub const LIGHT: Document = Document {
        ink: gray(10), muted: gray(115), paper: gray(255), code: gray(245), rule: gray(229),
    };
    pub const DARK: Document = Document {
        ink: gray(250), muted: gray(163), paper: gray(10), code: gray(38), rule: gray(38),
    };
}

pub mod tooltip {
    use super::{BORDER, radius, space};
    use gpui::{Rems, Styled};

    // The hosted preview leaves exactly this much room around the card (issue 1164).
    pub const INSET: Rems = space::MD;

    pub fn card<T: Styled>(element: T) -> T {
        element.rounded(radius::SMALL).border(BORDER).shadow_md().px(space::SM).py(space::XXS)
    }
}

pub mod popup {
    use gpui::{Hsla, hsla};

    pub const LIGHT: Hsla = hsla(0., 0., 249. / 255., 1.);
    pub const DARK: Hsla = hsla(0., 0., 44. / 255., 1.);
    pub const BLACK: Hsla = hsla(0., 0., 10. / 255., 1.);
    pub const WASH: f32 = 0.80;
    pub const GLASS_DARK: Hsla = hsla(0., 0., 0., 0.28);
    pub const GLASS_LIGHT: Hsla = hsla(0., 0., 1., 0.45);
    // #1C1C1E and #F5F5F7 when capture stops.
    pub const PANEL_DARK: Hsla = hsla(2. / 3., 1. / 29., 29. / 255., 0.82);
    pub const PANEL_LIGHT: Hsla = hsla(2. / 3., 1. / 9., 246. / 255., 0.86);
    pub const DOCK_WASH: f32 = 0.94;
}

/// Fixed slots in rows and buttons. Toolbar and dock sizes follow their own scale.
pub mod icon {
    use gpui::{Pixels, px};

    pub const XS: Pixels = px(12.);
    pub const SM: Pixels = px(14.);
    pub const MD: Pixels = px(16.);
    pub const LG: Pixels = px(18.);
    pub const XL: Pixels = px(20.);
    pub const FIRST_LINE_INSET: Pixels = px(2.);
    pub const TILE_FALLBACK: f32 = 0.6;
    pub const PHOTO_FALLBACK: f32 = 0.4;
    pub const PHOTO_PLACEHOLDER: Pixels = px(40.);
}

pub mod toolbar {
    use gpui::{Pixels, px};

    pub const MODE: Pixels = px(28.);
    pub const COMPACT_MODE: Pixels = px(24.);
    pub const MODE_ICON: Pixels = px(15.);
    pub const COMMAND_WIDTH: Pixels = px(36.);
    pub const WIDE_COMMAND_WIDTH: Pixels = px(46.);
}

pub mod scroll {
    use gpui::{Hsla, Pixels, hsla, px};

    pub const STATUS_NAMES_MAX: Pixels = px(240.);
    pub const TRACK: Pixels = px(16.);
    pub const INSET: Pixels = px(4.);
    pub const THUMB: Pixels = px(6.);
    pub const INDICATOR: Pixels = px(3.);
    pub const INDICATOR_OPACITY: f32 = 0.35;
    pub const ACTIVE: Pixels = px(8.);
    pub const MIN_LENGTH: Pixels = px(48.);
    pub const REST_OPACITY: f32 = 0.6;
    pub const CLASSIC_TRACK: Pixels = px(20.);
    pub const CLASSIC_INSET: Pixels = px(6.);

    #[derive(Clone, Copy)]
    pub struct Classic {
        pub track: Hsla,
        pub thumb: Hsla,
        pub active: Hsla,
    }

    // Let the sidebar colour or picture show through the Explorer greys (issue 321).
    pub fn classic(dark: bool) -> &'static Classic {
        const DARK: Classic = Classic {
            track: hsla(0., 0., 1., 0.072),
            thumb: hsla(0., 0., 1., 0.232),
            active: hsla(0., 0., 1., 0.541),
        };
        const LIGHT: Classic = Classic {
            track: hsla(0., 0., 0., 0.059),
            thumb: hsla(0., 0., 0., 0.233),
            active: hsla(0., 0., 0., 0.608),
        };
        if dark { &DARK } else { &LIGHT }
    }
}

pub mod input {
    use gpui::{Pixels, Rems, px, rems};

    pub const FIELD_HEIGHT: Rems = rems(2.);
    // These fields share a row with fixed-height controls.
    pub const TOOLBAR_HEIGHT: Pixels = px(30.);
    pub const FORM_HEIGHT: Pixels = px(32.);
    pub const DIALOG_HEIGHT: Pixels = px(34.);
    pub const PALETTE_HEIGHT: Pixels = px(38.);
    pub const FIELD_X: Pixels = px(10.);
    pub const FIELD_Y: Pixels = px(6.);
    pub const BUTTON: Rems = rems(1.25);
    pub const HOVER: f32 = 0.08;
    pub const PRESS: f32 = 0.14;
    pub const BLINK: std::time::Duration = std::time::Duration::from_millis(500);
    pub const HEIGHT: Rems = rems(1.5);
    pub const LINE: Rems = rems(1.25);
    // The slot in a file row stays fixed as the editor's text scales.
    pub const RENAME_SLOT: Pixels = px(24.);
    // The editor measures its scroll and wrap bounds in logical pixels.
    pub const PAD_X: Pixels = px(8.);
    pub const PAD_Y: Pixels = px(2.);
    pub const NAME_PAD_X: Pixels = px(4.);
    pub const CARET_ROOM: Pixels = px(2.);
    pub const DOCK_EM: Pixels = px(16.);
}

/// A raised panel inside the window. Native popup windows get their shadow from the system.
#[inline]
pub fn raised<T: Styled>(panel: T) -> T {
    panel.rounded(radius::MEDIUM).border(BORDER).shadow_lg()
}

pub mod typography {
    use gpui::{DefiniteLength, FontWeight, Pixels, Rems, Styled, phi, px, rems};

    pub const CODE: Pixels = px(13.);
    pub const CODE_LABEL: Pixels = px(12.);
    pub const CODE_LABEL_HEIGHT: Pixels = px(16.);

    #[derive(Clone, Copy)]
    pub struct Text {
        pub size: Rems,
        pub weight: FontWeight,
        pub line_height: DefiniteLength,
    }

    impl Text {
        /// Inherit the chosen family, including a theme's override.
        #[inline]
        pub fn apply<T: Styled>(self, element: T) -> T {
            element.text_size(self.size).font_weight(self.weight).line_height(self.line_height)
        }
    }

    pub const CAPTION: Text = Text { size: rems(0.75), weight: FontWeight::NORMAL, line_height: phi() };
    pub const BODY: Text = Text { size: rems(0.875), weight: FontWeight::NORMAL, line_height: phi() };
    pub const LABEL: Text = Text { weight: FontWeight::SEMIBOLD, ..BODY };
    pub const TITLE: Text = Text { size: rems(1.25), ..LABEL };
}

pub mod motion {
    use std::time::Duration;

    pub const QUICK: Duration = Duration::from_millis(120);
    pub const STANDARD: Duration = Duration::from_millis(180);
    pub const REVEAL: Duration = Duration::from_millis(350);
    pub const SCROLL_IDLE: Duration = Duration::from_secs(2);
    pub const TRANSFER_PULSE: Duration = Duration::from_millis(1200);
    pub const TRANSFER_DIM: f32 = 0.35;
}

#[cfg(test)]
mod tests {
    use super::typography::{BODY, CAPTION, LABEL, TITLE};
    use gpui::{FontWeight, Styled, div, px};

    #[test]
    fn text_follows_the_window_size_and_keeps_the_selected_family() {
        for (role, size, weight) in [
            (CAPTION, 12., FontWeight::NORMAL),
            (BODY, 14., FontWeight::NORMAL),
            (LABEL, 14., FontWeight::SEMIBOLD),
            (TITLE, 20., FontWeight::SEMIBOLD),
        ] {
            let mut label = role.apply(div());
            let text = label.text_style();
            assert!(text.font_family.is_none());
            assert_eq!(text.font_weight, Some(weight));
            assert_eq!(text.line_height, Some(role.line_height));
            let font = text.font_size.unwrap();
            assert_eq!(font.to_pixels(px(16.)), px(size));
            assert_eq!(font.to_pixels(px(20.)), px(size * 1.25));
        }
    }
}
