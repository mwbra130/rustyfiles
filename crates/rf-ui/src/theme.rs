//! Shared window colours and type. The material choice is shared, but whether
//! glass is actually showing belongs to each window.

use gpui::{App, Global, Hsla, SharedString, WindowAppearance, font};

use crate::look::Material;
use crate::tokens::window;

pub struct Theme {
    pub dark: bool,
    pub material: Material,
    pub card: Hsla,
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub font_family: SharedString,
    /// The system preference can change without a theme change.
    pub animations: fn() -> bool,
}

impl Global for Theme {}

impl Theme {
    /// Settings publishes changes to unrelated switches too. Leave the window
    /// styles in place when their inputs have not changed.
    pub fn same_appearance(&self, other: &Self) -> bool {
        self.dark == other.dark && self.material == other.material && self.card == other.card
            && self.text == other.text && self.text_secondary == other.text_secondary
            && self.border == other.border && self.accent == other.accent && self.font_family == other.font_family
    }

    pub fn document(&self) -> window::Document {
        if self.dark { window::DARK } else { window::LIGHT }
    }

    /// Text selection must remain visible even on a light address bar (issue 726).
    pub fn selection(&self) -> Hsla {
        Hsla { a: if self.dark { window::SELECTION_DARK } else { window::SELECTION_LIGHT }, ..self.accent }
    }
}

pub fn dark(appearance: WindowAppearance) -> bool {
    matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// Ask GPUI for individual faces. Enumerating all installed fonts stalls startup,
/// and a font file on disk need not be registered under the requested family.
fn installed(cx: &App, choices: &[&'static str]) -> SharedString {
    let system = cx.text_system();
    for &name in choices {
        let id = system.resolve_font(&font(name));
        if system.get_font_for_id(id).is_some_and(|face| face.family.as_str() == name) {
            return name.into();
        }
    }
    ".SystemUIFont".into()
}

pub fn system_font(cx: &App) -> SharedString {
    static FAMILY: std::sync::OnceLock<SharedString> = std::sync::OnceLock::new();
    FAMILY.get_or_init(|| {
        if cfg!(windows) { installed(cx, &["Segoe UI Variable Text"]) } else { ".SystemUIFont".into() }
    }).clone()
}

pub fn mono_font(cx: &App) -> SharedString {
    static FAMILY: std::sync::OnceLock<SharedString> = std::sync::OnceLock::new();
    FAMILY.get_or_init(|| {
        let choices: &[&str] = if cfg!(windows) {
            &["Consolas", "Cascadia Mono", "Courier New"]
        } else if cfg!(target_os = "macos") {
            &["Menlo", "Monaco", "Courier New"]
        } else {
            &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", "Ubuntu Mono"]
        };
        installed(cx, choices)
    }).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(dark: bool) -> Theme {
        Theme {
            dark, material: Material::Automatic, card: gpui::white(), text: gpui::black(),
            text_secondary: gpui::black(), border: gpui::black(), accent: gpui::rgb(0x167CAE).into(),
            font_family: ".SystemUIFont".into(), animations: || true,
        }
    }

    #[test]
    fn vibrant_windows_follow_the_same_tone() {
        use WindowAppearance::*;
        assert!(dark(Dark) && dark(VibrantDark));
        assert!(!dark(Light) && !dark(VibrantLight));
    }

    #[test]
    fn text_selection_keeps_the_accent_and_sets_its_own_opacity() {
        for (dark, a) in [(false, 0.32), (true, 0.45)] {
            let mut t = theme(dark);
            t.accent.a = 0.1;
            assert_eq!(t.selection(), Hsla { a, ..t.accent });
            let doc = t.document();
            assert_eq!(doc.ink.l > doc.paper.l, dark);
            assert_eq!(doc.ink.l > doc.code.l, dark);
        }
    }

    #[test]
    fn only_changes_to_window_styles_need_a_new_theme() {
        let t = theme(false);
        assert!(t.same_appearance(&theme(false)));
        assert!(!t.same_appearance(&theme(true)));
        assert!(!t.same_appearance(&Theme { font_family: "Inal Sans".into(), ..theme(false) }));
        assert!(!t.same_appearance(&Theme { accent: gpui::white(), ..theme(false) }));
        assert!(!t.same_appearance(&Theme { material: Material::Glass, ..theme(false) }));
        assert!(!t.same_appearance(&Theme { card: gpui::black(), ..theme(false) }));
    }
}
