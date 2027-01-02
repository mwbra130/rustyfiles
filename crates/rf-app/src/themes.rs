//! Theme folders: colours and icons of the user's own (issues 93 and 94: "a theme folder that loads colors and icons" as the first
//! step towards themes and icon packs).
//!
//! A theme is a folder in `<settings folder>\themes\` (Settings > Appearance > Theme folder picks one):
//! * `theme.toml`: optional font family and text size at the top level, and colours over the built-in palette, in a `[dark]` and a `[light]` table (one is enough), each key a colour of the
//!   palette (`accent`, `text`, `window_bg` ...: [`COLOR_KEYS`]) and each value `#RRGGBB` or `#RRGGBBAA`;
//! * `fonts/`: optional TrueType or OpenType faces of the selected family.
//! * `icons\`: pictures (`.png`, `.svg` or `.ico`) for folders (`folder`), for file types by extension (`pdf`, `zip` ...) and for
//!   every other file (`file`). A program's own icon (an .exe's, a shortcut's) stays unless the theme has a picture for exactly
//!   its extension.
//! * `[[file_colors]]` in `theme.toml`: a colour for the names of files by their extension (issue 2324), used only while Settings >
//!   Appearance > "Colour file names by type" is on.
//!
//! Read when the setting changes; a theme that cannot be read is no theme (and says why in the log). `docs/themes.md` has an
//! example.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use gpui::Hsla;

use crate::theme::Palette;

mod fonts;
pub use fonts::{personal_fonts, prepare_font};

/// The palette's colours a theme may set, by their names in `theme.toml`.
pub const COLOR_KEYS: &[&str] = &[
    "window_bg", "titlebar_bg", "sidebar_bg", "content_bg", "address_bar_bg", "card_bg", "bar_bg", "tile_bg", "tile_hover", "border", "divider", "text",
    "text_secondary", "text_tertiary", "accent", "accent_text", "hover", "menu_hover_bg", "menu_hover_text", "pressed", "selection", "selection_border", "tab_active",
    "danger",
];

const ICON_EXTS: &[&str] = &["png", "svg", "ico"];

#[derive(Default, Debug)]
pub struct Theme {
    pub name: String,
    dark: Vec<(String, Hsla)>,
    light: Vec<(String, Hsla)>,
    // The dock can read just the glass tint without rebuilding a window palette.
    cards: [Option<Hsla>; 2],
    font: Option<String>,
    text_percent: Option<u16>,
    font_started: std::sync::OnceLock<()>,
    resolved_font: std::sync::OnceLock<Option<String>>,
    /// "folder", "file" or an extension (lower case) -> its picture.
    icons: HashMap<String, PathBuf>,
    /// The colours of file names by extension (`[[file_colors]]`).
    file_colors: FileColors,
}

/// Extension (lower case, no dot) -> the colour of a file name with it, for the dark and the light theme. Issue 2324: file types are
/// told apart at a glance in a folder of mixed files, the way Directory Opus and Total Commander colour them.
#[derive(Default, Debug, PartialEq)]
pub struct FileColors {
    dark: HashMap<String, Hsla>,
    light: HashMap<String, Hsla>,
}

impl FileColors {
    fn len(&self) -> usize {
        self.dark.len().max(self.light.len())
    }
}

static CURRENT: RwLock<Option<Arc<Theme>>> = RwLock::new(None);

/// `<settings folder>\themes`.
pub fn dir() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("themes"))
}

/// The theme folders there, by name.
pub fn list() -> Vec<String> {
    dir().and_then(|d| read_list(&d).ok()).unwrap_or_default()
}

/// [`list`] for the themes folder `d`, with the reason when it cannot be read: a backup without its themes must not look whole.
pub fn read_list(d: &std::path::Path) -> std::io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(d) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?.collect::<Result<Vec<_>, _>>()?,
    };
    let mut v: Vec<String> = entries
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // (a store install unpacks into `.<id>.<pid>.install` first: one left by a crash is not a theme)
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort_by_cached_key(|s| s.to_lowercase());
    Ok(v)
}

/// The theme in use (`""`: none). Called when the settings change.
pub fn set(name: &str) {
    let now = CURRENT.read().ok().and_then(|c| c.as_ref().map(|t| t.name.clone())).unwrap_or_default();
    if now == name && !name.is_empty() {
        return;
    }
    // a theme is a folder IN the themes folder: one name, no way out of it or onto another drive or server (a private security report:
    // an imported settings file named "\\host\share" and the theme was read from there)
    let one_name = !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != "..";
    let theme = one_name.then(|| dir().map(|d| load(&d.join(name), name))).flatten().map(Arc::new);
    if let Ok(mut c) = CURRENT.write() {
        *c = theme;
    }
}

fn current() -> Option<Arc<Theme>> {
    CURRENT.read().ok()?.clone()
}

/// Resolve once per loaded theme, not on every settings change.
pub fn font() -> Option<String> {
    current()?.resolved_font.get()?.clone()
}

fn match_family(family: &str, names: Vec<String>) -> Option<String> {
    names.into_iter().find(|name| name.eq_ignore_ascii_case(family))
}

pub fn text_percent() -> Option<u16> {
    current()?.text_percent
}

/// Reads a theme folder. Colours that cannot be read are left out and logged.
pub fn load(folder: &Path, name: &str) -> Theme {
    let mut t = Theme { name: name.to_string(), ..Default::default() };
    let file = folder.join("theme.toml");
    match std::fs::read(&file) {
        Ok(bytes) => match toml_text(&bytes) {
            Some(text) => match parse(&text) {
                Ok(parsed) => t = Theme { name: t.name, ..parsed },
                Err(e) => log::warn!("theme {name}: theme.toml: {e}"),
            },
            None => log::warn!("theme {name}: theme.toml is not UTF-8 or UTF-16 text; its colours are not used"),
        },
        // (a theme of icons only has no theme.toml)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("theme {name}: theme.toml: {e}"),
    }
    for e in std::fs::read_dir(folder.join("icons")).into_iter().flatten().flatten() {
        let p = e.path();
        let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { continue };
        if ICON_EXTS.contains(&ext.as_str()) {
            // (one picture per name: an .svg is preferred, then a .png)
            let better = |old: &PathBuf| rank(&ext) < rank(&old.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default());
            if t.icons.get(&stem).is_none_or(better) {
                t.icons.insert(stem, p);
            }
        }
    }
    // what was found, in the log, so that a theme that "does nothing" says why (issue 997: "Nothing is written to rustyfiles.log")
    log::info!(target: "rustyfiles::start", "theme {name}: {} dark and {} light colours, {} icons, {} file name colours", t.dark.len(), t.light.len(), t.icons.len(), t.file_colors.len());
    t
}

/// The text of a theme file: UTF-8, or UTF-16 with its byte order mark, which Windows PowerShell's `>` writes. A byte order mark
/// is dropped. Issue 997: a theme.toml written that way was read as no file at all, without a word in the log. Pure.
pub(crate) fn toml_text(bytes: &[u8]) -> Option<String> {
    let units = |be: bool| bytes[2..].chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect::<Vec<u16>>();
    match bytes {
        [0xFF, 0xFE, ..] => String::from_utf16(&units(false)).ok(),
        [0xFE, 0xFF, ..] => String::from_utf16(&units(true)).ok(),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

fn rank(ext: &str) -> usize {
    ICON_EXTS.iter().position(|e| *e == ext).map_or(usize::MAX, |i| [1, 0, 2][i])
}

impl Theme {
    #[cfg(test)]
    pub fn has_both_palettes(&self) -> bool {
        !self.dark.is_empty() && !self.light.is_empty()
    }

    pub fn has_overrides(&self) -> bool {
        !self.dark.is_empty() || !self.light.is_empty() || self.font.is_some() || self.text_percent.is_some() || self.file_colors.len() > 0
    }
}

/// Invalid overrides are independent: keep the rest of the theme.
pub fn parse(text: &str) -> Result<Theme, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let part = |key: &str| -> Vec<(String, Hsla)> {
        let Some(toml::Value::Table(t)) = table.get(key) else { return Vec::new() };
        t.iter()
            .filter(|(k, _)| {
                let known = COLOR_KEYS.contains(&k.as_str());
                if !known {
                    log::warn!("theme: {key}.{k} is no colour key of the palette (docs/themes.md lists them)");
                }
                known
            })
            .filter_map(|(k, v)| match v.as_str().and_then(parse_hex) {
                Some(c) => Some((k.clone(), c)),
                None => {
                    log::warn!("theme: {key}.{k} is no #RRGGBB colour");
                    None
                }
            })
            .collect()
    };
    let font = table.get("font").and_then(|v| {
        let name = v.as_str().map(str::trim).filter(|s| !s.is_empty() && !s.contains(char::is_control));
        if name.is_none() {
            log::warn!("theme: font must be a non-empty family name");
        }
        name.map(str::to_owned)
    });
    let text_percent = table.get("text_percent").and_then(|v| {
        let size = v.as_integer().filter(|n| (75..=125).contains(n));
        if size.is_none() {
            log::warn!("theme: text_percent must be an integer from 75 to 125");
        }
        size.map(|n| n as u16)
    });
    let (light, dark) = (part("light"), part("dark"));
    let cards = [&light, &dark].map(|set| set.iter().find(|(key, _)| key == "card_bg").map(|(_, c)| *c));
    Ok(Theme { dark, light, cards, font, text_percent, file_colors: file_colors_of(&table), ..Default::default() })
}

/// The `[[file_colors]]` of a `theme.toml`: each entry a list of `extensions` and its colour, `dark` and `light` for each theme or
/// `color` for both (`dark` / `light` win over it). The first entry that names an extension gives its colour. An entry that cannot
/// be read is left out and logged. Pure.
pub fn parse_file_colors(text: &str) -> FileColors {
    let Ok(table) = text.parse::<toml::Table>() else { return FileColors::default() };
    file_colors_of(&table)
}

fn file_colors_of(table: &toml::Table) -> FileColors {
    let mut out = FileColors::default();
    let Some(entries) = table.get("file_colors") else { return out };
    let Some(entries) = entries.as_array() else {
        log::warn!("theme: file_colors is a list of [[file_colors]] entries (docs/themes.md)");
        return out;
    };
    for (i, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_table() else { continue };
        let colour = |key: &str| -> Option<Hsla> {
            let v = entry.get(key)?;
            let c = v.as_str().and_then(parse_hex);
            if c.is_none() {
                log::warn!("theme: file_colors[{i}].{key} is no #RRGGBB colour");
            }
            c
        };
        let both = colour("color");
        let (dark, light) = (colour("dark").or(both), colour("light").or(both));
        let exts: Vec<String> = entry
            .get("extensions")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().trim_start_matches('.').to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if exts.is_empty() || (dark.is_none() && light.is_none()) {
            log::warn!("theme: file_colors[{i}] needs extensions and a colour (color, dark or light)");
            continue;
        }
        for ext in exts {
            if let Some(c) = dark {
                out.dark.entry(ext.clone()).or_insert(c);
            }
            if let Some(c) = light {
                out.light.entry(ext).or_insert(c);
            }
        }
    }
    out
}

/// The theme's colours for file names, taken once for a list's drawing: `None` while Settings > "Colour file names by type" is off
/// (`on`) or the theme has none, so the list keeps its own text colour.
pub fn name_colors(on: bool, dark: bool) -> Option<NameColors> {
    let theme = current().filter(|_| on)?;
    let has = if dark { !theme.file_colors.dark.is_empty() } else { !theme.file_colors.light.is_empty() };
    has.then_some(NameColors { theme, dark })
}

/// See [`name_colors`].
pub struct NameColors {
    theme: Arc<Theme>,
    dark: bool,
}

impl NameColors {
    /// The colour of `e`'s name; folders keep the list's own. A part of a split archive (`x.zip.004`) is coloured as its archive,
    /// as its icon is.
    pub fn of(&self, e: &rf_core::Entry) -> Option<Hsla> {
        if e.is_dir() {
            return None;
        }
        let set = if self.dark { &self.theme.file_colors.dark } else { &self.theme.file_colors.light };
        set.get(crate::icons::icon_ext(e)).copied()
    }
}

/// `#RRGGBB` or `#RRGGBBAA`. Pure.
pub fn parse_hex(s: &str) -> Option<Hsla> {
    let h = s.trim().strip_prefix('#')?;
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(gpui::rgb(v).into()),
        8 => Some(gpui::rgba(v).into()),
        _ => None,
    }
}

#[cfg(windows)]
pub fn popup_card(dark: bool) -> Option<Hsla> {
    CURRENT.read().ok()?.as_ref()?.cards[usize::from(dark)]
}

/// Puts the theme's colours over a palette (its dark or light set, as the palette is).
pub fn apply(p: &mut Palette) {
    let Some(t) = current() else { return };
    apply_colours(p, &t);
}

fn apply_colours(p: &mut Palette, t: &Theme) {
    p.custom_card = t.cards[usize::from(p.dark)].is_some();
    let set = if p.dark { &t.dark } else { &t.light };
    put(p, set);
}

/// Whether the theme in use brings an accent colour of its own (for its dark or light set): the accent of Settings is not seen then.
pub fn has_accent(dark: bool) -> bool {
    current().is_some_and(|t| t.has_accent(dark))
}

impl Theme {
    fn has_accent(&self, dark: bool) -> bool {
        (if dark { &self.dark } else { &self.light }).iter().any(|(k, _)| k == "accent")
    }
}

fn put(p: &mut Palette, set: &[(String, Hsla)]) {
    for (k, c) in set {
        match k.as_str() {
            // (the ones that fall back to another colour when a theme leaves them out)
            "address_bar_bg" => p.address_bar_bg = Some(*c),
            "menu_hover_bg" => p.menu_hover_bg = Some(*c),
            "menu_hover_text" => p.menu_hover_text = Some(*c),
            _ => {
                if let Some(slot) = field(p, k) {
                    *slot = *c;
                }
            }
        }
    }
}

fn field<'a>(p: &'a mut Palette, key: &str) -> Option<&'a mut Hsla> {
    Some(match key {
        "window_bg" => &mut p.window_bg,
        "titlebar_bg" => &mut p.titlebar_bg,
        "sidebar_bg" => &mut p.sidebar_bg,
        "content_bg" => &mut p.content_bg,
        "card_bg" => &mut p.card_bg,
        "bar_bg" => &mut p.bar_bg,
        "tile_bg" => &mut p.tile_bg,
        "tile_hover" => &mut p.tile_hover,
        "border" => &mut p.border,
        "divider" => &mut p.divider,
        "text" => &mut p.text,
        "text_secondary" => &mut p.text_secondary,
        "text_tertiary" => &mut p.text_tertiary,
        "accent" => &mut p.accent,
        "accent_text" => &mut p.accent_text,
        "hover" => &mut p.hover,
        "pressed" => &mut p.pressed,
        "selection" => &mut p.selection,
        "selection_border" => &mut p.selection_border,
        "tab_active" => &mut p.tab_active,
        "danger" => &mut p.danger,
        _ => return None,
    })
}

/// The theme's picture for an item: a folder's, its extension's, or (for a file without a picture of its own, such as a
/// program's) the theme's picture for every file.
pub fn icon_file(is_dir: bool, ext: &str, own_picture: bool) -> Option<PathBuf> {
    let t = current()?;
    pick_icon(&t.icons, is_dir, ext, own_picture)
}

/// Whether the active theme defines `icons\folder-empty.*` (issue 3583).
pub fn has_empty_folder_icon() -> bool {
    current().is_some_and(|t| t.icons.contains_key("folder-empty"))
}

/// The theme's picture for a folder (`icons\folder-empty.*` when `empty`, falling back to `icons\folder.*`, issue 3583).
pub fn folder_icon_file(empty: bool) -> Option<PathBuf> {
    let t = current()?;
    pick_folder_icon(&t.icons, empty)
}

/// Picks the theme's folder picture for an empty or non-empty folder (issue 3583). Pure.
fn pick_folder_icon(icons: &HashMap<String, PathBuf>, empty: bool) -> Option<PathBuf> {
    if empty {
        icons.get("folder-empty").or_else(|| icons.get("folder")).cloned()
    } else {
        icons.get("folder").cloned()
    }
}

/// [`icon_file`] for a given set of pictures. Pure.
fn pick_icon(icons: &HashMap<String, PathBuf>, is_dir: bool, ext: &str, own_picture: bool) -> Option<PathBuf> {
    if is_dir {
        return pick_folder_icon(icons, false);
    }
    let ext = ext.to_lowercase();
    if let Some(p) = icons.get(&ext).filter(|_| !ext.is_empty()) {
        return Some(p.clone());
    }
    (!own_picture).then(|| icons.get("file").cloned()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_and_size_are_independent_of_the_palette() {
        let t = parse("font = '  Inal Sans  '\ntext_percent = 112\n[dark]\ntext = '#FFFFFF'").unwrap();
        assert_eq!(t.font.as_deref(), Some("Inal Sans"));
        assert_eq!(t.text_percent, Some(112));
        assert_eq!(t.dark.len(), 1);
        assert!(parse("font = 'Segoe UI'").unwrap().has_overrides());
        for size in [75, 100, 125] {
            let t = parse(&format!("text_percent = {size}")).unwrap();
            assert_eq!(t.text_percent, Some(size));
            assert!(t.font.is_none() && t.has_overrides());
        }
    }

    #[test]
    fn invalid_type_settings_do_not_discard_valid_overrides() {
        for size in ["74", "126", "-1", "65536", "100.5", "'112'"] {
            let t = parse(&format!("font = 'Arial'\ntext_percent = {size}")).unwrap();
            assert_eq!(t.font.as_deref(), Some("Arial"));
            assert_eq!(t.text_percent, None);
        }
        for font in ["'  '", "false", "42", r#""a\nb""#] {
            let t = parse(&format!("font = {font}\ntext_percent = 93\n[light]\ntext = '#101010'")).unwrap();
            assert!(t.font.is_none());
            assert_eq!(t.text_percent, Some(93));
            assert_eq!(t.light.len(), 1);
        }
        assert!(!parse("font = ''\ntext_percent = 0").unwrap().has_overrides());
        let plain = parse("[dark]\ntext = '#FFFFFF'").unwrap();
        assert!(plain.font.is_none() && plain.text_percent.is_none());
    }

    #[test]
    fn a_missing_theme_font_leaves_the_personal_font_in_use() {
        let names = vec![String::from("Segoe UI")];
        assert_eq!(match_family("segoe ui", names.clone()).as_deref(), Some("Segoe UI"));
        assert_eq!(match_family("Missing", names), None);
    }

    /// Issue 997: a theme.toml saved as UTF-16 (Windows PowerShell's `>`) or with a UTF-8 byte order mark is read like a plain one.
    #[test]
    fn a_theme_file_in_utf16_or_with_a_byte_order_mark_is_read() {
        let text = "[dark]
accent = \"#4CC3FF\"
";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend(text.as_bytes());
        for bytes in [le, be, bom, text.as_bytes().to_vec()] {
            let read = toml_text(&bytes).expect("read");
            assert_eq!(read, text);
            let dark = parse(&read).unwrap().dark;
            assert_eq!(dark.len(), 1);
        }
        assert!(toml_text(&[0xC3, 0x28]).is_none(), "bytes that are no text are refused, not read as an empty file");
    }

    #[test]
    fn only_an_explicit_card_tints_popup_glass() {
        use rf_ui::look::Popup;
        let theme = parse("[dark]\ncard_bg = '#2C2C2C'\n[light]\ncard_bg = '#EDDDD204'").unwrap();
        for mut p in [Palette::light(), Palette::dark()] {
            apply_colours(&mut p, &theme);
            let card = theme.cards[usize::from(p.dark)].unwrap();
            assert_eq!(p.popup_fill(Popup::Glass, None), Hsla { a: if p.dark { 0.82 } else { 0.86 }, ..card });
            assert_eq!(p.popup_fill(Popup::Card, None), Hsla { a: 1., ..card });
            assert_eq!(p.popup_fill(Popup::Mica, None), Hsla { a: 0.8, ..card });
        }
        let mut p = Palette::dark();
        let neutral = p.popup_fill(Popup::Glass, None);
        apply_colours(&mut p, &parse("[dark]\ntext = '#C0FFFF'").unwrap());
        assert_eq!(p.popup_fill(Popup::Glass, None), neutral);
    }

    #[test]
    fn a_theme_with_its_own_accent_is_told_from_one_without() {
        let t = parse("[dark]\naccent = \"#88C0D0\"\n[light]\ntext = \"#111111\"\n").unwrap();
        assert!(t.has_accent(true) && !t.has_accent(false));
    }

    #[test]
    fn colours_are_read_by_the_palettes_names() {
        let Theme { dark, light, .. } = parse("[dark]\naccent = \"#88C0D0\"\nwindow_bg = \"#2E3440CC\"\nnot_a_colour = \"#FFFFFF\"\ntext = \"blue\"\n[light]\naccent = \"#5E81AC\"\n").unwrap();
        let keys: Vec<&str> = dark.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["accent", "window_bg"], "unknown keys and colours that are no #RRGGBB are left out");
        assert_eq!(light.len(), 1);
        assert!((dark[1].1.a - 0.8).abs() < 0.01, "#RRGGBBAA keeps its alpha");
        assert!(parse("[dark\n").is_err());
    }

    /// Issue 2324: `[[file_colors]]` gives a colour to file names by extension.
    #[test]
    fn file_colours_are_read_by_extension_for_each_theme() {
        let text = "[dark]\naccent = \"#88C0D0\"\n\n\
            [[file_colors]]\nextensions = [\"png\", \".JPG\"]\ndark = \"#C792EA\"\nlight = \"#8E44AD\"\n\n\
            [[file_colors]]\nextensions = [\"rs\", \"png\"]\ncolor = \"#30B0C7\"\n\n\
            [[file_colors]]\nextensions = [\"md\"]\ncolor = \"#7D8FB3\"\nlight = \"#506080\"\n\n\
            [[file_colors]]\nextensions = [\"txt\"]\ncolor = \"blue\"\n\n\
            [[file_colors]]\ncolor = \"#FFFFFF\"\n";
        let f = parse_file_colors(text);
        let hex = |s: &str| parse_hex(s).unwrap();
        assert_eq!(f.dark.get("png"), Some(&hex("#C792EA")), "the first entry that names an extension wins");
        assert_eq!(f.light.get("jpg"), Some(&hex("#8E44AD")), "extensions are read without their dot, in lower case");
        assert_eq!(f.dark.get("rs"), Some(&hex("#30B0C7")), "color is for both themes");
        assert_eq!(f.light.get("rs"), Some(&hex("#30B0C7")));
        assert_eq!(f.dark.get("md"), Some(&hex("#7D8FB3")));
        assert_eq!(f.light.get("md"), Some(&hex("#506080")), "light wins over color");
        assert!(!f.dark.contains_key("txt"), "a colour that is no #RRGGBB is left out");
        assert_eq!(f.len(), 4);
        // the palette's colours are read as before beside it
        assert_eq!(parse(text).unwrap().dark.len(), 1);
        assert_eq!(parse_file_colors("[dark]\naccent = \"#88C0D0\"\n"), FileColors::default(), "a theme without file_colors has none");
        assert_eq!(parse_file_colors("file_colors = 3\n"), FileColors::default());
    }

    #[test]
    fn a_program_keeps_its_own_icon_unless_its_extension_has_a_picture() {
        let icons: HashMap<String, PathBuf> =
            [("folder", "f.svg"), ("file", "x.svg"), ("pdf", "pdf.png"), ("lnk", "lnk.svg")].into_iter().map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect();
        assert_eq!(pick_icon(&icons, true, "", true), Some(PathBuf::from("f.svg")));
        assert_eq!(pick_icon(&icons, false, "PDF", false), Some(PathBuf::from("pdf.png")));
        assert_eq!(pick_icon(&icons, false, "txt", false), Some(PathBuf::from("x.svg")), "any other file");
        assert_eq!(pick_icon(&icons, false, "exe", true), None, "a program's own icon stays");
        assert_eq!(pick_icon(&icons, false, "lnk", true), Some(PathBuf::from("lnk.svg")), "unless its extension has a picture");
    }

    /// Issue 3583: a theme folder can provide a separate `folder-empty` icon for empty folders while keeping `folder` as fallback.
    #[test]
    fn empty_folder_theme_icon_prefers_folder_empty_and_falls_back_to_folder() {
        let both: HashMap<String, PathBuf> =
            [("folder", "folder.ico"), ("folder-empty", "folder-empty.ico")].into_iter().map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect();
        assert_eq!(pick_folder_icon(&both, true), Some(PathBuf::from("folder-empty.ico")));
        assert_eq!(pick_folder_icon(&both, false), Some(PathBuf::from("folder.ico")));

        let only_folder: HashMap<String, PathBuf> = [("folder", "folder.svg")].into_iter().map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect();
        assert_eq!(pick_folder_icon(&only_folder, true), Some(PathBuf::from("folder.svg")));
        assert_eq!(pick_folder_icon(&only_folder, false), Some(PathBuf::from("folder.svg")));

        let only_empty: HashMap<String, PathBuf> = [("folder-empty", "empty.png")].into_iter().map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect();
        assert_eq!(pick_folder_icon(&only_empty, true), Some(PathBuf::from("empty.png")));
        assert_eq!(pick_folder_icon(&only_empty, false), None);

        // `load` picks up `folder-empty` with the same svg > png > ico priority as other icons
        let root = std::env::temp_dir().join(format!("rf-theme-empty-{}", std::process::id()));
        let icons_dir = root.join("icons");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&icons_dir).unwrap();
        std::fs::write(icons_dir.join("folder.ico"), b"ico").unwrap();
        std::fs::write(icons_dir.join("folder-empty.ico"), b"ico").unwrap();
        std::fs::write(icons_dir.join("folder-empty.svg"), b"<svg/>").unwrap();
        let theme = load(&root, "empty-test");
        assert_eq!(theme.icons.get("folder"), Some(&icons_dir.join("folder.ico")));
        assert_eq!(theme.icons.get("folder-empty"), Some(&icons_dir.join("folder-empty.svg")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn address_bar_bg_parses_and_falls_back_to_content_bg() {
        let Theme { dark, .. } = parse("[dark]\ncontent_bg = \"#140C1BB3\"\naddress_bar_bg = \"#0C0910\"\n").unwrap();
        assert!(dark.iter().any(|(k, _)| k == "address_bar_bg"));
        let mut p = Palette::dark();
        assert_eq!(p.address_bar_fill(), p.content_bg);
        let custom = parse_hex("#0C0910").unwrap();
        p.address_bar_bg = Some(custom);
        assert_eq!(p.address_bar_fill(), custom);
    }

    /// Issue 4980: the menus' highlighted row has a fill and a text colour of its own, and a theme without them keeps `hover` and
    /// `text` there.
    #[test]
    fn a_menus_highlighted_row_can_have_its_own_colours() {
        let set = |text: &str| {
            let mut p = Palette::dark();
            put(&mut p, &parse(text).unwrap().dark);
            p
        };
        let (hover, fill) = (parse_hex("#334455").unwrap(), parse_hex("#FFFFFF12").unwrap());
        assert_eq!(set("[dark]\nhover = \"#334455\"\n").menu_hover_fill(), hover);
        let p = set("[dark]\nhover = \"#334455\"\nmenu_hover_bg = \"#FFFFFF12\"\n");
        assert_eq!((p.menu_hover_fill(), p.hover), (fill, hover), "the other lists keep `hover`");
        assert_eq!(p.menu_hover_ink(), p.text, "one key does not need the other");
        let ink = parse_hex("#DA8530").unwrap();
        let q = set("[dark]\nmenu_hover_text = \"#DA8530\"\n");
        assert_eq!((q.menu_hover_ink(), q.text, q.menu_hover_fill()), (ink, p.text, q.hover), "the other rows keep `text`");
    }
}
