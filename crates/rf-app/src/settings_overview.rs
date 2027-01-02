//! The Overview (notes/settings-redesign/design.md 1.H and 4.10, step M26): the page Settings opens on the first time.
//!
//! No setting lives here. "Most asked" draws the settings people asked about most (the FAQ's order) as mirrors of their homes:
//! the same control, written through the same setter, so this is one of the three places that may draw a setting twice (design
//! 1.0, 6.10). "Features" are the hero switches of the big features as chips. "Recently changed" keeps the last changes, made
//! anywhere, with an Undo. Nothing here is reset, and the search does not note it (it finds each setting at its home only): the
//! rows are plain elements, not the cards that note themselves.

use std::cell::RefCell;

use gpui::{App, AnyElement, InteractiveElement as _, IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div, px};
use rf_ui::tokens::{icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};

use crate::settings::{self, Settings};
use crate::settings_nav::{Place, Sub};
use crate::settings_view::{WORDS_MIN, button, mark_found, open_place, path_text, shell};
use crate::t;
use crate::theme::{self, Palette};

/// One tile of "Most asked": the spec it mirrors, its home's field or a preset of a page (design 4.1 ids).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tile {
    pub id: &'static str,
    /// The title, where the home is not a row the registry names (a preset's card, a part that has no switch yet); else the
    /// row's own title is the tile's.
    pub title: Option<&'static str>,
    /// The page, where it is not the field's home (a preset's).
    pub home: Option<Sub>,
}

const fn tile(id: &'static str, title: Option<&'static str>, home: Option<Sub>) -> Tile {
    Tile { id, title, home }
}

/// The twelve, in the FAQ's order (design 1.H): how rustyfiles runs, glass, the icons' growth, the update channel, the taskbar that
/// slides up, HyperIsland, Alt+Tab, live wallpapers, every command, every tray icon, the taskbar layout, where folders from other
/// programs open.
pub(crate) const MOST_ASKED: [Tile; 12] = [
    tile("preset:run_mode", Some("rustyfiles nasıl çalışsın"), Some(Sub::WindowsExplorer)),
    tile("preset:glass", Some("Cam"), Some(Sub::AppearanceGlass)),
    tile("dock_magnify", None, None),
    tile("beta_updates", Some("Güncelleme kanalı"), None),
    tile("shell_taskbar_fully_hidden", None, None),
    tile("dock_hyperisland", None, None),
    // (the switcher's own switch since M28, the Alt+Tab page's hero)
    tile("shell_own_switcher", None, None),
    tile("desktop_live_wallpaper", None, None),
    tile("menu_show_all", Some("Tüm komutları göster"), None),
    tile("dock_tray_all_icons", None, None),
    tile("dock_apps_left", None, None),
    tile("launch_in_new_window", Some("Başka programlardan açılan klasörler şurada açılsın"), None),
];

/// The features' hero switches as chips (design 4.10): the field (or `org:` the organizer's own file), the name, the icon.
pub(crate) const FEATURES: [(&str, &str, L); 8] = [
    ("dock_enabled", "Dock", L::PanelBottom),
    ("shell_desktop_cover", "Masaüstü", L::Monitor),
    ("directlook_enabled", "DirectLook", L::Eye),
    ("quick_search", "HyperSearch", L::Search),
    ("dock_hyperisland", "HyperIsland", L::Sparkles),
    ("cursor_blur", "HyperMouse", L::MousePointer),
    ("ferry_enabled", "Ferry", L::Send),
    ("org:auto_enabled", "Dosya düzenleyici", L::WandSparkles),
];

/// How many of the last changes are kept (design 6.8), and how many the page shows.
const RECENT_KEPT: usize = 20;
const RECENT_SHOWN: usize = 5;

/// The settings to new versions' settings: what the last update added or renamed, shown with a dot (design 4.10). Empty until a
/// release fills it (M31 draws the dots in the pages too); the part is left out while it is empty.
pub(crate) const NEW_IN: &[(&str, &str)] = &[];

/// Whether the row with this title (as shown) is a setting the running version added or renamed: its title gets the dot (design
/// 4.3, M31). Nothing to look up while the table is empty; else the titles are worked out once per language.
pub(crate) fn is_new_title(title: &str) -> bool {
    if NEW_IN.is_empty() {
        return false;
    }
    thread_local! {
        static NEW_TITLES: RefCell<Option<(crate::i18n::Lang, Vec<String>)>> = const { RefCell::new(None) };
    }
    let lang = crate::i18n::active();
    NEW_TITLES.with(|n| {
        let mut n = n.borrow_mut();
        if n.as_ref().is_none_or(|(l, _)| *l != lang) {
            let titles = NEW_IN
                .iter()
                .filter(|(_, v)| new_in_this_version(v, env!("CARGO_PKG_VERSION")))
                .filter_map(|(f, _)| crate::settings_view::row_of_id(f).and_then(|r| r.1))
                .collect();
            *n = Some((lang, titles));
        }
        n.as_ref().is_some_and(|(_, t)| t.iter().any(|x| x == title))
    })
}

/// Whether a `NEW_IN` version is the running one (a beta of it counts: "1.3.5-beta.1" is new in 1.3.5).
fn new_in_this_version(version: &str, running: &str) -> bool {
    let core = |v: &str| v.trim().trim_start_matches('v').split(['-', '+']).next().unwrap_or("").to_string();
    core(version) == core(running)
}

/// A tile's page, its title as shown, and the title its row is marked by there (`None`: a page with no row of it).
fn target(t: &Tile) -> (Sub, String, Option<String>) {
    if t.title.is_none() {
        if let Some((sub, Some(title))) = crate::settings_view::row_of_id(t.id) {
            return (sub, title.clone(), Some(title));
        }
    }
    let sub = t.home.or_else(|| crate::settings_reset::sub_of_field(t.id)).unwrap_or(Sub::Overview);
    let title = crate::i18n::t(t.title.unwrap_or(t.id)).to_string();
    (sub, title.clone(), Some(title))
}

fn on_off(on: bool) -> &'static str {
    if on { t!("Açık") } else { t!("Kapalı") }
}

/// A tile's value in words and its live control (`None`: the tile only goes to its home).
fn value_and_control(id: &'static str, p: &Palette, s: &Settings, cx: &mut App) -> (String, Option<AnyElement>) {
    use crate::settings_view::{glass_preset_name, glass_preset_select, launch_window_choices, launch_window_control, run_mode_words_now, sw, update_channel_control, update_channels};
    match id {
        "preset:run_mode" => (run_mode_words_now(s, cx).unwrap_or_default().to_string(), None),
        "preset:glass" => (glass_preset_name(crate::glass_preset::of(s)).to_string(), Some(glass_preset_select(p, s))),
        "beta_updates" => (update_channels().into_iter().find(|(c, _)| *c == s.beta_updates).map(|(_, l)| l).unwrap_or_default(), Some(update_channel_control(p, s))),
        "menu_show_all" => (on_off(s.menu_show_all).to_string(), Some(sw("menu-all", p, s.menu_show_all, |s, v| s.menu_show_all = v))),
        "launch_in_new_window" => (launch_window_choices().into_iter().find(|(c, _)| *c == s.launch_in_new_window).map(|(_, l)| l).unwrap_or_default(), Some(launch_window_control(p, s))),
        "desktop_live_wallpaper" => match crate::desktop_page::switch_of(s, id) {
            Some((on, set)) => (on_off(on).to_string(), Some(sw("desktop-live-wallpaper", p, on, set))),
            None => (String::new(), None),
        },
        _ => match crate::dock_page::mirror(p, s, id) {
            Some((control, value)) => (value.unwrap_or_default(), Some(control)),
            None => (String::new(), None),
        },
    }
}

/// Opens a page and marks the row there, as a search result does.
fn go(sub: Sub, mark: Option<String>, window: &mut Window, cx: &mut App) {
    open_place(Place::sub(sub), cx);
    if let Some(m) = mark {
        mark_found(m, window, cx);
    }
    window.refresh();
}

/// The chevron that goes to a setting's home, with the home's path as its tip.
pub(crate) fn go_button(p: &Palette, id: (&'static str, usize), sub: Sub, mark: Option<String>) -> AnyElement {
    let pp = *p;
    rf_ui::a11y::button(div().id(id), path_text(sub))
        .flex_shrink_0()
        .p_1()
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .hover(move |d| d.bg(pp.pressed))
        .tooltip(move |_, cx| rf_ui::tooltip::text(path_text(sub), cx))
        .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary))
        .on_click(move |_, window, cx| go(sub, mark.clone(), window, cx))
        .into_any_element()
}

/// A row of the page: title, a line under it, what stands at the right.
fn row(p: &Palette, title: String, line: String, right: Vec<AnyElement>) -> AnyElement {
    shell(p)
        .child(
            h_flex()
                .min_h(px(56.))
                .pl_4()
                .pr_2()
                .py_2()
                .gap_x_3()
                .gap_y(space::SM)
                .items_center()
                // (as on the pages' cards, what stands at the right goes under the words when both don't fit: the taskbar layout's
                // long value left its title one letter wide in a tile of two columns)
                .flex_wrap()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(WORDS_MIN))
                        .child(div().text_sm().whitespace_normal().child(title))
                        .when(!line.is_empty(), |d| d.child(typography::CAPTION.apply(div()).whitespace_normal().text_color(p.text_secondary).child(line))),
                )
                .child(h_flex().flex_shrink_0().max_w_full().ml_auto().gap_3().items_center().children(right)),
        )
        .into_any_element()
}

fn heading(p: &Palette, title: &str) -> AnyElement {
    typography::LABEL.apply(div()).pt_5().pb(space::XS).text_color(p.text).child(title.to_string()).into_any_element()
}

/// The Overview's rows (its title and line are drawn by `settings_view::render`; the search box is at the top of the list of pages,
/// above them only when that list is a strip of icons).
pub(crate) fn page(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let mut out = Vec::new();
    // Most asked: two columns, one in a narrow pane (design 4.10)
    out.push(heading(p, t!("En çok sorulanlar")));
    let cols = if crate::settings_view::content_width(cx) < 720. { 1 } else { 2 };
    let targets = drawn(s, |d| d.tiles.clone());
    let tiles: Vec<AnyElement> = MOST_ASKED
        .iter()
        .zip(targets)
        .enumerate()
        .filter_map(|(i, (t, (sub, title, mark)))| {
            // (a home this system leaves out: the Dock's tiles on Linux)
            if !crate::settings_nav::on_this_system(sub) || (t.id == "beta_updates" && rf_win::portable::is_scoop()) {
                return None;
            }
            // (nothing looks for updates on Linux yet, so there is no channel to pick: issue 9040)
            if cfg!(target_os = "linux") && t.id == "beta_updates" {
                return None;
            }
            let (value, control) = value_and_control(t.id, p, s, cx);
            let mut right: Vec<AnyElement> = control.into_iter().map(|c| div().min_w_0().child(c).into_any_element()).collect();
            right.push(go_button(p, ("ov-go", i), sub, mark));
            Some(row(p, title, value, right))
        })
        .collect();
    out.push(div().grid().grid_cols(cols).gap_2().children(tiles).into_any_element());
    // Features: the hero switches as chips
    out.push(heading(p, t!("Ana özellikler")));
    out.push(h_flex().flex_wrap().gap_2().children(FEATURES.iter().enumerate().map(|(i, &(id, name, ic))| feature_chip(p, s, i, id, name, ic, cx))).into_any_element());
    // Recently changed, with Undo; then how many settings differ from their defaults
    out.push(heading(p, t!("Son değiştirilenler")));
    let rows = drawn(s, |d| d.recent.clone());
    let shown: Vec<(usize, Sub, String, Option<String>, String, i64)> = s
        .settings_recent
        .iter()
        .zip(rows)
        .enumerate()
        .filter_map(|(i, ((_, old, at), row))| {
            let (sub, title, words) = row?;
            Some((i, sub, title?, words, old.clone(), *at))
        })
        .take(RECENT_SHOWN)
        .collect();
    if shown.is_empty() {
        out.push(typography::BODY.apply(div()).px_1().text_color(p.text_secondary).child(t!("Henüz bir ayar değiştirilmedi.")).into_any_element());
    }
    for (i, sub, title, words, old, at) in shown {
        let field = s.settings_recent[i].0.clone();
        // (time, old value and Undo, design 4.6; a value no short word says, a list or a text, is left out as the reset's list does)
        let was = words.map(|w| format!(" · {}", t!("Önceki değer: {v}").replace("{v}", &w))).unwrap_or_default();
        let line = format!("{}{was} · {}", rf_core::format::datetime(at), path_text(sub));
        let undo = button(("ov-undo", i), p, t!("Geri al"), move |window, cx| {
            let was = crate::settings_risky::win_key_on(cx);
            undo(&field, &old, cx);
            // (an undo that turns the Windows key back on asks as its switch does, design 4.9)
            crate::settings_risky::ask_if_win_key_turned_on(was, window, cx);
        });
        out.push(row(p, crate::settings_keys::title_now(&title, s), line, vec![undo, go_button(p, ("ov-recent", i), sub, Some(title))]));
    }
    // (DirectLook's own file counts too, issue 6082: worked out fresh, as it has no change count of its own)
    let changed = drawn(s, |d| d.differ) + crate::settings_changed::look_changed(&crate::look::config::get(cx).clone()).len();
    if changed > 0 {
        // (the Changed view, design 4.6, M29: grouped by page, each with its own reset; the reset-all stays on Backup and reset)
        let title = t!("Varsayılandan farklı ayarlar: {n}").replace("{n}", &changed.to_string());
        let pp = *p;
        let open = rf_ui::a11y::button(div().id(("ov-changed", 0usize)), title.clone())
            .flex_shrink_0()
            .p_1()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .hover(move |d| d.bg(pp.pressed))
            .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary))
            .on_click(|_, window, cx| {
                crate::settings_view::set_filter(Some(crate::settings_changed::Filter::Changed), None, cx);
                window.refresh();
            })
            .into_any_element();
        out.push(row(p, title, t!("Her biri şimdiki değeri, varsayılanı ve kendi sıfırlamasıyla").to_string(), vec![open]));
    }
    // New in this version (left out while the table is empty)
    if !NEW_IN.is_empty() {
        out.push(heading(p, t!("Bu sürümde yeni")));
        for (i, (field, _)) in NEW_IN.iter().enumerate() {
            if let Some((sub, Some(title))) = crate::settings_view::row_of_id(field) {
                out.push(row(p, crate::settings_keys::title_now(&title, s), path_text(sub), vec![go_button(p, ("ov-new", i), sub, Some(title))]));
            }
        }
    }
    out
}

/// A feature's state: on, and whether its switch can be used now (the Dock's, while the shell holds it on, cannot).
fn feature_state(id: &str, s: &Settings, cx: &mut App) -> (bool, bool) {
    match id {
        "shell_desktop_cover" => crate::desktop_page::switch_of(s, id).map_or((false, false), |(on, _)| (on, true)),
        "directlook_enabled" => (s.directlook_enabled, true),
        "quick_search" => (s.quick_search, true),
        "cursor_blur" => (s.cursor_blur, true),
        "ferry_enabled" => (s.ferry_enabled, true),
        "org:auto_enabled" => (crate::organizer::state(cx).file.auto_enabled, true),
        _ => crate::dock_page::switch_of(s, id).map_or((false, false), |(on, live, _)| (on, live)),
    }
}

/// Turns a feature on or off through its hero switch's own path (DirectLook's wakes or ends its process, the organizer writes its
/// own file).
fn set_feature(id: &'static str, on: bool, window: &mut Window, cx: &mut App) {
    match id {
        "shell_desktop_cover" => {
            if let Some((_, set)) = crate::desktop_page::switch_of(cx.global::<Settings>(), id) {
                settings::update(cx, |s| set(s, on));
            }
        }
        "directlook_enabled" => crate::settings_view::set_directlook(on, window, cx),
        "quick_search" => settings::update(cx, |s| s.quick_search = on),
        "cursor_blur" => settings::update(cx, |s| s.cursor_blur = on),
        "ferry_enabled" => settings::update(cx, |s| s.ferry_enabled = on),
        "org:auto_enabled" => crate::organizer::update(cx, |f| f.auto_enabled = on),
        _ => {
            if let Some((_, _, set)) = crate::dock_page::switch_of(cx.global::<Settings>(), id) {
                settings::update(cx, |s| set(s, on));
            }
        }
    }
    window.refresh();
}

fn feature_chip(p: &Palette, s: &Settings, i: usize, id: &'static str, name: &'static str, ic: L, cx: &mut App) -> AnyElement {
    let (on, usable) = feature_state(id, s, cx);
    let pp = *p;
    let label: SharedString = format!("{}: {}", crate::i18n::t(name), on_off(on)).into();
    rf_ui::a11y::toggle_button(h_flex().id(("ov-feature", i)), label.clone(), on)
        .h(px(32.))
        .px_3()
        .gap_2()
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(if on { p.accent } else { p.border })
        .when(on, |d| d.bg(p.accent.opacity(0.14)))
        .child(Icon::new(ic).size(icon::SM).text_color(if on { p.accent } else { p.text_secondary }))
        .child(div().text_sm().child(label))
        .when(usable, |d| d.cursor_pointer().hover(move |st| st.bg(pp.pressed)).on_click(move |_, window, cx| set_feature(id, !on, window, cx)))
        .when(!usable, |d| d.opacity(0.55))
        .into_any_element()
}

thread_local! {
    /// The settings as Settings last drew them, as a table, with the change count they had (`settings::changes`): what the next draw
    /// compares with to see what changed. A draw with the same count changed nothing and serialises nothing.
    static SEEN: RefCell<Option<(u64, toml::Table)>> = const { RefCell::new(None) };
    /// What the page drew from the settings at a change count, so that a draw with no change since does not work it out again: how many
    /// settings differ from their defaults (two serialisations of all of them), and the pages and titles of the tiles and of the last
    /// changes (each a walk of the Dock's, the desktop's and the labels' tables). The language is a setting, so its change is counted.
    static DRAWN: RefCell<Option<Drawn>> = const { RefCell::new(None) };
}

struct Drawn {
    changes: u64,
    differ: usize,
    tiles: Vec<(Sub, String, Option<String>)>,
    /// Each last change's page, title and old value in words (worked out for the rows shown only).
    recent: Vec<Option<(Sub, Option<String>, Option<String>)>>,
}

/// The page, the title and the old value in words of each of the last changes, in the list's order (`None`: no row names it now).
/// The old value is worked out for the rows the page shows, the first [`RECENT_SHOWN`] with a title: the settings as they were, with
/// that change put back, said as the row says its value.
fn recent_rows(s: &Settings) -> Vec<Option<(Sub, Option<String>, Option<String>)>> {
    let mut titled = 0;
    s.settings_recent
        .iter()
        .map(|(field, old, _)| {
            let (sub, title) = crate::settings_view::row_of_id(field)?;
            let words = if title.is_some() && titled < RECENT_SHOWN {
                titled += 1;
                with_old_value(s, field, old).and_then(|then| crate::settings_spec::value_words(field, &then))
            } else {
                None
            };
            Some((sub, title, words))
        })
        .collect()
}

/// [`Drawn`] for these settings, worked out again only when they changed since.
fn drawn<T>(s: &Settings, read: impl FnOnce(&Drawn) -> T) -> T {
    let changes = settings::changes();
    DRAWN.with(|d| {
        let mut d = d.borrow_mut();
        if d.as_ref().is_none_or(|d| d.changes != changes) {
            *d = Some(Drawn {
                changes,
                // (the Changed view's rows: a merged choice is one, M29)
                // (the Changed view's cached list: worked out once per change for both)
                differ: crate::settings_changed::changed_now(s).len(),
                tiles: MOST_ASKED.iter().map(target).collect(),
                recent: recent_rows(s),
            });
        }
        read(d.as_ref().expect("just set"))
    })
}

/// Whether a changed field goes into "Recently changed": a setting with a row and a title (not state that the sidebar or a dialog
/// sets, nor bookkeeping or this PC's history, which no Undo should bring back).
fn recordable(field: &str) -> bool {
    use crate::settings_spec::Role;
    crate::settings_spec::place_of(field).is_some_and(|p| matches!(p.role, Role::Hero | Role::Top | Role::Child))
        && !crate::settings_reset::KEEP_PRIVATE.contains(&field)
        // (its Undo writes the old value and nothing else, which leaves these two half put back)
        && !crate::settings_changed::MORE_THAN_A_VALUE.contains(&field)
        && crate::settings_view::row_of_id(field).is_some_and(|r| r.1.is_some())
}

/// The record a changed field is kept under and the fields that record holds: the field alone, or for a field of a merged choice
/// (the taskbar layout, the scroll choice) that choice's row with all its switches (`dock_page::merged_row_of`).
fn record_of(field: &str) -> (String, Vec<String>) {
    match crate::dock_page::merged_row_of(field) {
        Some((main, fields)) => (main.to_string(), fields.into_iter().map(str::to_string).collect()),
        None => (field.to_string(), vec![field.to_string()]),
    }
}

/// The list of last changes after `before` became `after` (`None`: nothing worth keeping changed): each changed record once, the
/// newest first with the values of its fields before the change as TOML lines (empty: the file had no key for them), at most
/// [`RECENT_KEPT`].
fn recorded(before: &toml::Table, after: &toml::Table, list: &[(String, String, i64)], now_ms: i64, keep: impl Fn(&str) -> bool) -> Option<Vec<(String, String, i64)>> {
    let mut changed: Vec<(String, Vec<String>)> =
        after.keys().chain(before.keys()).filter(|k| before.get(*k) != after.get(*k)).map(|k| record_of(k)).filter(|(key, _)| keep(key)).collect();
    changed.sort_unstable();
    changed.dedup();
    if changed.is_empty() {
        return None;
    }
    let mut out = list.to_vec();
    for (key, fields) in changed {
        out.retain(|(g, ..)| *g != key);
        let mut olds = toml::Table::new();
        for f in &fields {
            if let Some(v) = before.get(f) {
                olds.insert(f.clone(), v.clone());
            }
        }
        let old = if olds.is_empty() { String::new() } else { toml::to_string(&olds).unwrap_or_default() };
        out.insert(0, (key, old, now_ms));
    }
    out.truncate(RECENT_KEPT);
    Some(out)
}

/// `s` with the fields of `field`'s record back at the values a [`recorded`] line holds (a field the line has no value for loses
/// its key, as the file had none).
fn with_old_value(s: &Settings, field: &str, old: &str) -> Option<Settings> {
    let mut table = toml::Table::try_from(s).ok()?;
    let olds = toml::from_str::<toml::Table>(old).ok().unwrap_or_default();
    for f in record_of(field).1 {
        match olds.get(&f) {
            Some(v) => {
                table.insert(f, v.clone());
            }
            None => {
                table.remove(&f);
            }
        }
    }
    let mut back = Settings::parse_lenient_pub(&toml::to_string(&table).ok()?).ok()?;
    back.settings_recent.retain(|(f, ..)| f != field);
    Some(back)
}

fn undo(field: &str, old: &str, cx: &mut App) {
    let Some(back) = with_old_value(cx.global::<Settings>(), field, old) else {
        log::warn!("settings: the old value of {field} could not be put back");
        return;
    };
    settings::update(cx, move |s| *s = back);
    // (the undo is no change of its own to remember)
    let now = toml::Table::try_from(cx.global::<Settings>()).ok().map(|t| (settings::changes(), t));
    SEEN.with(|x| *x.borrow_mut() = now);
}

/// Called at each draw of Settings: what changed since the last draw goes into "Recently changed" (written after this draw). The
/// first draw only takes the settings as they are; a draw with no change since the last one does nothing.
pub(crate) fn note_changes(s: &Settings, cx: &mut App) {
    let changes = settings::changes();
    if SEEN.with(|x| x.borrow().as_ref().is_some_and(|(c, _)| *c == changes)) {
        return;
    }
    let Ok(now) = toml::Table::try_from(s) else { return };
    let Some((_, before)) = SEEN.with(|x| x.borrow_mut().replace((changes, now.clone()))) else { return };
    let at = chrono::Local::now().timestamp_millis();
    if let Some(list) = recorded(&before, &now, &s.settings_recent, at, recordable) {
        cx.defer(move |cx| settings::update(cx, |s| s.settings_recent = list));
    }
}

#[cfg(test)]
mod tests {
    use super::{FEATURES, MOST_ASKED, recorded, target, with_old_value};
    use crate::settings::Settings;
    use crate::settings_spec::{Role, place_of};

    /// Guard 11 of the design (5.2) for the Overview (M26): every tile and chip mirrors a setting that exists, and goes to that
    /// setting's home; a field's tile is not a home of its own (nothing is placed on the Overview, so it resets nothing).
    #[test]
    fn every_tile_points_at_an_existing_setting_and_its_home() {
        let en: std::collections::HashSet<&str> = crate::i18n_en::EN.iter().map(|(k, _)| *k).collect();
        let mut ids = std::collections::HashSet::new();
        for t in &MOST_ASKED {
            assert!(ids.insert(t.id), "{} has two tiles", t.id);
            let (sub, _, _) = target(t);
            if let Some(title) = t.title {
                assert!(en.contains(title), "{title} has no English");
                assert!(include_str!("settings_view.rs").contains(&format!("t!(\"{title}\")")), "{title} is the title of no row");
            }
            if t.id.starts_with("preset:") {
                assert!(t.home.is_some() && t.title.is_some(), "{}: a preset names its page and its card", t.id);
                continue;
            }
            let place = place_of(t.id).unwrap_or_else(|| panic!("{} is no setting", t.id));
            assert_ne!(place.role, Role::Bookkeeping, "{}", t.id);
            assert_eq!(Some(sub), crate::settings_reset::sub_of_field(t.id), "{}: the tile goes to another page than its home", t.id);
            assert!(t.title.is_some() || crate::settings_view::row_of_id(t.id).is_some_and(|r| r.1.is_some()), "{}: no title", t.id);
        }
        assert_eq!(MOST_ASKED.len(), 12);
        for (id, ..) in FEATURES.iter().filter(|f| !f.0.starts_with("org:")) {
            let place = place_of(id).unwrap_or_else(|| panic!("{id} is no setting"));
            assert_ne!(place.role, Role::Bookkeeping, "{id}");
        }
        assert!(crate::settings_reset::fields_on(crate::settings_nav::Sub::Overview).is_empty(), "the Overview is the home of nothing");
    }

    /// The last changes: each changed field once, newest first, with its old value; bookkeeping left out; at most twenty; a field
    /// changed again takes its place at the top. Undo puts the old value back, also one the file wrote no key for.
    #[test]
    fn recently_changed_keeps_the_old_values_and_undo_puts_them_back() {
        let d = Settings::default();
        let before = toml::Table::try_from(&d).unwrap();
        let s = Settings { show_hidden: !d.show_hidden, starts: 9, ..Default::default() };
        let after = toml::Table::try_from(&s).unwrap();
        let keep = |f: &str| f != "starts";
        let list = recorded(&before, &after, &[], 5, keep).unwrap();
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].0, "show_hidden");
        assert_eq!(list[0].2, 5);
        assert!(recorded(&after, &after, &list, 6, keep).is_none(), "nothing changed, nothing kept");
        // undo
        let back = with_old_value(&s, "show_hidden", &list[0].1).unwrap();
        assert_eq!(back.show_hidden, d.show_hidden);
        assert_eq!(back.starts, 9, "only the field goes back");
        // a field with no key before (an empty old value) loses its key again
        let t = toml::Table::new();
        let mut later = t.clone();
        later.insert("some_colour".into(), toml::Value::String("#FFFFFF".into()));
        let l = recorded(&t, &later, &[], 1, |_| true).unwrap();
        assert_eq!(l[0], ("some_colour".to_string(), String::new(), 1));
        // the cap, and a field changed again moves to the top
        let many: Vec<(String, String, i64)> = (0..25).map(|i| (format!("f{i}"), String::new(), i)).collect();
        let l = recorded(&before, &after, &many, 99, keep).unwrap();
        assert_eq!(l.len(), 20);
        assert_eq!(l[0].0, "show_hidden");
        let again = recorded(&after, &before, &l, 100, keep).unwrap();
        assert_eq!(again.iter().filter(|e| e.0 == "show_hidden").count(), 1);
        assert_eq!(again[0], ("show_hidden".to_string(), list_value(&after, "show_hidden"), 100));
        // the default's own tiles' fields are recordable settings
        for f in ["show_hidden", "menu_show_all"] {
            assert!(super::recordable(f), "{f}");
        }
        assert!(!super::recordable("starts") && !super::recordable("settings_recent") && !super::recordable("window"));
        // a merged choice (design 4.7) is one change of its row, whichever of its switches changed, and its Undo puts all of them
        // back: the taskbar layout's 0 to 1 changes only dock_left_centre, which has no row of its own.
        // Linux uses a dock_page stub without the taskbar layout or scroll volume helpers (#5071).
        #[cfg(windows)]
        {
            let layout = |v: u8| {
                let mut s = Settings::default();
                crate::dock_page::set_taskbar_layout(&mut s, v);
                s
            };
            let (zero, one) = (layout(0), layout(1));
            let l = recorded(&toml::Table::try_from(&zero).unwrap(), &toml::Table::try_from(&one).unwrap(), &[], 7, super::recordable).unwrap();
            assert_eq!(l.len(), 1, "{l:?}");
            assert_eq!(l[0].0, "dock_apps_left");
            let back = with_old_value(&one, &l[0].0, &l[0].1).unwrap();
            assert_eq!(crate::dock_page::taskbar_layout_of(&back), 0);
            // the scroll choice from "the app's volume" to "the system's": one record, and Undo turns the overall switch off again (with
            // only dock_scroll_volume put back, both would be on and read as the system's volume still)
            let app = Settings { dock_scroll_volume: true, dock_scroll_volume_overall: false, ..Default::default() };
            let mut system = app.clone();
            crate::dock_page::set_scroll_volume(&mut system, 2);
            assert_ne!(crate::dock_page::scroll_volume_of(&system), crate::dock_page::scroll_volume_of(&app));
            let l = recorded(&toml::Table::try_from(&app).unwrap(), &toml::Table::try_from(&system).unwrap(), &[], 8, super::recordable).unwrap();
            assert_eq!(l.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["dock_scroll_volume"]);
            let back = with_old_value(&system, &l[0].0, &l[0].1).unwrap();
            assert_eq!((back.dock_scroll_volume, back.dock_scroll_volume_overall), (true, false));
            // what Tab does, from the round to the other pane: one record, and Undo gives the round back
            let round = Settings { tab_focus_cycle: true, ..Default::default() };
            let other = Settings { tab_switches_panes: true, ..Default::default() };
            let l_tab = recorded(&toml::Table::try_from(&round).unwrap(), &toml::Table::try_from(&other).unwrap(), &[], 9, super::recordable).unwrap();
            assert_eq!(l_tab.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["tab_focus_cycle"]);
            let back = with_old_value(&other, &l_tab[0].0, &l_tab[0].1).unwrap();
            assert_eq!((back.tab_focus_cycle, back.tab_switches_panes), (true, false));
            // a merged row's other field that has a row of its own (the style's maximized backdrop) stays a record of its own
            assert!(crate::dock_page::merged_row_of("dock_maximized_backdrop").is_none());
            // the old value in words, as the row says it (design 4.6): a labelled switch, the Dock's merged choice, the scroll's
            let rows = super::recent_rows(&Settings { settings_recent: vec![l[0].clone(), list[0].clone()], ..system.clone() });
            let words: Vec<Option<String>> = rows.into_iter().map(|r| r.and_then(|r| r.2)).collect();
            let tr = |on: bool| if on { crate::t!("Açık") } else { crate::t!("Kapalı") }.to_string();
            assert_eq!(words, [Some(crate::t!("Uygulamanın sesi").to_string()), Some(tr(d.show_hidden))]);
        }
    }

    fn list_value(t: &toml::Table, f: &str) -> String {
        let mut one = toml::Table::new();
        one.insert(f.to_string(), t.get(f).unwrap().clone());
        toml::to_string(&one).unwrap()
    }

    /// Design 4.3 (M31): a NEW_IN version marks the running version's settings, its betas too, and no other version's.
    #[test]
    fn a_new_in_version_is_the_running_one_or_its_beta() {
        assert!(super::new_in_this_version("1.3.5", "1.3.5-beta.2"));
        assert!(super::new_in_this_version("1.3.5", "1.3.5"));
        assert!(!super::new_in_this_version("1.3.4", "1.3.5"));
        for (f, v) in super::NEW_IN {
            assert!(crate::settings_view::row_of_id(f).is_some_and(|r| r.1.is_some()), "{f} has no row to mark");
            assert!(!v.is_empty());
        }
        if super::NEW_IN.is_empty() {
            assert!(!super::is_new_title("Dock boyutu"));
        }
    }
}
