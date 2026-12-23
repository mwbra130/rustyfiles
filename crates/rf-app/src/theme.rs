//! rustyfiles palette: Windows 11 Fluent surfaces + SwiftUI-like softness
//! (rounded corners, gentle fills, calm secondary text).

use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_ui::look::{Look, Popup};
use rf_ui::title_bar::{Labels, Surface, TitleBar};
use rf_ui::tokens::popup as popup_colours;

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct Palette {
    pub dark: bool,
    /// Window background drawn over Mica (semi-transparent so the backdrop shows through).
    pub window_bg: Hsla,
    pub titlebar_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub content_bg: Hsla,
    /// Optional address bar background from `theme.toml` (`address_bar_bg`, issue 4162); falls back to `content_bg`.
    pub address_bar_bg: Option<Hsla>,
    pub address_bg: Hsla,
    pub toolbar_bg: Hsla,
    /// Opaque surface for menus, dialogs and inputs that float over other content.
    pub card_bg: Hsla,
    pub(crate) custom_card: bool,
    black: bool,
    /// A bar of our own with controls and text in it that no other layer backs (the Open / Save window's name row). Clear on every
    /// backdrop but glass, where it is a wash of its own: the text must not sit straight on the live screen.
    pub bar_bg: Hsla,
    /// Cards that sit on the content layer (Home tiles, preview boxes): Fluent's translucent
    /// CardBackgroundFillColorDefault, so the backdrop tint shows through like in Explorer.
    pub tile_bg: Hsla,
    pub tile_hover: Hsla,
    pub border: Hsla,
    pub divider: Hsla,
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_tertiary: Hsla,
    pub accent: Hsla,
    pub accent_text: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub selection: Hsla,
    pub selection_border: Hsla,
    pub tab_active: Hsla,
    pub danger: Hsla,
    /// The controls of this window are drawn the liquid way (the window shows glass, or it is a popup opened from one): see `liquid`.
    /// Set by `for_window`; `light()` and `dark()` are the classic look.
    pub liquid: bool,
}

fn hex(c: u32) -> Hsla {
    rgb(c).into()
}

/// `c` moved `t` (0..=1) of the way to `to`, channel by channel (0xRRGGBB).
#[cfg(target_os = "linux")]
fn mix_rgb(c: u32, to: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (a, b) = (((c >> s) & 255) as f32, ((to >> s) & 255) as f32);
        ((a + (b - a) * t).round() as u32).min(255) << s
    };
    ch(16) | ch(8) | ch(0)
}

fn hexa(c: u32, a: f32) -> Hsla {
    let mut h: Hsla = rgb(c).into();
    h.a = a;
    h
}

/// Windows' accent palette as last read (`None`: not read yet). Read again when Windows says it changed ([`follow_system_accent`]).
static WINDOWS_ACCENT: std::sync::Mutex<Option<Option<rf_win::accent::AccentPalette>>> = std::sync::Mutex::new(None);

/// The accent palette the app wears: the colour the user chose for rustyfiles (Settings > Appearance), else the user's Windows
/// accent palette.
fn system_accent() -> Option<rf_win::accent::AccentPalette> {
    match rf_win::accent::override_color() {
        Some(c) => Some(rf_win::accent::from_color(c)),
        None => *WINDOWS_ACCENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(rf_win::accent::system_palette),
    }
}

/// Reads Windows' accent palette again; true when it is not the one the app wore.
fn reread_system_accent() -> bool {
    let now = rf_win::accent::system_palette();
    let mut seen = WINDOWS_ACCENT.lock().unwrap_or_else(|e| e.into_inner());
    let changed = *seen != Some(now);
    *seen = Some(now);
    changed
}

/// Follows Windows' accent colour while the app runs: a new colour chosen in Windows' Settings shows in every window at once.
///
/// WHY (the user, 2026-12-10: "the app is not updated live with Windows' colour theme"). The palette was read once at start, so a new
/// accent needed a restart; and GPUI tells the windows about `ImmersiveColorSet` only when light and dark switch, not when the colour
/// alone changes. Windows writes the palette to `Explorer\Accent`: one registry notification (no polling) reads it again.
pub fn follow_system_accent(cx: &mut App) {
    use futures::StreamExt as _;
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    #[cfg(target_os = "linux")]
    let wal_tx = tx.clone();
    let watch = rf_win::desktop::regnotify::watch_keys_with(
        &[r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"],
        false,
        std::sync::Arc::new(move |_| {
            let _ = tx.unbounded_send(());
        }),
    );
    // Linux (issue 2): pywal writes the theme's colours to ~/.cache/wal when the wallpaper changes; the accent follows it at once:
    // the colour read last is forgotten as soon as pywal is done writing (100 ms without a write), and read again
    #[cfg(target_os = "linux")]
    let wal = {
        let tx = wal_tx;
        std::env::var_os("HOME")
            .map(|h| std::path::PathBuf::from(h).join(".cache/wal"))
            .filter(|d| d.is_dir())
            .and_then(|d| rf_win::watch::watch_dir(&d, std::time::Duration::from_millis(100), move || {
                rf_win::accent::forget();
                let _ = tx.unbounded_send(());
            }).ok())
    };
    cx.spawn(async move |cx| {
        let _watch = watch;
        #[cfg(target_os = "linux")]
        let _wal = wal;
        while rx.next().await.is_some() {
            // (Windows writes several values in a row: one look after they settle; on Linux the watch already waited for that)
            if !cfg!(target_os = "linux") {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            }
            while rx.try_recv().is_ok() {}
            if reread_system_accent() {
                log::info!("theme: Windows' accent colour changed");
                let _ = cx.update(|cx| {
                    crate::settings::apply_window_theme(cx);
                    cx.refresh_windows();
                });
            }
        }
    })
    .detach();
}

impl Palette {
    // Fluent (Windows 11) values: chrome is Mica, content sits on one translucent layer,
    // selection is a quiet neutral fill plus an accent pill (see `selection_pill`), and the
    // accent is the user's own Windows accent color.
    pub fn light() -> Self {
        let accent = system_accent().map(|a| a.dark1()).unwrap_or(0x005FB8);
        Self {
            dark: false,
            window_bg: hexa(0xF3F3F3, 0.30),
            titlebar_bg: hexa(0xEBEBEB, 0.0),
            sidebar_bg: hexa(0xFFFFFF, 0.0),
            content_bg: hexa(0xFFFFFF, 0.50),
            address_bar_bg: None,
            address_bg: hexa(0x000000, 0.0),
            toolbar_bg: hexa(0x000000, 0.0),
            card_bg: popup_colours::LIGHT,
            custom_card: false,
            black: false,
            bar_bg: hexa(0xF9F9F9, 0.0),
            tile_bg: hexa(0xFFFFFF, 0.70),
            tile_hover: hexa(0xF9F9F9, 0.50),
            border: hexa(0x000000, 0.07),
            divider: hexa(0x000000, 0.07),
            text: hexa(0x000000, 0.90),
            text_secondary: hexa(0x000000, 0.62),
            text_tertiary: hexa(0x000000, 0.45),
            accent: hex(accent),
            accent_text: hex(0xFFFFFF),
            hover: hexa(0x000000, 0.04),
            pressed: hexa(0x000000, 0.07),
            selection: hexa(0x000000, 0.06),
            selection_border: hexa(accent, 0.55),
            tab_active: hexa(0xFFFFFF, 0.70),
            danger: hex(0xC42B1C),
            liquid: false,
        }
    }

    /// Pure black for OLED screens (issue 45): the dark palette with every surface black and opaque, the text white, and the lines
    /// and fills just bright enough to be seen on black.
    pub fn black() -> Self {
        Self {
            window_bg: hex(0x000000),
            titlebar_bg: hexa(0x000000, 0.0),
            sidebar_bg: hexa(0x000000, 0.0),
            content_bg: hex(0x000000),
            address_bar_bg: None,
            address_bg: hexa(0x000000, 0.0),
            toolbar_bg: hexa(0x000000, 0.0),
            card_bg: popup_colours::BLACK,
            black: true,
            bar_bg: hexa(0x000000, 0.0),
            tile_bg: hexa(0xFFFFFF, 0.04),
            tile_hover: hexa(0xFFFFFF, 0.08),
            border: hexa(0xFFFFFF, 0.14),
            divider: hexa(0xFFFFFF, 0.12),
            text: hex(0xFFFFFF),
            text_secondary: hexa(0xFFFFFF, 0.72),
            text_tertiary: hexa(0xFFFFFF, 0.50),
            hover: hexa(0xFFFFFF, 0.08),
            pressed: hexa(0xFFFFFF, 0.12),
            selection: hexa(0xFFFFFF, 0.11),
            tab_active: hexa(0xFFFFFF, 0.08),
            ..Self::dark()
        }
    }

    pub fn dark() -> Self {
        let accent = system_accent().map(|a| a.light2()).unwrap_or(0x60CDFF);
        Self {
            dark: true,
            // a neutral wash over Mica: keeps its depth but tames a strongly colored wallpaper
            // (a red desktop made the whole window look red)
            window_bg: hexa(0x202020, 0.40),
            titlebar_bg: hexa(0x1C1C1C, 0.0),
            sidebar_bg: hexa(0x000000, 0.0),
            // darker than Fluent's LayerFill (#3A3A3A 30%), close to Explorer's content pane
            // (~#1B1B1B over Mica): calmer, less desktop tint behind the files
            content_bg: hexa(0x141414, 0.45),
            address_bar_bg: None,
            address_bg: hexa(0x000000, 0.0),
            toolbar_bg: hexa(0x000000, 0.0),
            card_bg: popup_colours::DARK,
            custom_card: false,
            black: false,
            bar_bg: hexa(0x2C2C2C, 0.0),
            tile_bg: hexa(0xFFFFFF, 0.0512),
            tile_hover: hexa(0xFFFFFF, 0.0837),
            border: hexa(0xFFFFFF, 0.08),
            divider: hexa(0xFFFFFF, 0.07),
            text: hexa(0xFFFFFF, 0.94),
            text_secondary: hexa(0xFFFFFF, 0.70),
            text_tertiary: hexa(0xFFFFFF, 0.46),
            accent: hex(accent),
            // Fluent: text on a light accent fill is dark
            accent_text: hexa(0x000000, 0.90),
            hover: hexa(0xFFFFFF, 0.06),
            pressed: hexa(0xFFFFFF, 0.10),
            selection: hexa(0xFFFFFF, 0.085),
            selection_border: hexa(accent, 0.55),
            tab_active: hexa(0xFFFFFF, 0.06),
            danger: hex(0xFF99A4),
            liquid: false,
        }
    }

    /// The shade of every other row with Settings → "Alternating row colors": a faint wash of the text color, so it shows on any
    /// theme, light, dark or the user's own.
    pub fn stripe(&self) -> Hsla {
        Hsla { a: if self.dark { 0.035 } else { 0.03 }, ..self.text }
    }

    /// `hover` over a striped row: the same step darker (or lighter) than the stripe as `hover` is over a plain row.
    pub fn stripe_hover(&self) -> Hsla {
        Hsla { a: self.hover.a + self.stripe().a, ..self.hover }
    }

    pub fn dialog_button_hover(&self) -> Hsla {
        Hsla { a: 0.18, ..self.text }
    }

    pub fn dialog_button_pressed(&self) -> Hsla {
        Hsla { a: 0.28, ..self.text }
    }

    pub fn dialog_colored_border(&self) -> Hsla {
        Hsla { a: 0.6, ..self.accent_text }
    }

    pub fn dialog_primary_hover(&self, style: StyleRefinement) -> StyleRefinement {
        style.bg(self.dialog_colored_button(self.accent, false))
    }

    pub fn dialog_colored_button(&self, background: Hsla, pressed: bool) -> Hsla {
        let tint = Hsla { h: 0., s: 0., l: if self.accent_text.l > 0.5 { 0. } else { 1. }, a: if pressed { 0.42 } else { 0.28 } };
        let base: Rgba = background.into();
        base.blend(tint.into()).into()
    }

    pub(crate) fn for_appearance(pref: crate::settings::ThemePref, _appearance: impl FnOnce() -> WindowAppearance) -> Self {
        match pref {
            crate::settings::ThemePref::Light => Self::light(),
            crate::settings::ThemePref::Dark => Self::dark(),
            crate::settings::ThemePref::Black => Self::black(),
            // Linux: the desktop's own setting (KDE, pywal, GNOME: rf_win::accent), since without a settings portal GPUI says light
            #[cfg(target_os = "linux")]
            crate::settings::ThemePref::System => {
                if rf_win::accent::apps_use_dark() { Self::dark() } else { Self::light() }
            }
            #[cfg(not(target_os = "linux"))]
            crate::settings::ThemePref::System => {
                if rf_ui::theme::dark(_appearance()) { Self::dark() } else { Self::light() }
            }
        }
    }

    pub fn for_window(window: &Window) -> Self {
        let mut p = Self::for_appearance(crate::settings::theme_override(), || window.appearance());
        let explorer_look = crate::settings::windows_file_explorer_theme();
        // with Explorer's measures, its black text (the classic File Explorer draws names in black, not 1A1A1A)
        if explorer_look && !p.dark && crate::settings::explorer_metrics() {
            p.text = hex(0x000000);
        }
        if explorer_look && !p.dark {
            let material = light_explorer_uses_material();
            apply_explorer_light(&mut p, window.is_window_active(), material);
        }
        if crate::settings::solid_backdrop() {
            // "Solid" material: Windows 11's plain window color instead of Mica. The Black theme stays pure black:
            // its bars and rail are clear, so a grey window ground showed through them as a tinted band (issue 2768)
            p.window_bg = solid_window_bg(&p, crate::settings::theme_override() == crate::settings::ThemePref::Black);
        }
        // Linux (issue 2): no Mica or Acrylic is painted behind the window there; the window is see-through and the compositor's blur
        // (Hyprland, KWin) shows through it instead, so the window's own tint carries the material: nearly opaque for Mica, clearer
        // for Mica Alt and Acrylic, clearest for Glass
        #[cfg(target_os = "linux")]
        if !crate::settings::solid_backdrop() {
            use crate::settings::BackdropPref;
            let a = match crate::settings::backdrop_kind() {
                BackdropPref::Mica => 0.84,
                BackdropPref::MicaAlt => 0.74,
                BackdropPref::Acrylic => 0.62,
                BackdropPref::Glass => 0.45,
                BackdropPref::Solid => 1.0,
            };
            // the grey takes a little of the desktop's accent (the pywal / KDE / GNOME colour), as Windows' Mica takes a little of the
            // wallpaper: a new theme changes the window's colour too, not only its folders and buttons
            let (grey, share) = if p.dark { (0x202020, 0.14) } else { (0xF3F3F3, 0.08) };
            let base = system_accent().map_or(grey, |acc| mix_rgb(grey, acc.base(), share));
            p.window_bg = Hsla { a, ..hex(base) };
        }
        // the user's theme folder: its colours over these (issues 93 and 94)
        crate::themes::apply(&mut p);
        if crate::settings::theme_override() == crate::settings::ThemePref::Black {
            // (opaque black whatever the material: no glass, no washes)
            return p;
        }
        let hwnd = crate::look::window::hwnd_of(window);
        // one place decides the look of the controls: every control asks the palette
        p.liquid = crate::glass::liquid(hwnd);
        if crate::glass::shown(hwnd) {
            // Over the glass the two washes are the veil: Mica is already a quiet, nearly opaque tone, the glass is the live screen.
            // At the strength made for Mica they hid two thirds of it in the dark theme (too black), so the default is half
            // of that; the HyperGlass "surface wash" setting moves it either way.
            (p.window_bg.a, p.content_bg.a) = glass_washes(p.dark, crate::settings::hg_surface());
            p.sidebar_bg.a = 0.0;
            if explorer_look {
                p.titlebar_bg.a = 0.0;
                p.address_bg = Hsla { a: glass_bar_wash(crate::settings::hg_surface()), ..p.card_bg };
                p.toolbar_bg = Hsla { a: glass_bar_wash(crate::settings::hg_surface()), ..p.card_bg };
            }
            p.bar_bg = Hsla { a: glass_bar_wash(crate::settings::hg_surface()), ..p.card_bg };
        }
        p
    }
}

impl Palette {
    /// The palette of a window that is MATTE whatever material the user chose: its own plain colour as the window's surface, the
    /// one the "Solid" material has. For the Open / Save window: it opens over another program's window, and a see-through material showed that program
    /// and the desktop through the file list.
    pub fn matte(mut self) -> Self {
        self.window_bg = solid_window_bg(&self, black_popups());
        self
    }

    /// Address bar background: `address_bar_bg` from `theme.toml` when set, else `content_bg` (issue 4162).
    pub fn address_bar_fill(&self) -> Hsla {
        self.address_bar_bg.unwrap_or(self.content_bg)
    }
}

/// The plain window ground of the "Solid" material: Windows 11's own colour, or pure black on the Black theme.
fn solid_window_bg(p: &Palette, black_theme: bool) -> Hsla {
    if black_theme {
        hex(0x000000)
    } else if p.dark {
        hex(0x202020)
    } else {
        hex(0xF3F3F3)
    }
}

/// Whether the light Windows File Explorer look lets a backdrop material (Mica, Mica Alt, Acrylic) show through.
pub fn light_explorer_uses_material() -> bool {
    !crate::settings::solid_backdrop()
}

/// Applies the light Windows File Explorer look palette overrides.
///
/// With a backdrop material (`material`), the titlebar, address bar, toolbar, sidebar, content pane and active tab keep the light
/// palette's translucent fills so the chosen material shows continuously across the window just as in the dark theme (issue 390).
/// Without materials, or when "Solid" is chosen, Explorer's opaque light colours stay.
fn apply_explorer_light(p: &mut Palette, window_active: bool, material: bool) {
    if p.dark {
        return;
    }
    if material {
        let light = Palette::light();
        p.titlebar_bg = light.titlebar_bg;
        p.sidebar_bg = light.sidebar_bg;
        p.content_bg = light.content_bg;
        p.address_bg = light.address_bg;
        p.toolbar_bg = light.toolbar_bg;
        p.tab_active = light.tab_active;
        return;
    }
    p.titlebar_bg = if window_active { hex(0xCCDEEC) } else { hex(0xE8E8E8) };
    p.sidebar_bg = hex(0xFFFFFF);
    p.content_bg = hex(0xFFFFFF);
    p.address_bg = hex(0xF0F5F9);
    p.toolbar_bg = hex(0xFCFDFF);
    p.tab_active = if window_active { hex(0xF0F5F9) } else { hex(0xF8F8F8) };
}

/// The material a window asks Windows for: the wanted one where Windows has materials, none where it has not (`rf_win::osver`,
/// issue 24). There the palette paints the window itself (`settings::solid_backdrop`), and asking for "none" also switches off a
/// blur-behind that an earlier choice may have left on the window. A see-through window (glass, an overlay) stays what it is.
pub fn window_material(wanted: WindowBackgroundAppearance) -> WindowBackgroundAppearance {
    match wanted {
        WindowBackgroundAppearance::Transparent | WindowBackgroundAppearance::Opaque => wanted,
        _ if crate::settings::materials_available() => wanted,
        _ => WindowBackgroundAppearance::Opaque,
    }
}

/// [`window_material`] for a window other than the main one (Properties, Downloads, DirectLook): an opaque one with "ClearType text"
/// while the material is Solid, so that GPUI draws its text with ClearType. These windows paint their own ground in Solid anyway.
pub fn cleartype_material(wanted: WindowBackgroundAppearance) -> WindowBackgroundAppearance {
    if cleartype_solid() { WindowBackgroundAppearance::Opaque } else { window_material(wanted) }
}

/// The material of the Properties window. On Linux there are no system materials, so [`cleartype_material`] is always opaque, yet the
/// main window still shows Acrylic as a plain see-through window (`main_window_material`); Properties follows it, or it stayed solid
/// beside a see-through main window. Windows keeps asking [`cleartype_material`] (Windows 10 has Acrylic in the main window only, issue 78).
pub fn properties_material() -> WindowBackgroundAppearance {
    if properties_acrylic() { WindowBackgroundAppearance::Blurred } else { cleartype_material(WindowBackgroundAppearance::MicaBackdrop) }
}

/// Whether Properties is see-through now: see [`properties_material`].
pub fn properties_acrylic() -> bool {
    properties_acrylic_for(cfg!(target_os = "linux"), crate::settings::backdrop_kind(), black_popups())
}

/// Pure check behind [`properties_acrylic`]. The Black theme stays opaque, as in the main window.
fn properties_acrylic_for(linux: bool, kind: crate::settings::BackdropPref, black: bool) -> bool {
    linux && !black && kind == crate::settings::BackdropPref::Acrylic
}

/// Whether the Properties and HyperDownload windows get HyperGlass now: the same switch as the main window (the Glass material, or
/// `RUSTYFILES_GLASS=1` for one run), never in the Black theme, and only where the engine runs (Windows). They open on Mica and
/// turn see-through once the engine has drawn (`glass_watch::WindowGlass`).
pub fn window_glass() -> bool {
    let kind = if crate::glass::forced() { crate::settings::BackdropPref::Glass } else { crate::settings::backdrop_kind() };
    window_glass_for(cfg!(windows), kind, crate::settings::glass_available(), black_popups())
}

/// Pure check behind [`window_glass`].
fn window_glass_for(windows: bool, kind: crate::settings::BackdropPref, available: bool, black: bool) -> bool {
    windows && available && !black && kind == crate::settings::BackdropPref::Glass
}

/// Whether [`cleartype_material`] makes windows opaque now.
pub fn cleartype_solid() -> bool {
    crate::settings::solid_cleartype() && crate::settings::solid_backdrop()
}

/// Whether the Black (OLED) theme is chosen: its non-glass popups are opaque and pure black instead of Acrylic or grey.
pub fn black_popups() -> bool {
    crate::settings::theme_override() == crate::settings::ThemePref::Black
}

/// Resolve once so the window, its controls and its paint agree even if the
/// preference changes between opening and drawing (issues 380 and 3660).
pub fn popup(cx: &App, owner_glass: bool, explorer: bool) -> Popup {
    let choice = cx.global::<rf_ui::Theme>().material;
    let surface = choice.resolve(owner_glass, explorer, crate::settings::materials_available(),
        cfg!(windows) && crate::settings::glass_available());
    match surface {
        Popup::Mica | Popup::MicaAlt | Popup::Acrylic if black_popups() => Popup::Plain,
        _ => surface,
    }
}

fn caption_labels() -> Labels {
    use crate::t;
    use std::cell::Cell;

    thread_local! {
        static CACHE: Cell<Option<(rf_i18n::Lang, Labels)>> = const { Cell::new(None) };
    }
    let language = rf_i18n::active();
    if let Some((cached, labels)) = CACHE.get() && cached == language {
        return labels;
    }
    let labels = Labels {
        minimize: t!("Simge durumuna küçült"),
        maximize: t!("Ekranı kapla"),
        restore: t!("Geri yükle"),
        close: t!("Kapat"),
    };
    CACHE.set(Some((language, labels)));
    labels
}

impl Palette {
    pub(crate) fn title_bar(&self, height: Pixels, content: impl IntoElement) -> TitleBar {
        TitleBar {
            surface: Surface::Window { background: self.titlebar_bg, text: self.text, hover: self.hover, pressed: self.pressed },
            labels: caption_labels(),
            height,
            content: content.into_any_element(),
        }
    }

    pub(crate) fn toggle_colors(&self, idle: Hsla) -> rf_ui::toggle::Colors {
        rf_ui::toggle::Colors {
            idle, disabled: self.text_tertiary, accent: self.accent, selection: self.selection,
            selection_border: self.selection_border, hover: self.hover, pressed: self.pressed,
        }
    }

    pub(crate) fn dialog_colors(&self) -> rf_ui::dialog::Colors {
        rf_ui::dialog::Colors {
            card: self.card_bg, text: self.text, border: self.border, danger: self.danger,
            normal: [self.hover, self.dialog_button_hover(), self.dialog_button_pressed()],
            accent: [self.accent, self.dialog_colored_button(self.accent, false), self.dialog_colored_button(self.accent, true)],
            accent_text: self.accent_text,
        }
    }

    fn ui_theme(&self, font_family: SharedString, material: rf_ui::look::Material) -> rf_ui::Theme {
        rf_ui::Theme {
            dark: self.dark, material, card: self.popup_fill(Popup::Card, None), text: self.text,
            text_secondary: self.text_secondary, border: self.border, accent: self.accent,
            font_family, animations: crate::settings::animations,
        }
    }

    pub(crate) fn install(&self, family: SharedString, cx: &mut App) {
        let material = crate::settings::popup_material(cx.global::<crate::settings::Settings>().menu_material);
        let ui = self.ui_theme(family, material);
        if let Some(old) = cx.try_global::<rf_ui::Theme>() {
            if old.same_appearance(&ui) {
                return;
            }
            cx.refresh_windows();
        }
        cx.set_global(ui);
    }

    pub fn popup_fill(&self, surface: Popup, glass: Option<&crate::glass_watch::PopupGlass>) -> Hsla {
        let look = Look { dark: self.dark, card: self.card_bg, tint_glass: self.custom_card, black_ground: self.black.then_some(self.window_bg) };
        look.fill(surface, glass.is_none_or(|g| g.fallback()))
    }
}

/// [`window_material`] for a MAIN window: on a Windows without materials it may still have Acrylic, the old blur behind it, when that
/// is the chosen material (`settings::main_window_only`, issue 78). Popups never ask this.
pub fn main_window_material(wanted: WindowBackgroundAppearance) -> WindowBackgroundAppearance {
    match wanted {
        WindowBackgroundAppearance::Blurred if !crate::settings::materials_available() => WindowBackgroundAppearance::Blurred,
        _ => window_material(wanted),
    }
}

/// Style an interactive popup. On Windows 10 the system cannot hide its border or round its corners (issue 4333).
pub fn style_popup(window: &Window, cx: &mut App, dark: bool, small_corners: bool) -> isize {
    let hwnd = crate::look::window::hwnd_of(window);
    rf_win::window::set_dark_mode(hwnd, dark);
    #[cfg(windows)]
    if hwnd != 0 {
        use rf_ui::winapi::{PopupFrame, popup_frame};
        match popup_frame(rf_win::osver::build(), small_corners) {
            PopupFrame::Unchanged => {}
            PopupFrame::SystemBorder => rf_win::window::set_border_color(hwnd, 0xFFFF_FFFF),
            PopupFrame::Fit { radius_dip } => {
                let handle = window.window_handle();
                // A frame change can call back into GPUI. Only fit the same, still open popup.
                cx.spawn(async move |cx| {
                    if handle.update(cx, |_, w, _| crate::look::window::hwnd_of(w)).ok() == Some(hwnd) {
                        if let Err(e) = rf_win::window::fit_popup_frame(hwnd, radius_dip) {
                            log::warn!("popup frame: {e}");
                        }
                    }
                }).detach();
            }
        }
    }
    hwnd
}

/// The alpha of `window_bg` and `content_bg` over a window that shows glass, for the surface value (0..=100) of the HyperGlass
/// settings. 50 is the veil the app shipped with (dark 0.18 / 0.22, light 0.20 / 0.35), 0 is no veil at all and 100 is the strength made
/// for Mica (dark 0.40 / 0.45, light 0.30 / 0.50: the values in `Palette::dark` and `light`); each side of 50 is a straight line. A
/// value above 100 counts as 100.
pub fn glass_washes(dark: bool, surface: u8) -> (f32, f32) {
    let ((w50, c50), (w100, c100)) = if dark { ((0.18, 0.22), (0.40, 0.45)) } else { ((0.20, 0.35), (0.30, 0.50)) };
    let v = f32::from(surface.min(100));
    let lerp = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
    if v <= 50.0 {
        let t = v / 50.0;
        (lerp(0.0, w50, t), lerp(0.0, c50, t))
    } else {
        let t = (v - 50.0) / 50.0;
        (lerp(w50, w100, t), lerp(c50, c100, t))
    }
}

/// The alpha of `Palette::bar_bg` over glass. It follows the surface value too, but never gets thin: 0.40 at 0, 0.55 at the default 50
/// and 0.70 at 100, so a bar's text is readable whatever the picture behind the glass is.
pub fn glass_bar_wash(surface: u8) -> f32 {
    0.40 + 0.30 * f32::from(surface.min(100)) / 100.0
}

/// Icon tint per file category (SwiftUI-style colored symbols).
pub fn kind_color(cat: crate::icons::Category, dark: bool) -> Hsla {
    use crate::icons::Category::*;
    let c = match cat {
        Folder => 0xF2B33D,
        Image => 0xAF52DE,
        Video => 0xFF375F,
        Audio => 0xFF9F0A,
        Archive => 0xA2845E,
        Code => 0x30B0C7,
        Document => 0x0A84FF,
        Spreadsheet => 0x30D158,
        Pdf => 0xFF453A,
        // (discussion 1218: in System32 every row was the same grey; a program and a text file get a colour of their own, and only
        // what has no kind stays grey. Indigo is a hue no other kind uses; the slate blue of text stays calm, as text files are many)
        Executable => 0x5E5CE6,
        Text => 0x7D8FB3,
        Other => 0x8E8E93,
    };
    // Linux (issue 2): folders wear the desktop's accent (KDE, pywal, GNOME, or the one chosen in Settings), so they change with
    // the theme instead of staying yellow
    #[cfg(target_os = "linux")]
    if matches!(cat, Folder) {
        if let Some(a) = system_accent() {
            return hex(if dark { a.light2() } else { a.dark1() });
        }
    }
    let mut h = hex(c);
    if !dark && matches!(cat, Folder) {
        h.l *= 0.92;
    }
    h
}

/// The selection marker shared by every list (sidebar, details, columns, menus): a short
/// rounded accent bar on the left edge of a selected row. The row must be `relative()`.
pub fn selection_pill(p: &Palette) -> Div {
    selection_pill_joined(p, false, false)
}

/// The pill of a selected row whose neighbour above or below is selected too: it reaches nearly to that edge with a square end, so
/// that a run of selected rows reads as ONE line cut between its rows, each row still counted by its own piece. The gaps should
/// look cut, not like separate lines (they were rounded pills 4 px apart).
pub fn selection_pill_joined(p: &Palette, above: bool, below: bool) -> Div {
    let (top, bottom) = pill_insets(above, below);
    let r = px(1.5);
    div()
        .absolute()
        .left(px(0.))
        .top(px(top))
        .bottom(px(bottom))
        .w(px(3.))
        .when(!above, |d| d.rounded_tl(r).rounded_tr(r))
        .when(!below, |d| d.rounded_bl(r).rounded_br(r))
        .bg(p.accent)
}

/// How far the pill stays from the row's top and bottom: 8 px on a side with no selected neighbour, 1 px towards one (a 2 px cut).
pub fn pill_insets(above: bool, below: bool) -> (f32, f32) {
    (if above { 1. } else { 8. }, if below { 1. } else { 8. })
}

pub use rf_ui::tokens::radius::{MEDIUM as RADIUS, SMALL as RADIUS_SM};
pub const ROW_H: Pixels = px(30.);
pub use rf_ui::tokens::caption::HEIGHT as TITLEBAR_H;

/// The file manager window's tab row: [`TITLEBAR_H`], or 32 with "Compact window" (the tabs are 28 high and stand at its bottom).
/// `top` laid over `base` at `amount` (0..=1) of its opacity, as one layer is painted over another: the accent washes of the window's
/// top (`Settings::accent_active_tab` and its neighbours). A clear `base` (a bar over Mica) gets the wash alone, so the backdrop still
/// shows through it.
pub fn wash(base: Hsla, top: Hsla, amount: f32) -> Hsla {
    let (b, t) = (base.to_rgb(), top.to_rgb());
    let a = amount.clamp(0., 1.) * t.a;
    let out = a + b.a * (1. - a);
    if out <= 0. {
        return base;
    }
    let ch = |tc: f32, bc: f32| (tc * a + bc * b.a * (1. - a)) / out;
    Rgba { r: ch(t.r, b.r), g: ch(t.g, b.g), b: ch(t.b, b.b), a: out }.into()
}

/// How strong the accent wash of the window's top is: light, so it tints rather than paints (a stronger one was found too much), and a
/// little stronger in the dark theme, where a pale wash disappears.
pub fn accent_wash_amount(p: &Palette) -> f32 {
    if p.dark { 0.12 } else { 0.08 }
}

pub fn titlebar_h() -> Pixels {
    if crate::settings::compact_window() { rf_ui::tokens::caption::COMPACT_HEIGHT } else { TITLEBAR_H }
}

/// The address bar's row (`explorer`: the Windows File Explorer look, which keeps its own).
pub fn address_row_h(explorer: bool) -> f32 {
    if explorer {
        60.
    } else if crate::settings::compact_window() {
        40.
    } else {
        48.
    }
}

/// The height of the command bar's buttons: 32, or 28 in a bar of 36 (Settings › "Command bar height").
pub fn command_button_px() -> f32 {
    if crate::settings::command_bar_height() == 36 { 28. } else { 32. }
}

/// The command bar's row (`explorer`: as in [`address_row_h`]), unless Settings › "Command bar height" sets it. In the Explorer
/// look its 32 px buttons have 8 px above and below (it was 58, 13 px a side, more room than the buttons need).
pub fn command_bar_h(explorer: bool) -> f32 {
    // Settings › "Command bar height" (issue 693)
    if let h @ 1.. = crate::settings::command_bar_height() {
        return f32::from(h);
    }
    if explorer {
        48.
    } else if crate::settings::compact_window() {
        38.
    } else {
        44.
    }
}

#[cfg(test)]
mod tests {
    use super::{Palette, apply_explorer_light, glass_bar_wash, glass_washes, hex, properties_acrylic_for, solid_window_bg, window_glass_for};

    #[test]
    fn caption_names_follow_language_changes_in_an_open_window() {
        use rf_i18n::{Lang, active, set};
        let previous = active();
        set(Lang::Tr);
        let tr = super::caption_labels();
        set(Lang::En);
        let en = super::caption_labels();
        set(previous);
        assert_eq!((tr.minimize, tr.maximize, tr.restore, tr.close), ("Simge durumuna küçült", "Ekranı kapla", "Geri yükle", "Kapat"));
        assert_eq!((en.minimize, en.maximize, en.restore, en.close), ("Minimize", "Maximize", "Restore", "Close"));
    }

    #[test]
    fn built_in_popup_colours_keep_their_original_washes() {
        use rf_ui::look::Popup;
        for (p, card, ground) in [(Palette::light(), 0xF9F9F9, 0xF9F9F9), (Palette::dark(), 0x2C2C2C, 0x2C2C2C),
            (Palette::black(), 0x0A0A0A, 0x000000)] {
            assert_eq!(p.popup_fill(Popup::Card, None), hex(card));
            assert_eq!(p.popup_fill(Popup::Plain, None), hex(ground));
            for surface in [Popup::Acrylic, Popup::Mica, Popup::MicaAlt] {
                assert_eq!(p.popup_fill(surface, None), gpui::Hsla { a: if ground == 0 { 1. } else { 0.8 }, ..hex(ground) });
            }
            let fallback = p.popup_fill(Popup::Glass, None);
            assert_eq!(fallback.a, if p.dark { 0.82 } else { 0.86 });
            let expected = if p.dark { hex(0x1C1C1E) } else { hex(0xF5F5F7) };
            assert!((fallback.l - expected.l).abs() < 0.0001 && (fallback.s - expected.s).abs() < 0.0001);
        }
    }

    #[test]
    fn fixed_themes_ignore_the_system_and_black_keeps_its_own_card() {
        use crate::settings::ThemePref;
        for (pref, dark, black) in [(ThemePref::Light, false, false), (ThemePref::Dark, true, false), (ThemePref::Black, true, true)] {
            let palette = Palette::for_appearance(pref, || panic!("fixed theme queried the system"));
            assert_eq!((palette.dark, palette.black), (dark, black));
        }
        assert_ne!(Palette::black().card_bg, Palette::dark().card_bg);
    }

    #[test]
    fn tooltip_cards_keep_the_palette_and_selected_family_together() {
        let mut custom = Palette::dark();
        custom.card_bg = hex(0x37253B).opacity(0.4);
        custom.text = hex(0xFFE4E8);
        custom.border = hex(0x775680);
        custom.accent = hex(0x9966DD);
        for p in [Palette::light(), Palette::dark(), Palette::black(), custom] {
            let theme = p.ui_theme("Inal Sans".into(), rf_ui::look::Material::Mica);
            assert_eq!(theme.dark, p.dark);
            assert_eq!(theme.material, rf_ui::look::Material::Mica);
            assert_eq!(theme.accent, p.accent);
            assert_eq!(theme.selection(), gpui::Hsla { a: if p.dark { 0.45 } else { 0.32 }, ..p.accent });
            assert_eq!(theme.card, gpui::Hsla { a: 1., ..p.card_bg });
            assert_eq!(theme.text, p.text);
            assert_eq!(theme.text_secondary, p.text_secondary);
            assert_eq!(theme.border, p.border);
            assert_eq!(theme.font_family.as_str(), "Inal Sans");
        }
    }

    #[test]
    fn other_windows_get_glass_only_for_the_glass_material_on_windows_outside_black() {
        use crate::settings::BackdropPref as B;
        assert!(window_glass_for(true, B::Glass, true, false));
        // no engine (Linux), the plain-fallback switch, or the Black theme: the window keeps its Mica as before
        assert!(!window_glass_for(false, B::Glass, true, false));
        assert!(!window_glass_for(true, B::Glass, false, false));
        assert!(!window_glass_for(true, B::Glass, true, true));
        for kind in [B::Mica, B::MicaAlt, B::Acrylic, B::Solid] {
            assert!(!window_glass_for(true, kind, true, false));
        }
    }

    #[test]
    fn properties_is_see_through_only_for_acrylic_on_linux() {
        use crate::settings::BackdropPref as B;
        assert!(properties_acrylic_for(true, B::Acrylic, false));
        assert!(!properties_acrylic_for(true, B::Acrylic, true));
        assert!(!properties_acrylic_for(true, B::Mica, false));
        assert!(!properties_acrylic_for(true, B::Solid, false));
        assert!(!properties_acrylic_for(false, B::Acrylic, false));
    }

    #[test]
    fn primary_dialog_hover_does_not_cover_the_fill_or_focus_ring() {
        use gpui::{StyleRefinement, Styled};
        for p in [Palette::light(), Palette::dark(), Palette::black()] {
            let hover = p.dialog_primary_hover(StyleRefinement::default());
            assert!(hover.background.is_some());
            assert!(hover.border_color.is_none());
            let focused = p.dialog_primary_hover(StyleRefinement::default().border_color(p.text));
            assert_eq!(focused.border_color, Some(p.text));
        }
    }

    #[test]
    fn dialog_button_hover_is_visible_on_dialog_surfaces() {
        use gpui::{Rgba, rgb};
        let mut custom = Palette::light();
        custom.card_bg = rgb(0xe7d8c6).into();
        custom.text = rgb(0x303f70).into();
        for p in [Palette::light(), Palette::dark(), Palette::black(), custom] {
            let surface: Rgba = p.card_bg.into();
            for base in [surface, surface.blend(p.hover.into())] {
                let normal = base.blend(p.hover.into());
                let hover = base.blend(p.dialog_button_hover().into());
                let pressed = base.blend(p.dialog_button_pressed().into());
                let difference = |a: Rgba, b: Rgba| (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs());
                assert!(difference(normal, hover) >= 0.06, "{normal:?} -> {hover:?}");
                assert!(difference(hover, pressed) >= 0.04, "{hover:?} -> {pressed:?}");
            }
        }
    }

    #[test]
    fn colored_dialog_buttons_show_hover_and_keep_text_contrast() {
        use gpui::Rgba;
        let luminance = |c: Rgba| {
            let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
        };
        let contrast = |a: Rgba, b: Rgba| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for p in [Palette::light(), Palette::dark(), Palette::black()] {
            let text: Rgba = p.accent_text.into();
            for color in [p.accent, p.danger] {
                let base: Rgba = color.into();
                let hover: Rgba = p.dialog_colored_button(color, false).into();
                let pressed: Rgba = p.dialog_colored_button(color, true).into();
                let hover_border = hover.blend(p.dialog_colored_border().into());
                let keyboard_border = hover.blend(p.text.into());
                let difference = |a: Rgba, b: Rgba| (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs());
                assert!(difference(base, hover) >= 0.06, "{base:?} -> {hover:?}");
                assert!(difference(hover, pressed) >= 0.03, "{hover:?} -> {pressed:?}");
                assert!(difference(hover, hover_border) >= 0.10, "{hover:?} -> {hover_border:?}");
                assert!(difference(hover_border, keyboard_border) >= 0.10, "{hover_border:?} vs {keyboard_border:?}");
                assert!(contrast(hover, text) >= contrast(base, text) - 0.01);
            }
        }
    }

    #[test]
    fn light_explorer_look_keeps_bars_and_tabs_translucent_over_materials() {
        for active in [false, true] {
            let mut p = Palette::light();
            apply_explorer_light(&mut p, active, true);
            assert_eq!(p.titlebar_bg.a, 0.0, "active={active}");
            assert_eq!(p.sidebar_bg.a, 0.0, "active={active}");
            assert_eq!(p.address_bg.a, 0.0, "active={active}");
            assert_eq!(p.toolbar_bg.a, 0.0, "active={active}");
            assert!(p.content_bg.a < 1.0, "active={active}");
            assert!(p.tab_active.a < 1.0, "active={active}");
        }
        // Solid / no materials: Explorer's opaque light colours stay
        let mut solid_inactive = Palette::light();
        apply_explorer_light(&mut solid_inactive, false, false);
        assert_eq!(solid_inactive.titlebar_bg.a, 1.0);
        assert_eq!(solid_inactive.address_bg.a, 1.0);
        assert_eq!(solid_inactive.toolbar_bg.a, 1.0);
        assert_eq!(solid_inactive.tab_active.a, 1.0);
        assert_eq!(solid_inactive.sidebar_bg.a, 1.0);
        assert_eq!(solid_inactive.content_bg.a, 1.0);

        let mut solid_active = Palette::light();
        apply_explorer_light(&mut solid_active, true, false);
        assert_ne!(solid_active.titlebar_bg, solid_inactive.titlebar_bg);
        assert_ne!(solid_active.tab_active, solid_inactive.tab_active);
        assert_eq!(solid_active.address_bg.a, 1.0);
    }

    #[test]
    fn solid_material_keeps_the_black_theme_pure_black() {
        assert_eq!(solid_window_bg(&Palette::black(), true), hex(0x000000));
        assert_eq!(solid_window_bg(&Palette::dark(), false), hex(0x202020));
        assert_eq!(solid_window_bg(&Palette::light(), false), hex(0xF3F3F3));
    }

    #[test]
    fn a_run_of_selected_rows_has_long_pills_with_small_gaps_and_a_lone_row_its_short_one() {
        assert_eq!(super::pill_insets(false, false), (8., 8.));
        assert_eq!(super::pill_insets(true, true), (1., 1.));
        // the gap between two pills in a run: one row's bottom and the next one's top
        let gap = super::pill_insets(false, true).1 + super::pill_insets(true, false).0;
        assert_eq!(gap, 2.);
    }

    #[test]
    fn a_bar_over_glass_always_keeps_a_wash_of_its_own() {
        assert!((glass_bar_wash(0) - 0.40).abs() < 1e-6);
        assert!((glass_bar_wash(50) - 0.55).abs() < 1e-6);
        assert!((glass_bar_wash(100) - 0.70).abs() < 1e-6);
        assert_eq!(glass_bar_wash(200), glass_bar_wash(100));
        assert!((0..=100u8).all(|v| glass_bar_wash(v) >= 0.40), "readable at every setting");
    }

    #[test]
    fn the_default_surface_is_the_shipped_veil_exactly() {
        assert_eq!(glass_washes(true, 50), (0.18, 0.22));
        assert_eq!(glass_washes(false, 50), (0.20, 0.35));
        assert_eq!(glass_washes(true, crate::settings::HG_DEFAULT[4]), (0.18, 0.22), "and 50 is what the settings default to");
    }

    #[test]
    fn the_ends_are_no_veil_and_the_mica_strength() {
        assert_eq!(glass_washes(true, 0), (0.0, 0.0));
        assert_eq!(glass_washes(false, 0), (0.0, 0.0));
        assert_eq!(glass_washes(true, 100), (0.40, 0.45));
        assert_eq!(glass_washes(false, 100), (0.30, 0.50));
        assert_eq!(glass_washes(true, 255), glass_washes(true, 100), "a value out of range counts as the end");
    }

    #[test]
    fn the_veil_only_grows_with_the_value_and_stays_a_valid_alpha() {
        for dark in [true, false] {
            let mut last = (-1.0f32, -1.0f32);
            for v in 0..=100u8 {
                let (w, c) = glass_washes(dark, v);
                assert!(w >= last.0 && c >= last.1, "dark={dark} v={v}: {w} {c} after {last:?}");
                assert!((0.0..=1.0).contains(&w) && (0.0..=1.0).contains(&c));
                last = (w, c);
            }
        }
        // a quarter of the way is half of the shipped veil, three quarters is halfway to the Mica strength
        let (w, c) = glass_washes(true, 25);
        assert!((w - 0.09).abs() < 1e-6 && (c - 0.11).abs() < 1e-6, "{w} {c}");
        let (w, c) = glass_washes(false, 75);
        assert!((w - 0.25).abs() < 1e-6 && (c - 0.425).abs() < 1e-6, "{w} {c}");
    }
}

/// The display a popup of `owner` (a menu level, a flyout, a dropdown) is opened on: the owner's own.
///
/// WHY IT IS NAMED (issue 47, a 1920x1080 monitor at 100% beside a 3440x1440 one at 125%): positions are logical pixels, and on
/// Windows a monitor's logical pixels are its device pixels divided by its own scale, so the two monitors' logical ranges overlap. A
/// popup that names no display is put on the first display whose scale makes its position land on it, and a submenu meant for the
/// 100% monitor landed on the 125% one, a screen away and a quarter larger ("the menu breaks and shifts down"). The owner's
/// coordinates are its display's, so that display is the one that reads them right.
pub fn popup_display(owner: &Window, cx: &App) -> Option<DisplayId> {
    owner.display(cx).map(|d| d.id())
}
