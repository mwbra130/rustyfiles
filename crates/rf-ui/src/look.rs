//! Choose a material once at open. Paint it with the window's current palette.

use gpui::{Hsla, Styled, WindowBackgroundAppearance};

use crate::tokens::popup;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Material {
    Automatic,
    Solid,
    Mica,
    MicaAlt,
    Acrylic,
    Glass,
}

/// Menus and flyouts give Card a border. Plain replaces unavailable Acrylic
/// without changing the content bounds (issue 1877).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Popup {
    Card,
    Plain,
    Mica,
    MicaAlt,
    Acrylic,
    Glass,
}

impl Material {
    pub fn resolve(self, owner_glass: bool, explorer: bool, materials: bool, glass: bool) -> Popup {
        match self {
            Self::Automatic if explorer => Popup::Card,
            Self::Automatic if owner_glass && glass => Popup::Glass,
            Self::Automatic if materials => Popup::Acrylic,
            Self::Automatic => Popup::Plain,
            Self::Glass if glass => Popup::Glass,
            Self::Mica if materials => Popup::Mica,
            Self::MicaAlt if materials => Popup::MicaAlt,
            Self::Acrylic if materials => Popup::Acrylic,
            _ => Popup::Card,
        }
    }
}

impl Popup {
    pub fn glass(self) -> bool {
        self == Self::Glass
    }

    /// A framed card draws its own edge. On glass and system materials the window supplies it.
    pub fn panel<T: Styled>(self, panel: T, border: Hsla) -> T {
        if self == Self::Card { crate::tokens::raised(panel).border_color(border) } else { panel }
    }

    /// A rounded card needs clear corners unless Windows cuts them for us.
    pub fn background(self, clear_corners: bool) -> WindowBackgroundAppearance {
        use WindowBackgroundAppearance::*;
        match self {
            Self::Card if clear_corners => Transparent,
            Self::Card | Self::Plain => Opaque,
            Self::Mica => MicaBackdrop,
            Self::MicaAlt => MicaAltBackdrop,
            Self::Acrylic => Blurred,
            Self::Glass => Transparent,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Look {
    pub dark: bool,
    pub card: Hsla,
    /// A theme explicitly chose the card colour for its text.
    pub tint_glass: bool,
    /// The Black theme uses its window ground under a borderless panel.
    pub black_ground: Option<Hsla>,
}

impl Look {
    pub fn fill(self, surface: Popup, fallback: bool) -> Hsla {
        if surface == Popup::Glass {
            return crate::glass::panel_fill(self.dark, fallback, true, self.tint_glass.then_some(self.card));
        }
        if surface != Popup::Card && let Some(ground) = self.black_ground {
            return Hsla { a: 1., ..ground };
        }
        // A theme may supply a translucent card even on an opaque window.
        let a = if matches!(surface, Popup::Card | Popup::Plain) { 1. } else { popup::WASH };
        Hsla { a, ..self.card }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgb;
    use WindowBackgroundAppearance::*;

    #[test]
    fn automatic_follows_the_owner_except_for_explorer_cards() {
        use Material::Automatic;
        assert_eq!(Automatic.resolve(false, false, true, true), Popup::Acrylic);
        assert_eq!(Automatic.resolve(true, false, false, true), Popup::Glass);
        assert_eq!(Automatic.resolve(true, true, true, true), Popup::Card);
        assert_eq!(Automatic.resolve(false, true, false, true), Popup::Card);
        assert_eq!(Automatic.resolve(true, false, true, false), Popup::Acrylic);
        assert_eq!(Automatic.resolve(false, false, false, true), Popup::Plain);
        assert_eq!(Popup::Plain.background(true), Opaque);
        assert_eq!(Popup::Card.background(true), Transparent);
        assert_eq!(Popup::Card.background(false), Opaque);
    }

    #[test]
    fn chosen_materials_override_the_owner_and_fall_back_to_cards() {
        for (choice, bg) in [(Material::Mica, MicaBackdrop), (Material::MicaAlt, MicaAltBackdrop),
            (Material::Acrylic, Blurred), (Material::Solid, Opaque), (Material::Glass, Transparent)] {
            assert_eq!(choice.resolve(true, true, true, true).background(false), bg);
            assert_eq!(choice.resolve(true, false, false, false), Popup::Card);
        }
        assert_eq!(Material::Glass.resolve(false, true, false, true), Popup::Glass);
        assert_eq!(Material::Glass.resolve(false, false, true, false), Popup::Card);
    }

    #[test]
    fn stock_glass_keeps_its_neutral_wash() {
        for (dark, card, ground, colour) in [(false, popup::LIGHT, None, 1.), (true, popup::DARK, None, 0.),
            (true, popup::BLACK, Some(gpui::black()), 0.)] {
            let look = Look { dark, card, tint_glass: false, black_ground: ground };
            let wash = look.fill(Popup::Glass, false);
            assert_eq!(wash, gpui::hsla(0., 0., colour, if dark { 0.28 } else { 0.45 }));
            assert!(look.fill(Popup::Glass, true).a > wash.a);
        }
    }

    #[test]
    fn the_material_controls_opacity_and_the_palette_controls_colour() {
        let card = Hsla { a: 0.13, ..rgb(0x754445).into() };
        let look = Look { dark: true, card, tint_glass: true, black_ground: None };
        for (surface, a) in [(Popup::Plain, 1.), (Popup::Card, 1.), (Popup::Mica, 0.8),
            (Popup::MicaAlt, 0.8), (Popup::Acrylic, 0.8), (Popup::Glass, 0.28)] {
            assert_eq!(look.fill(surface, false), Hsla { a, ..card });
        }
        assert_eq!(look.fill(Popup::Glass, true), Hsla { a: 0.82, ..card });
        let black = Look { black_ground: Some(rgb(0).into()), ..look };
        assert_eq!(black.fill(Popup::Acrylic, false), Hsla::from(rgb(0)));
    }
}
