//! The interface language. The tables, `t!` and the language setting live in the rf-i18n crate (split out of rf-app on
//! 2026-12-20); this module adds what only rf-app can do: handing the translation function to rf-win and rf-archive.

pub use rf_i18n::*;

/// Sets the UI language (see [`rf_i18n::set`]). The shared crates' own texts (errors of file operations and archives) go through
/// the same translations (issue 1225); rf-i18n reaches rf-core itself, and rf-win and rf-archive are handed the function here.
pub fn set(lang: Lang) {
    rf_win::tr::set_translator(t);
    rf_archive::tr::set_translator(t);
    rf_i18n::set(lang);
    // Arabic, Hebrew and Persian read from the right: every window is laid out mirrored (rf-gpui's `set_layout_rtl`), but for the
    // Dock's islands, which keep theirs (`Window::keep_left_to_right`). The windows are drawn again by the settings change.
    gpui::set_layout_rtl(lang.resolve().is_rtl());
}
