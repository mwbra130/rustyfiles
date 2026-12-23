//! Inal Sans, the interface font rustyfiles carries inside its exe: Cal Sans UI 1.500 by Mark Davis (SIL OFL 1.1), renamed,
//! turned into hinted TrueType and given one clean family name by inalterm (assets/fonts/InalSans-README.txt).
//!
//! WHY (2026-12-18): with Settings › Appearance › Font set to the installed "Cal Sans UI", small and bold text came out
//! uneven ("wobbly"), in the update notice and HyperTask's title alike, while Segoe UI drawn the same way was even. The
//! installed files are CFF outlines, which Windows draws unhinted at UI sizes, and their names are broken: the family "Cal Sans
//! UI" holds only the Bold face, the others are "Cal Sans UI UI", "Cal Sans UI UI Medium" and so on. Inal Sans has neither
//! problem. The installed Cal Sans UI stays in the font list for whoever wants it as it was.
//!
//! Registered only when it is used (the font setting names it, or the font list is opened), so a start with any other font
//! does not pay for reading 1.2 MB of fonts.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::App;

/// The family name the setting stores and the theme asks for.
pub const INAL_SANS: &str = "Inal Sans";

static FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/InalSans-Regular.ttf"),
    include_bytes!("../assets/fonts/InalSans-Medium.ttf"),
    include_bytes!("../assets/fonts/InalSans-SemiBold.ttf"),
    include_bytes!("../assets/fonts/InalSans-Bold.ttf"),
];

static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Hands Inal Sans to the text system once. A failure is logged and the font list simply goes without it.
pub fn register(cx: &App) {
    if REGISTERED.swap(true, Ordering::Relaxed) {
        return;
    }
    let fonts = FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect();
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        log::warn!("could not load the built-in font Inal Sans: {e:#}");
        REGISTERED.store(false, Ordering::Relaxed);
    }
}

/// Registers Inal Sans when `family` names it, before the theme asks for it.
pub fn prepare(family: &str, cx: &App) {
    if family.trim().eq_ignore_ascii_case(INAL_SANS) {
        register(cx);
    }
}
