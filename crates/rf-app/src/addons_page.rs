//! Settings > Eklentiler, the store: the add-ons rustyfiles can install (`addons.rs`), each with its version, licence and source, and Install,
//! Update and Remove. The list is read when the page is first shown (and with "Yeniden dene" after a failure); an install runs on a
//! thread of its own and says how far it is.
//!
//! UPDATES (the user, 2026-12-08: "addons'larda otomatik güncelleme, güncelleme denetleme"). The list is also read in the background,
//! half a minute after the start and then every six hours ([`start_checks`]). A newer version of an installed add-on is shown in the
//! status bar, where one click updates it; with "Eklentileri kendiliğinden güncelle" (off by default) it is installed by itself, once
//! HyperDownload is not downloading anything. An update stops the running add-on first and starts it again after ([`install_blocking`]),
//! so the new version is the one that runs.

use crate::settings::SettingsExt as _;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{h_flex, v_flex};

use rf_ui::input::InputState;

use crate::addons::{self, AddonInfo, Manifest};
use crate::themes_market::{self, ThemeInfo, ThemeList};
use crate::settings_view::{button, card, steps_card};
use crate::t;
use crate::theme::Palette;

/// An install or update under way: the bytes so far and in all, and its cancel switch.
struct Busy {
    done: Arc<AtomicU64>,
    total: u64,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    /// Cached `addons::installed(id)` results keyed by `addons::CHANGES`, populated off the UI thread.
    installed_cache: HashMap<String, (u64, Option<addons::Installed>)>,
    installed_checking: std::collections::HashSet<String>,
    /// Cached `(extension_version, extension_dir)` per add-on id keyed by `addons::CHANGES`.
    extension_info: HashMap<String, (u64, Option<(String, std::path::PathBuf)>)>,
    extension_checking: std::collections::HashSet<String>,
    /// Detected Chromium browsers for the HyperDownload extension card, probed off the UI thread.
    hd_browsers: Option<Vec<crate::hyperdownload::Browser>>,
    hd_browsers_checking: bool,
    /// Cached `hyperdownload::window_exe().is_some()` keyed by `addons::CHANGES`.
    hd_window_exe: Option<(u64, bool)>,
    hd_window_exe_checking: bool,
    manifest: Option<Result<std::rc::Rc<Manifest>, String>>,
    loading: bool,
    busy: HashMap<String, Busy>,
    /// The last thing that went wrong with an add-on (shown under it until the next try).
    errors: HashMap<String, String>,
    /// The themes of the store (`themes.json`), read when the page is first shown.
    themes: Option<Result<std::rc::Rc<ThemeList>, String>>,
    themes_loading: bool,
    /// "Refresh" is reading the list now; what went wrong with the last such read (the list shown stays the one read before).
    refreshing: bool,
    refresh_error: Option<String>,
    /// The search box over the add-ons (made by [`ensure_search`] too): the list is short today and will not stay so.
    addon_search: Option<Entity<InputState>>,
    /// The add-on a link asked for, until the search box is set to it ([`show_card`]).
    wanted: Option<String>,
    /// The search box over the themes (made by [`ensure_search`]: an input needs a window) and what it was last read as.
    theme_search: Option<Entity<InputState>>,
    theme_query: String,
    theme_filter: ThemeFilter,
    /// How many of the matches are on the page (a store of hundreds of themes shows [`THEMES_AT_FIRST`], then more on a click).
    theme_shown: usize,
    /// Each theme's name and author, folded, in the list's order: what the search looks in (made once when the list arrives).
    theme_hay: Vec<String>,
    /// The store's themes that are in the themes folder, by id: read with the list (off the interface thread), then kept up to date
    /// by Install and Remove.
    theme_installed: std::collections::HashSet<String>,
    /// [`Self::theme_installed`] and the applied theme as they were when the list last started over (read, searched, filtered):
    /// those come first ([`installed_first`]). A copy, not the live set, so a card does not jump to the top from under the pointer
    /// as soon as its Install is clicked, while its Apply is the next click.
    theme_first: (std::collections::HashSet<String>, String),
    /// Each add-on's logo once read (`None`: there is none, it could not be read: the card keeps its symbol).
    logos: HashMap<String, Option<Arc<RenderImage>>>,
    logo_loading: std::collections::HashSet<String>,
    /// Add-ons whose logo is to come from the web at its next read, not from the kept copy (set by the page's Refresh).
    fresh_logos: std::collections::HashSet<String>,
    /// The add-on whose row is open: its description, how it is used, its pictures, its buttons and its settings (one at a time).
    open: Option<String>,
    /// Each screenshot once read, with its width over its height (`None`: it could not be read), by its address.
    shots: HashMap<String, Option<(Arc<RenderImage>, f32)>>,
    shot_loading: std::collections::HashSet<String>,
    shot_strip: ShotStrip,
    /// Add-ons whose "Check for updates" is reading the list now, and those it found up to date.
    checking: std::collections::HashSet<String>,
    up_to_date: std::collections::HashSet<String>,
    /// hypersnip's drawing tools after a region (its own settings file, read off the interface thread when its card first shows them).
    hypersnip_tools: Option<bool>,
    hypersnip_tools_reading: bool,
    /// Each add-on's stars and downloads, by id: the numbers kept on disk at once, GitHub's when they have come.
    stats: HashMap<String, addons::Stats>,
    /// The numbers were asked for (once for a list; the page's Refresh asks again), and whether the next asking is the Refresh's.
    stats_asked: bool,
    fresh_stats: bool,
    /// The order the add-ons are shown in.
    addon_sort: AddonSort,
    /// The add-ons that were installed when the list last started over (read, searched, sorted, Settings opened): those come first
    /// ([`addons_installed_first`]). A copy for the reason of [`Self::theme_first`]: a row must not jump away when it is installed
    /// or removed.
    addon_first: std::collections::HashSet<String>,
    /// The words searched and the order chosen that [`Self::addon_first`] was taken for.
    addon_first_for: (String, AddonSort),
}

/// The open add-on's strip of screenshots: whose it is, how far it is scrolled, and how far it was at the last turn of the wheel.
#[derive(Clone, Default)]
struct ShotStrip {
    of: String,
    scroll: ScrollHandle,
    seen: std::rc::Rc<std::cell::Cell<Pixels>>,
}

impl ShotStrip {
    /// Whether the strip moved since the last call. The turn of the wheel that moved it is not the page's as well; one that did not
    /// (the strip is at its end, or all its pictures fit) scrolls the page.
    fn moved(&self, now: Pixels) -> bool {
        self.seen.replace(now) != now
    }
}

/// The order of the add-ons on the page: the list's own, or by a number of theirs (the user, 2026-12-19).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AddonSort {
    #[default]
    List,
    Downloads,
    Stars,
    Name,
}

/// `shown` (indexes into the list) in the chosen order. By a number: the largest first, and an add-on whose numbers have not come
/// (or that is not on GitHub) after those that have them, in the list's order.
fn sorted_addons(list: &[AddonInfo], mut shown: Vec<usize>, sort: AddonSort, stats: &HashMap<String, addons::Stats>) -> Vec<usize> {
    let number = |i: &usize, pick: fn(&addons::Stats) -> u64| std::cmp::Reverse(stats.get(&list[*i].id).map(pick));
    // (cached keys: each name is folded, and each number looked up, once instead of per comparison)
    match sort {
        AddonSort::List => {}
        AddonSort::Downloads => shown.sort_by_cached_key(|i| number(i, |s| s.downloads)),
        AddonSort::Stars => shown.sort_by_cached_key(|i| number(i, |s| s.stars)),
        AddonSort::Name => shown.sort_by_cached_key(|&i| rf_core::entry::fold_case(&list[i].name)),
    }
    shown
}

/// `shown` (indexes into the list, in the chosen order) with the installed add-ons first, each part in the order it had. The list
/// grows with every add-on that joins it, and the ones you have, whose settings and updates you come for, were spread through it.
fn addons_installed_first(list: &[AddonInfo], shown: Vec<usize>, installed: &std::collections::HashSet<String>) -> Vec<usize> {
    // One pass into the two parts, each keeping the chosen order: the same order the stable sort gave,
    // with one installed check per add-on instead of one per comparison.
    let mut first = Vec::new();
    let mut rest = Vec::with_capacity(shown.len());
    for i in shown {
        if installed.contains(&list[i].id) { first.push(i) } else { rest.push(i) }
    }
    first.extend(rest);
    first
}

/// Which add-ons come first is taken again from what is known to be installed now (see `State::addon_first`).
pub(crate) fn start_addon_order(cx: &mut App) {
    let st = state(cx);
    st.addon_first = st.installed_cache.iter().filter(|(_, (_, have))| have.is_some()).map(|(id, _)| id.clone()).collect();
}

/// The add-ons' list with which of them are installed, and the `addons::CHANGES` count that was read at.
struct ListRead {
    manifest: Manifest,
    installed: HashMap<String, Option<addons::Installed>>,
    seen: u64,
}

/// Reads the list and looks which of its add-ons are installed (a folder each: call it off the interface thread). WHY together: the
/// page puts the installed ones first, and asked for row by row they were known only after the rows had been drawn.
fn read_list() -> Result<ListRead, String> {
    let manifest = addons::fetch_manifest()?;
    let seen = addons::CHANGES.load(Ordering::Relaxed);
    let installed = manifest.addons.iter().map(|a| (a.id.clone(), addons::installed(&a.id))).collect();
    Ok(ListRead { manifest, installed, seen })
}

impl ListRead {
    fn updates(&self) -> Vec<AddonInfo> {
        updates_in(&self.manifest, |id| self.installed.get(id).cloned().flatten())
    }

    /// The page shows this list from now on. `again`: its order starts over (not for the background check, which can come while the
    /// page is open).
    fn show(self, again: bool, cx: &mut App) {
        let st = state(cx);
        let again = again || !matches!(st.manifest, Some(Ok(_)));
        for (id, have) in self.installed {
            // (an add-on installed or removed since this was read keeps its newer answer)
            if st.installed_cache.get(&id).is_none_or(|(seen, _)| *seen <= self.seen) {
                st.installed_cache.insert(id, (self.seen, have));
            }
        }
        st.manifest = Some(Ok(std::rc::Rc::new(self.manifest)));
        if again {
            start_addon_order(cx);
        }
    }
}

/// A count in a few characters for the closed row: 830, 9.6K, 32K, 1.2M; `mark` is the language's decimal mark ("9,6K").
fn short_count(n: u64, mark: char) -> String {
    let scaled = |v: f64, unit: &str| {
        if v < 10. { format!("{v:.1}{unit}").replace(".0", "").replace('.', mark.encode_utf8(&mut [0; 4])) } else { format!("{v:.0}{unit}") }
    };
    match n {
        0..=999 => n.to_string(),
        1_000..=999_499 => scaled(n as f64 / 1e3, "K"),
        _ => scaled(n as f64 / 1e6, "M"),
    }
}

/// How long the numbers kept on disk are shown before GitHub is asked again, and how old they must be for the page's Refresh to
/// ask (GitHub answers a computer without an account sixty times an hour: a Refresh pressed again and again must not use them up).
const STATS_KEEP: std::time::Duration = std::time::Duration::from_secs(12 * 3600);
const STATS_KEEP_ON_REFRESH: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Reads the add-ons' stars and downloads, once for a list: the kept numbers first (shown at once), then GitHub's when the kept
/// ones are old or one is missing. An add-on GitHub does not answer for keeps the number it had; nothing here is an error to show.
fn load_stats(list: &[AddonInfo], cx: &mut App) {
    let st = state(cx);
    if st.stats_asked {
        return;
    }
    st.stats_asked = true;
    let keep = if std::mem::take(&mut st.fresh_stats) { STATS_KEEP_ON_REFRESH } else { STATS_KEEP };
    let wanted: Vec<(String, String)> = list.iter().filter(|a| addons::github_repo(&a.source).is_some()).map(|a| (a.id.clone(), a.source.clone())).collect();
    if wanted.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let (kept, age) = cx.background_spawn(async { addons::kept_stats() }).await;
        let enough = kept_is_enough(age, Some(keep)) && wanted.iter().all(|(id, _)| kept.contains_key(id));
        let shown = kept.clone();
        cx.update(|cx| {
            state(cx).stats = shown;
            cx.refresh_windows();
        });
        if enough {
            return;
        }
        let got = cx
            .background_spawn(async move {
                let (all, any) = addons::fetch_stats(&wanted, kept);
                if any {
                    addons::keep_stats(&all);
                }
                all
            })
            .await;
        cx.update(|cx| {
            state(cx).stats = got;
            cx.refresh_windows();
        });
    })
    .detach();
}

/// An add-on's stars and downloads as two small marks (a symbol and the number): short on the closed row, in full in the opened one.
fn stats_marks(p: &Palette, s: addons::Stats, full: bool) -> AnyElement {
    let text = |n: u64| if full { crate::preview::group(n) } else { short_count(n, rf_core::format::decimal_mark()) };
    let mark = |icon: L, n: u64| h_flex().gap_0p5().items_center().child(Icon::new(icon).size(px(11.)).text_color(p.text_tertiary)).child(text(n));
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .items_center()
        .text_xs()
        .text_color(p.text_tertiary)
        .child(mark(L::Star, s.stars))
        .child(mark(L::Download, s.downloads))
        .into_any_element()
}

/// A choice in a row of choices (the themes' filter, the add-ons' order): a pill, tinted when it is the one chosen.
fn chip(p: &Palette, id: &'static str, label: &str, on: bool) -> Stateful<Div> {
    let over = if on { p.accent.opacity(0.2) } else { p.pressed };
    rf_ui::a11y::radio(div().id(id), label.to_string(), on)
        .h(px(28.))
        .px_3()
        .flex()
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(if on { p.accent.opacity(0.0) } else { p.border })
        .bg(if on { p.accent.opacity(0.14) } else { p.hover })
        .text_xs()
        .text_color(if on { p.accent } else { p.text_secondary })
        .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .cursor_pointer()
        .tab_index(0)
        .hover(move |s| s.bg(over))
        .child(label.to_string())
}

/// Matches shown before "Show more", and what each click adds.
const THEMES_AT_FIRST: usize = 12;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum ThemeFilter {
    #[default]
    All,
    Dark,
    Light,
}

impl ThemeFilter {
    /// A theme without a stated appearance is both.
    fn admits(self, appearance: Option<&str>) -> bool {
        match (self, appearance.map(str::trim)) {
            (ThemeFilter::All, _) | (_, None) | (_, Some("")) => true,
            (ThemeFilter::Dark, Some(a)) => a.eq_ignore_ascii_case("dark"),
            (ThemeFilter::Light, Some(a)) => a.eq_ignore_ascii_case("light"),
        }
    }
}

/// A text as the store's search compares it: what every search box folds ([`rf_core::entry::fold_search`]), and also the
/// curly apostrophes and "œ", so "d'ecran" and "oeil", as typed on a keyboard, find "d’écran" and "œil".
fn store_fold(s: &str) -> String {
    rf_core::entry::fold_search(s).replace(['‘', '’'], "'").replace('œ', "oe")
}

/// What the theme search looks in: the name and the author.
fn theme_hay(t: &ThemeInfo) -> String {
    store_fold(&format!("{} {}", t.name, t.author.as_deref().unwrap_or("")))
}

/// The indexes (into the list) of the themes that match the typed words (every word in the name or the author) and the filter.
fn matching_themes(list: &[ThemeInfo], hay: &[String], query: &str, filter: ThemeFilter) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(store_fold).collect();
    (0..list.len())
        .filter(|&i| filter.admits(list[i].appearance.as_deref()) && hay.get(i).is_some_and(|h| words.iter().all(|w| h.contains(w.as_str()))))
        .collect()
}

/// `hits` (indexes into the list) with the applied theme first, then the other installed ones, then the rest, each part in the list's
/// order. The store lists about 2000 themes, twelve at a time: a theme installed from far down the list had to be looked for again
/// (pressing Show more page after page) to apply it again after trying another one.
fn installed_first(list: &[ThemeInfo], hits: Vec<usize>, installed: &std::collections::HashSet<String>, applied: &str) -> Vec<usize> {
    // One pass into the three parts, each keeping the list's order: the same order the stable sort by part gave,
    // with one installed check per theme instead of one per comparison.
    let mut applied_first = Vec::new();
    let mut installed_rest = Vec::new();
    let mut others = Vec::with_capacity(hits.len());
    for i in hits {
        let id = list[i].id.as_str();
        if installed.contains(id) {
            if id == applied { applied_first.push(i) } else { installed_rest.push(i) }
        } else {
            others.push(i);
        }
    }
    applied_first.extend(installed_rest);
    applied_first.extend(others);
    applied_first
}

/// The order's copy of the installed themes and the applied one is taken again from the live set (see `State::theme_first`).
fn start_theme_order(cx: &mut App) {
    let applied = cx.global::<crate::settings::Settings>().theme_folder.clone();
    let st = state(cx);
    st.theme_first = (st.theme_installed.clone(), applied);
}

/// The indexes (into the list) of the add-ons that match the typed words: every word has to be somewhere in what the page says
/// about the add-on (`words_of`: its name, its maker, what it is and what it does, in the user's language and in the list's own).
/// Nothing typed: all of them.
fn matching_addons(list: &[AddonInfo], query: &str, words_of: impl Fn(&AddonInfo) -> String) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(store_fold).collect();
    if words.is_empty() {
        return (0..list.len()).collect();
    }
    (0..list.len())
        .filter(|&i| {
            let hay = store_fold(&words_of(&list[i]));
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

/// Everything the page says about an add-on, as one text for the search (both the active language and English, issue 6538).
fn addon_words(info: &AddonInfo) -> String {
    addon_words_for(info, crate::i18n::active().code())
}

fn addon_words_for(info: &AddonInfo, lang: &str) -> String {
    let mut text = format!("{} {} {}", info.name, info.id, info.author.as_deref().unwrap_or(""));
    for part in [
        Some(summary_for(info, lang)),
        details_for(info, lang),
        usage_for(info, lang),
        info.summary.clone(),
        info.description.clone(),
        info.usage.clone(),
    ]
    .into_iter()
    .flatten()
    {
        text.push(' ');
        text.push_str(&part);
    }
    text
}

fn ensure_addon_search(window: &mut Window, cx: &mut App) {
    if state(cx).addon_search.is_none() {
        let e = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Eklenti ara")));
        // typing redraws the page (the box is not part of a view of its own)
        cx.observe(&e, |_, cx| cx.refresh_windows()).detach();
        state(cx).addon_search = Some(e);
    }
}

/// The add-on a link on a web page names: its row open, and the list searched for it at the next draw (the box needs the window). An id
/// that is not in the list finds nothing, as a word typed there would. It installs nothing.
pub(crate) fn show_card(id: &str, cx: &mut App) {
    let st = state(cx);
    st.open = Some(id.to_string());
    st.wanted = Some(id.to_string());
    cx.refresh_windows();
}

/// The search boxes of the add-ons and of the themes, made on first need (called by the settings page, which has the window).
pub fn ensure_search(window: &mut Window, cx: &mut App) {
    ensure_addon_search(window, cx);
    if let Some(id) = state(cx).wanted.take()
        && let Some(search) = state(cx).addon_search.clone()
    {
        search.update(cx, |s, cx| s.set_value(id, window, cx));
    }
    if state(cx).theme_search.is_some() {
        return;
    }
    let e = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Tema ara")));
    // typing redraws the page (the box is not part of a view of its own)
    cx.observe(&e, |_, cx| cx.refresh_windows()).detach();
    state(cx).theme_search = Some(e);
}

impl Global for State {}

#[cfg(windows)]
pub(crate) fn show_cloud_settings(installed: bool, window: &mut Window, cx: &mut App) {
    crate::settings_view::open_addons(window, cx);
    // (installed, its settings are on its own page now, design 1.10; not installed, the store with its row)
    if installed {
        open_addon_page(crate::hyperdrive::ID, cx);
        return;
    }
    ensure_search(window, cx);
    let id = crate::hyperdrive::ID;
    state(cx).open = installed.then(|| id.to_string());
    if let Some(search) = state(cx).addon_search.clone() {
        search.update(cx, |s, cx| s.set_value(if installed { id } else { "" }, window, cx));
    }
}

fn state(cx: &mut App) -> &mut State {
    if !cx.has_global::<State>() {
        cx.set_global(State::default());
    }
    cx.global_mut::<State>()
}

pub(crate) fn installed_on_page(id: &str, cx: &mut App) -> Option<addons::Installed> {
    let seen = addons::CHANGES.load(Ordering::Relaxed);
    let st = state(cx);
    if let Some((cached_seen, installed)) = st.installed_cache.get(id)
        && *cached_seen == seen
    {
        return installed.clone();
    }
    // (the last answer stands until the new one is here: without it every card showed "Install" for a moment at each change)
    let last = st.installed_cache.get(id).and_then(|(_, installed)| installed.clone());
    if st.installed_checking.insert(id.to_string()) {
        let id_owned = id.to_string();
        cx.spawn(async move |cx| {
            let probe = id_owned.clone();
            let installed = cx.background_spawn(async move { addons::installed(&probe) }).await;
            cx.update(|cx| {
                let st = state(cx);
                st.installed_cache.insert(id_owned.clone(), (seen, installed));
                st.installed_checking.remove(&id_owned);
                crate::settings_view::pages_changed(cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
    last
}

fn extension_info_on_page(id: &str, cx: &mut App) -> Option<(String, std::path::PathBuf)> {
    let seen = addons::CHANGES.load(Ordering::Relaxed);
    let st = state(cx);
    if let Some((cached_seen, info)) = st.extension_info.get(id)
        && *cached_seen == seen
    {
        return info.clone();
    }
    if st.extension_checking.insert(id.to_string()) {
        let id_owned = id.to_string();
        cx.spawn(async move |cx| {
            let probe = id_owned.clone();
            let info = cx
                .background_spawn(async move { addons::extension_version(&probe).zip(addons::extension_dir(&probe)) })
                .await;
            cx.update(|cx| {
                let st = state(cx);
                st.extension_info.insert(id_owned.clone(), (seen, info));
                st.extension_checking.remove(&id_owned);
                cx.refresh_windows();
            });
        })
        .detach();
    }
    None
}

fn hd_browsers_on_page(cx: &mut App) -> Vec<crate::hyperdownload::Browser> {
    let st = state(cx);
    if let Some(browsers) = &st.hd_browsers {
        return browsers.clone();
    }
    if !st.hd_browsers_checking {
        st.hd_browsers_checking = true;
        cx.spawn(async move |cx| {
            let browsers = cx.background_spawn(async { crate::hyperdownload::browsers() }).await;
            cx.update(|cx| {
                let st = state(cx);
                st.hd_browsers = Some(browsers);
                st.hd_browsers_checking = false;
                cx.refresh_windows();
            });
        })
        .detach();
    }
    Vec::new()
}

fn hd_window_exe_on_page(cx: &mut App) -> bool {
    let seen = addons::CHANGES.load(Ordering::Relaxed);
    let st = state(cx);
    if let Some((cached_seen, has)) = st.hd_window_exe
        && cached_seen == seen
    {
        return has;
    }
    if !st.hd_window_exe_checking {
        st.hd_window_exe_checking = true;
        cx.spawn(async move |cx| {
            let has = cx.background_spawn(async { crate::hyperdownload::window_exe().is_some() }).await;
            cx.update(|cx| {
                let st = state(cx);
                st.hd_window_exe = Some((seen, has));
                st.hd_window_exe_checking = false;
                crate::settings_view::pages_changed(cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
    false
}

fn load(cx: &mut App) {
    let st = state(cx);
    if st.loading {
        return;
    }
    st.loading = true;
    cx.spawn(async move |cx| {
        let got = cx.background_spawn(async { read_list() }).await;
        cx.update(|cx| {
            state(cx).loading = false;
            match got {
                Ok(list) => list.show(true, cx),
                Err(e) => state(cx).manifest = Some(Err(e)),
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The page's "Refresh": reads the add-ons' list again now (the background check reads it every six hours), so new add-ons and
/// new versions show at once, in the page and in the status bar. The themes' list is read again with it. A read that fails
/// leaves the list as it was and says so.
fn refresh_list(cx: &mut App) {
    let st = state(cx);
    if st.refreshing {
        return;
    }
    st.refreshing = true;
    st.refresh_error = None;
    // Refresh also picks up helpers, extensions, or browsers restored or removed outside this window.
    st.installed_cache.clear();
    st.extension_info.clear();
    st.hd_browsers = None;
    st.hd_window_exe = None;
    st.up_to_date.clear();
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let got = cx.background_spawn(async { read_list() }).await;
        cx.update(|cx| {
            let st = state(cx);
            st.refreshing = false;
            match got {
                Ok(list) => {
                    *WAITING.lock().unwrap() = list.updates();
                    // (the logos are read again too, from the web this once)
                    st.fresh_logos = list.manifest.addons.iter().map(|a| a.id.clone()).collect();
                    st.logos.clear();
                    // (and the stars and downloads, unless they were read a few minutes ago)
                    st.stats_asked = false;
                    st.fresh_stats = true;
                    // (the themes are read again when the page next draws them)
                    st.themes = None;
                    list.show(true, cx);
                }
                Err(e) => st.refresh_error = Some(e),
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// What the add-on is for, in the user's language (the list's own words are English).
fn description(id: &str) -> Option<&'static str> {
    match id {
        "hyperdrive" => Some(t!("Google Drive, OneDrive, Dropbox ve diğer bulut hesaplarınızdaki klasörlere göz atın ve dosya aktarın.")),
        "hyperdownload" => Some(t!("İndirme yöneticisi: bir dosyayı birçok bağlantıyla birden indirir, duraklatılıp kaldığı yerden sürdürülür; torrent ve magnet bağlantılarını da indirir")),
        "hypertask" => Some(t!("Görev yöneticisi: çalışan işlemler, hizmetler ve işlemci, bellek, disk, ağ ve ekran kartı kullanımı")),
        "inalterm" => Some(t!("Terminal: bölünmüş paneller, dosya ağacı, HyperGlass ve Zed temaları")),
        _ => None,
    }
}

/// What the add-on does, at length: our own words for our own add-ons (in the user's language), else the list's.
fn details(info: &AddonInfo) -> Option<String> {
    details_for(info, crate::i18n::active().code())
}

fn details_for(info: &AddonInfo, lang: &str) -> Option<String> {
    let own = match info.id.as_str() {
        "hyperdrive" => Some(t!("hyperdrive, rclone kullanır. Bulut klasörlerini sekmelerde açabilir, aktarımları Durum Merkezi'nde izleyebilirsiniz. hyperdrive'ı kaldırsanız da hesaplarınız rclone yapılandırmasında kalır.")),
        "hyperdownload" => Some(t!("Tarayıcının indirmelerini devralan indirme yöneticisi. Bir dosyayı birçok bağlantıya bölerek indirir; duraklatılan ya da kesilen indirme kaldığı yerden sürer. Torrent dosyalarını ve magnet bağlantılarını da indirir. İndirilenler rustyfiles'ın içinde, kendi sayfasında listelenir.")),
        "hypertask" => Some(t!("Windows Görev Yöneticisi'nin yerine geçebilen görev yöneticisi: çalışan işlemleri ve hizmetleri listeler; işlemci, bellek, disk, ağ ve ekran kartı kullanımını gösterir.")),
        "inalterm" => Some(t!("Bir terminal: panelleri bölünebilir, yanında bir dosya ağacı vardır; HyperGlass zeminini ve Zed temalarını kullanır.")),
        _ => None,
    };
    own.map(str::to_string)
        .or_else(|| info.description_for(lang).map(str::to_string))
        .or_else(|| info.summary_for(lang).map(str::to_string))
        .filter(|t| !t.trim().is_empty())
}

/// How the add-on is used once it is installed: our own words for our own add-ons, else the list's.
fn usage(info: &AddonInfo) -> Option<String> {
    usage_for(info, crate::i18n::active().code())
}

fn usage_for(info: &AddonInfo, lang: &str) -> Option<String> {
    let own = match info.id.as_str() {
        "hyperdrive" => Some(t!("Kurulumdan sonra aşağıdaki “hyperdrive hesaplarını göster” seçeneğini açın. Bir hesap ekleyip kenar çubuğundan seçin.")),
        "hyperdownload" => Some(t!("Kurulunca kenar çubuğuna hyperdownload satırı gelir; indirmeler orada görünür. Tarayıcıdan indirme alması için aşağıdaki tarayıcı uzantısını tarayıcınıza yükleyin. İndirme klasörünü ve sayfanın sekmede mi ayrı pencerede mi açılacağını aşağıdaki ayarlardan seçersiniz.")),
        "hypertask" => Some(t!("Aç düğmesiyle ya da Başlat menüsünden başlatılır; isterseniz masaüstüne kısayolu konur. Aşağıdaki ayar açıkken Dock'un sağ tık menüsündeki ve Başlat'taki Görev Yöneticisi de HyperTask'ı açar.")),
        "inalterm" => Some(t!("Aç düğmesiyle ya da Başlat menüsünden başlatılır. Kuruluyken rustyfiles'ın terminal seçiminde de yer alır: \"Terminalde aç\" komutu klasörü inalterm'de açabilir.")),
        _ => None,
    };
    own.map(str::to_string).or_else(|| info.usage_for(lang).map(str::to_string)).filter(|t| !t.trim().is_empty())
}

/// The row's one line: our own words for our own add-ons, else the list's.
fn summary(info: &AddonInfo) -> String {
    summary_for(info, crate::i18n::active().code())
}

fn summary_for(info: &AddonInfo, lang: &str) -> String {
    description(&info.id).map(str::to_string).or_else(|| info.summary_for(lang).map(str::to_string)).unwrap_or_default()
}

/// A screenshot of an add-on, read in the background the first time its row is opened: the web first, then the copy kept on disk.
/// `None` until it has come, and for good when neither has it (the strip then leaves it out).
fn shot(url: &str, cx: &mut App) -> Option<(Arc<RenderImage>, f32)> {
    let st = state(cx);
    if let Some(got) = st.shots.get(url) {
        return got.clone();
    }
    if !(url.starts_with("https://") || url.starts_with("thumbnail:")) || !st.shot_loading.insert(url.to_string()) {
        return None;
    }
    let url = url.to_string();
    cx.spawn(async move |cx| {
        let from = url.clone();
        let got = cx.background_spawn(async move { read_shot(&from) }).await;
        cx.update(|cx| {
            let st = state(cx);
            st.shot_loading.remove(&url);
            st.shots.insert(url, got);
            cx.refresh_windows();
        });
    })
    .detach();
    None
}

/// The height a screenshot is drawn at in the opened row.
const SHOT_H: f32 = 180.;

/// Where a screenshot is kept: beside the add-ons, by the SHA-256 of its address (an address is no file name).
fn shot_path(url: &str) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let name: String = Sha256::digest(url.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect();
    Some(addons::root()?.join("shots").join(name))
}

/// Whether the copy kept on disk is used without asking the web: there is one (`age` is how old) and it is not older than
/// `max_age` (`None`: at any age).
fn kept_is_enough(age: Option<std::time::Duration>, max_age: Option<std::time::Duration>) -> bool {
    age.is_some_and(|a| max_age.is_none_or(|m| a <= m))
}

/// How old a file is (a time in the future counts as just written).
fn file_age(path: &std::path::Path) -> Option<std::time::Duration> {
    Some(std::fs::metadata(path).ok()?.modified().ok()?.elapsed().unwrap_or_default())
}

/// A logo kept on disk is used for this long before the web is asked for it again (the user, 2026-12-18: the pictures of the list
/// were downloaded again at every start).
const LOGO_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// A screenshot: the copy kept on disk when there is one (its file is named after its address, so a new picture has a new
/// address and an old copy is never stale), else from the web, and kept. Runs off the interface thread.
fn read_shot(url: &str) -> Option<(Arc<RenderImage>, f32)> {
    if let Some(hex) = url.strip_prefix("thumbnail:") {
        if hex.len() > 128 * 1024 || !hex.is_ascii() || hex.len() % 2 != 0 {
            return None;
        }
        let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i+2], 16)).collect::<Result<Vec<_>, _>>().ok()?;
        return decode_shot(&bytes);
    }
    let path = shot_path(url);
    if let Some(kept) = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| decode_shot(&b)) {
        return Some(kept);
    }
    let fresh = addons::read_source_max(url, 8 << 20).ok().filter(|b| decode_shot(b).is_some());
    if let (Some(bytes), Some(path)) = (&fresh, &path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, bytes);
    }
    let bytes = fresh.or_else(|| path.and_then(|p| std::fs::read(p).ok()))?;
    decode_shot(&bytes)
}

/// A screenshot's picture at twice its drawn height (for a 2x screen), with its width over its height. A picture from the web is
/// decoded with the decoder's limits on and refused beyond 8192 px a side. Pure.
fn decode_shot(bytes: &[u8]) -> Option<(Arc<RenderImage>, f32)> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    if img.width() == 0 || img.height() == 0 {
        return None;
    }
    let ratio = img.width() as f32 / img.height() as f32;
    let h = (SHOT_H as u32 * 2).min(img.height());
    let w = ((h as f32 * ratio).round() as u32).max(1);
    let mut buf = img.resize_exact(w, h, image::imageops::FilterType::Lanczos3).to_rgba8();
    crate::icon_theme::to_bgra(buf.as_mut());
    Some((Arc::new(RenderImage::new(vec![image::Frame::new(buf)])), ratio))
}

/// Installs or updates `info` with the add-on stopped for it. HyperDownload, when it runs, is asked to end (it saves its list of
/// downloads and takes them up again when it starts), the new version goes in beside the old one, and it is started again when it was
/// running. Before this an update left the old version running until the next start of the PC or of the add-on. Blocking.
pub(crate) fn install_blocking(info: &AddonInfo, update_only: bool, progress: &dyn Fn(u64, u64), cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    #[cfg(not(windows))]
    let _ = update_only;
    #[cfg(windows)]
    if info.id == crate::hyperdrive::ID {
        return crate::hyperdrive::change_files(|| {
            // A queued update can outlive removal. Check again under the same lock as Remove.
            if update_only && !newer_than_installed(info, addons::installed(&info.id).as_ref()) {
                return Ok(());
            }
            addons::install(info, progress, cancelled).map(|_| ())
        }, false);
    }
    let hd = info.id == crate::hyperdownload::ID;
    let was_running = hd
        && addons::installed(&info.id).is_some()
        && crate::hyperdownload::running().is_some_and(|rpc| {
            let _ = rpc.call("aria2.shutdown", vec![]);
            true
        });
    if was_running {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < until && crate::hyperdownload::running().is_some() {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
    let r = addons::install(info, progress, cancelled).map(|_| ());
    // HyperDownload: the browsers learn where its host is
    if r.is_ok() && hd {
        crate::hyperdownload::register_host();
    }
    // (after a failed update too: the old version is still the installed one)
    if was_running {
        let _ = crate::hyperdownload::connect();
    }
    // hypersnip: an older one that keeps running (resident for its hotkey, or left by its settings window) kept answering every snip
    // after an update (2026-12-20). The new one is started as at sign-in: from 0.1.7 it ends an older one from a sibling version
    // folder and takes its place, and it ends by itself when it has no hotkey to hold.
    if r.is_ok()
        && info.id == "hypersnip"
        && let Some(exe) = addons::program(&info.id)
        && let Err(e) = std::process::Command::new(&exe).arg("--resident").spawn()
    {
        log::warn!("add-on: the updated hypersnip did not start: {e}");
    }
    r
}

/// Whether a list of downloads (HyperDownload's `aria2.tellActive`) has one still downloading. A torrent that is complete and only
/// seeds does not count. Pure.
fn downloading(active: &[serde_json::Value]) -> bool {
    let num = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()).unwrap_or(0);
    active.iter().any(|d| {
        let total = num(&d["totalLength"]);
        total == 0 || num(&d["completedLength"]) < total
    })
}

/// Whether HyperDownload is downloading something now. Blocking.
fn hd_busy() -> bool {
    crate::hyperdownload::running()
        .and_then(|rpc| rpc.call("aria2.tellActive", vec![]).ok())
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|list| downloading(&list))
}

fn newer_than_installed(info: &AddonInfo, have: Option<&addons::Installed>) -> bool {
    have.is_some_and(|h| addons::newer(&info.version, &h.version))
}

/// The installed add-ons the list has a newer version of, for this processor.
fn updates_in(m: &Manifest, mut installed: impl FnMut(&str) -> Option<addons::Installed>) -> Vec<AddonInfo> {
    m.addons
        .iter()
        .filter(|i| i.file().is_some() && newer_than_installed(i, installed(&i.id).as_ref()))
        .cloned()
        .collect()
}

/// The updates the last background check found, until they are installed (the status bar offers them).
static WAITING: std::sync::Mutex<Vec<AddonInfo>> = std::sync::Mutex::new(Vec::new());

/// The first add-on update waiting, as "hyperdownload 0.3.0", for the status bar.
pub fn update_waiting() -> Option<String> {
    WAITING.lock().ok()?.first().map(|i| format!("{} {}", i.name, i.version))
}

/// Starts the background checks for add-on updates. (A test copy with its own `RUSTYFILES_CONFIG_DIR` has its own add-ons there,
/// so it checks and updates only those; `RUSTYFILES_ADDONS_MANIFEST` gives it a list of its own.)
pub fn start_checks(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(30)).await;
        loop {
            // (with ANY add-on installed: this asked only when HyperDownload was, from the time it was the one add-on, so a PC with
            // HyperTask or inalterm alone never heard of their updates in the background)
            if cx.background_spawn(async { addons::any_installed() }).await {
                if let Ok(list) = cx.background_spawn(async { read_list() }).await {
                    let ups = list.updates();
                    let auto = cx.update(|cx| {
                        // the page shows what was read now (and its Update button)
                        list.show(false, cx);
                        cx.global::<crate::settings::Settings>().addons_auto_update
                    });
                    *WAITING.lock().unwrap() = ups.clone();
                    cx.update(|cx| cx.refresh_windows());
                    if auto {
                        for info in ups {
                            // only while nothing is downloading; otherwise at the next check
                            if !cx.background_spawn(async { hd_busy() }).await {
                                let _ = cx.update(|cx| update_now(info, cx));
                            }
                        }
                    }
                }
            }
            cx.background_executor().timer(std::time::Duration::from_secs(6 * 60 * 60)).await;
        }
    })
    .detach();
}

/// The status bar's click: every waiting update is installed.
pub fn update_waiting_now(cx: &mut App) {
    let list = WAITING.lock().map(|w| w.clone()).unwrap_or_default();
    for info in list {
        update_now(info, cx);
    }
}

/// Updates one add-on with a card in the Status Center that shows the download.
fn update_now(info: AddonInfo, cx: &mut App) {
    if state(cx).busy.contains_key(&info.id) {
        return;
    }
    let title = format!("{} {} {}", t!("Eklenti güncelleniyor:"), info.name, info.version);
    let id = info.id.clone();
    let on_done: crate::status_center::OnDone = Box::new(move |ok, cx: &mut App| {
        if ok {
            if let Ok(mut w) = WAITING.lock() {
                w.retain(|i| i.id != id);
            }
        }
        cx.refresh_windows();
    });
    crate::status_center::start_with_id(
        cx,
        title,
        move |t| {
            let progress = |done: u64, total: u64| (t.on_progress)((total / 1024) as u32, (done / 1024) as u32, None);
            install_blocking(&info, true, &progress, &|| t.cancel.load(Ordering::Relaxed)).map(|_| true).map_err(|e| anyhow::anyhow!(e))
        },
        Some(on_done),
    );
}

fn install(info: AddonInfo, update_only: bool, cx: &mut App) {
    let id = info.id.clone();
    let done = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let total = info.file().map_or(0, |f| f.size);
    let st = state(cx);
    st.errors.remove(&id);
    st.busy.insert(id.clone(), Busy { done: done.clone(), total, cancel: cancel.clone() });
    // the page shows the progress: it is drawn again now and then while the install runs
    cx.spawn({
        let id = id.clone();
        async move |cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let going = cx.update(|cx| {
                    cx.refresh_windows();
                    cx.try_global::<State>().is_some_and(|s| s.busy.contains_key(&id))
                });
                if !going {
                    break;
                }
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let (d, c) = (done.clone(), cancel.clone());
        let installed_id = info.id.clone();
        let got = cx
            .background_spawn(async move { install_blocking(&info, update_only, &|n, _| d.store(n, Ordering::Relaxed), &|| c.load(Ordering::Relaxed)) })
            .await;
        cx.update(|cx| {
            if got.is_ok() {
                if let Ok(mut w) = WAITING.lock() {
                    w.retain(|i| i.id != installed_id);
                }
                // inalterm, once installed, is the terminal the menus and the toolbar open, unless one was chosen by hand
                let current = cx.global::<crate::settings::Settings>().terminal_path.clone();
                if let Some(to) = terminal_after_install(&installed_id, &current) {
                    crate::settings::update(cx, |s| s.choose_terminal(to));
                }
            }
            let st = cx.global_mut::<State>();
            st.busy.remove(&id);
            // (a cancelled one is no error to show)
            if let Err(e) = got && e != addons::CANCELLED {
                st.errors.insert(id, e);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Removes an add-on: its running program is ended first, off the interface thread.
///
/// WHY (discussions 825 and 827: "clicking the Remove button did nothing ... I had to manually open Task Manager, locate the process,
/// and end the task before I could remove it"). HyperDownload keeps running in the background after a download, and a browser keeps
/// its host started from the same folder while the extension is on; Windows does not delete a program that is running, so the folder
/// stayed and the button only showed an error under the card. The add-on is asked to end (HyperDownload's own shutdown call, which
/// saves its list), and whatever still runs from its folder a moment later is ended.
fn remove(id: String, cx: &mut App) {
    // the add-on's own undoing, when its list entry names one (an argument, never a command line)
    let undo = state(cx)
        .manifest
        .as_ref()
        .and_then(|m| m.as_ref().ok())
        .and_then(|m| m.addons.iter().find(|a| a.id == id))
        .and_then(|a| a.undo_argument(&addons::installed(&id)?.version));
    let task = cx.background_spawn({
        let id = id.clone();
        async move {
            #[cfg(windows)]
            if id == crate::hyperdrive::ID {
                return crate::hyperdrive::change_files(|| addons::remove(&id), true);
            }
            // (it may end the running copy itself, and saves what it has. It is waited on for up to 2 minutes: undoing a change
            // under HKLM asks through the UAC prompt (HyperTask's Task Manager replacement), and the folder's programs are ended
            // right after this wait, which ended the prompt's helper before the person had answered it)
            if let (Some(arg), Some(exe)) = (&undo, addons::program(&id))
                && let Ok(mut child) = std::process::Command::new(&exe).arg(arg).spawn()
            {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
                while std::time::Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            if id == crate::hyperdownload::ID {
                crate::hyperdownload::unregister_host();
                if let Some(rpc) = crate::hyperdownload::running() {
                    let _ = rpc.call("aria2.shutdown", vec![]);
                }
            }
            if let Some(dir) = addons::dir_of(&id) {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while std::time::Instant::now() < until && !rf_win::folder_procs::running_in(&dir).is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                rf_win::folder_procs::end_in(&dir, std::time::Duration::from_secs(3));
            }
            addons::remove(&id)
        }
    });
    cx.spawn(async move |cx| {
        let got = task.await;
        let _ = cx.update(|cx| {
            #[cfg(windows)]
            if got.is_ok() && id == crate::hyperdrive::ID {
                // A pending status bar update must not reinstall a removed helper.
                if let Ok(mut waiting) = WAITING.lock() {
                    waiting.retain(|i| i.id != id);
                }
                crate::settings::update(cx, |s| s.hyperdrive_enabled = false);
            }
            let st = state(cx);
            let gone = got.is_ok() && id == crate::ctx_menu::INALTERM;
            match got {
                Ok(()) => {
                    st.errors.remove(&id);
                }
                Err(e) => {
                    st.errors.insert(id, format!("{}: {e}", t!("Kaldırılamadı (program açık olabilir)")));
                }
            }
            // (a terminal that is gone is not left as the one chosen: back to the automatic choice)
            if gone && rf_win::shell::is_inalterm(&cx.global::<crate::settings::Settings>().terminal_path) {
                crate::settings::update(cx, |s| s.choose_terminal(String::new()));
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Starts an add-on's program with rustyfiles' theme and language (it takes them for its first frame: HyperTask's README) and
/// `extra`, off the interface thread.
fn start_program(exe: std::path::PathBuf, extra: Option<&'static str>, cx: &mut App) {
    start_program_with(exe, extra.map(str::to_string).into_iter().collect(), cx)
}

/// An add-on's program with rustyfiles' theme, language and look, and `extra` arguments after them.
pub(crate) fn start_program_with(exe: std::path::PathBuf, extra: Vec<impl Into<std::ffi::OsString>>, cx: &mut App) {
    let s = cx.global::<crate::settings::Settings>();
    let theme = match s.theme {
        crate::settings::ThemePref::System => "system",
        crate::settings::ThemePref::Light => "light",
        crate::settings::ThemePref::Dark => "dark",
        crate::settings::ThemePref::Black => "black",
    };
    let mut args: Vec<std::ffi::OsString> = vec!["--theme".into(), theme.into(), "--lang".into(), s.language.code().into()];
    args.extend(extra.into_iter().map(Into::into));
    // where the whole look is, kept up to date while it runs (docs/addons.md)
    crate::addon_look::refresh(cx);
    let look = crate::addon_look::path();
    std::thread::spawn(move || {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(&args);
        if let Some(look) = look {
            cmd.env("RUSTYFILES_LOOK", look);
        }
        if let Err(e) = cmd.spawn() {
            log::warn!("add-on: could not start {}: {e}", exe.display());
        }
    });
}

fn open_url(url: String) {
    std::thread::spawn(move || {
        let _ = rf_win::shell::open(std::path::Path::new(&url));
    });
}

/// HyperDownload's folder for what the browsers hand it (HyperDownload issues 1 and 3). The browser's helper reads it from
/// `host.json`, written again at each change, so it holds from the next download on.
fn download_folder_card(p: &Palette, cx: &mut App) -> AnyElement {
    let s = cx.global::<crate::settings::Settings>();
    let custom = !s.hd_downloads.trim().is_empty();
    let shown = crate::hyperdownload::download_folder(s).map(|d| d.display().to_string()).unwrap_or_default();
    card(
        p,
        L::FolderDown,
        t!("İndirme klasörü"),
        Some(shown.as_str()),
        h_flex()
            .gap_2()
            .children(custom.then(|| {
                button("hd-downloads-reset", p, t!("Varsayılan"), |_, cx| {
                    crate::settings::update(cx, |s| s.hd_downloads.clear());
                    // (off this thread: the registration waits a moment for the add-on's own)
                    let now = cx.global::<crate::settings::Settings>().clone();
                    cx.background_spawn(async move { crate::hyperdownload::register_host_with(&now) }).detach();
                })
            }))
            .child(button("hd-downloads", p, t!("Değiştir…"), |_, cx| {
                let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
                let title = t!("İndirmelerin klasörünü seçin");
                rf_win::sta::run(move |owner| {
                    let _ = tx.send(rf_win::dialogs::pick(owner, title, rf_win::dialogs::Pick::Folder));
                });
                cx.spawn(async move |cx| {
                    if let Ok(Some(path)) = rx.await {
                        let _ = cx.update(|cx| {
                            crate::settings::update(cx, |s| s.hd_downloads = path.to_string_lossy().into_owned());
                            let now = cx.global::<crate::settings::Settings>().clone();
                            cx.background_spawn(async move { crate::hyperdownload::register_host_with(&now) }).detach();
                        });
                    }
                })
                .detach();
            }))
            .into_any_element(),
    )
}

/// The key of an add-on's browser extension in the page's state (what is busy, what went wrong).
fn extension_key(id: &str) -> String {
    format!("{id}-extension")
}

/// HyperDownload's browser extension, which is not in the browsers' stores yet and so is loaded by hand. What can be done for
/// the user is done here: the extension's folder is put ready (downloaded, checked against the list's SHA-256, in a place that
/// stays), its path is copied, and the browser is opened. The rest is theirs there (the extensions page, Developer mode, "Load
/// unpacked", paste): a browser lets no program add an extension for it, and Chrome does not even open `chrome://extensions`
/// when it is named on its command line (tried 2026-12-05: a new tab came up instead), so the card says the address to type.
///
/// WHY (Discord, 2026-12-04: "i can't load the unpacked extension", after choosing the repository's folder instead of the one
/// inside it; the user: "there is no way to install the extension in hyperdownload's settings").
fn extension_card(info: &AddonInfo, p: &Palette, cx: &mut App) -> Option<AnyElement> {
    info.extension.as_ref()?;
    let key = extension_key(&info.id);
    let busy = state(cx).busy.contains_key(&key);
    let error = state(cx).errors.get(&key).cloned();
    let mut desc = t!("Tarayıcının indirmelerini hyperdownload'a verir. Henüz mağazalarda değil, elle yüklenir: tarayıcınızın düğmesine basın (klasör hazırlanır, yolu panoya kopyalanır, tarayıcı açılır). Tarayıcıda adres çubuğuna chrome://extensions yazın (Edge: edge://extensions, Brave: brave://extensions), Geliştirici modunu açın, \"Paketlenmemiş öğe yükle\"ye basın ve klasör kutusuna yolu yapıştırın.").to_string();
    if let Some((v, dir)) = extension_info_on_page(&info.id, cx) {
        desc.push('\n');
        desc.push_str(&format!("{} {v} · {}", t!("Hazır olan sürüm:"), dir.display()));
    }
    if let Some(e) = &error {
        desc.push('\n');
        desc.push_str(e);
    }
    let browsers = hd_browsers_on_page(cx);
    let browsers_ready = state(cx).hd_browsers.is_some();
    if browsers_ready && browsers.is_empty() {
        desc.push('\n');
        desc.push_str(t!("Chrome, Edge, Brave, Yandex Browser, Vivaldi ya da Opera bulunamadı."));
    }
    let control: AnyElement = if busy {
        div().text_sm().text_color(p.text_secondary).child(t!("Hazırlanıyor…")).into_any_element()
    } else {
        let mut row = h_flex().gap_2();
        // (with no browser found the folder and its path can still be had, for one that isn't known here)
        if browsers.is_empty() {
            let info = info.clone();
            row = row.child(button("hd-extension-folder", p, t!("Klasörü hazırla ve yolunu kopyala"), move |_, cx| load_extension(info.clone(), None, cx)));
        }
        for b in browsers {
            let (info, exe) = (info.clone(), b.exe);
            row = row.child(button(SharedString::from(format!("hd-extension-{}", b.name)), p, b.name, move |_, cx| load_extension(info.clone(), Some(exe.clone()), cx)));
        }
        row.into_any_element()
    };
    Some(steps_card(p, L::Puzzle, t!("Tarayıcı uzantısı"), &desc, control))
}

/// A browser's button of [`extension_card`]: the folder ready (as it is when it already is this version's), its path on the
/// clipboard, the browser open (when one was found).
fn load_extension(info: AddonInfo, exe: Option<std::path::PathBuf>, cx: &mut App) {
    let key = extension_key(&info.id);
    let st = state(cx);
    st.errors.remove(&key);
    st.busy.insert(key.clone(), Busy { done: Arc::new(AtomicU64::new(0)), total: 0, cancel: Arc::new(AtomicBool::new(false)) });
    cx.refresh_windows();
    let ext_id = info.id.clone();
    cx.spawn(async move |cx| {
        let got = cx
            .background_spawn(async move {
                match (addons::extension_version(&info.id), addons::extension_dir(&info.id)) {
                    (Some(v), Some(dir)) if v == info.version => Ok(dir),
                    _ => addons::install_extension(&info, &|| false),
                }
            })
            .await;
        cx.update(|cx| {
            state(cx).extension_info.remove(&ext_id);
            let failed = match got {
                Ok(dir) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(dir.to_string_lossy().into_owned()));
                    exe.and_then(|exe| std::process::Command::new(&exe).spawn().err().map(|e| format!("{}: {e}", exe.display())))
                }
                Err(e) => Some(e),
            };
            let st = cx.global_mut::<State>();
            st.busy.remove(&key);
            if let Some(e) = failed {
                st.errors.insert(key, e);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The symbol of an add-on's tile (the page had one picture for all of them).
/// The add-on's logo, read in the background the first time it is asked for: the web first (a new logo shows), then the copy kept
/// on disk (no connection). `None` until it has come, and for good when neither has it: the card shows [`symbol`] then.
fn logo(info: &AddonInfo, cx: &mut App) -> Option<Arc<RenderImage>> {
    let st = state(cx);
    if let Some(l) = st.logos.get(&info.id) {
        return l.clone();
    }
    let url = info.icon.clone().filter(|u| u.starts_with("https://"))?;
    if !st.logo_loading.insert(info.id.clone()) {
        return None;
    }
    let id = info.id.clone();
    // (after the page's Refresh the web is asked once more, whatever the kept copy's age)
    let fresh = st.fresh_logos.remove(&info.id);
    cx.spawn(async move |cx| {
        let key = id.clone();
        let got = cx.background_spawn(async move { read_logo(&key, &url, fresh) }).await;
        cx.update(|cx| {
            let st = state(cx);
            st.logo_loading.remove(&id);
            st.logos.insert(id, got);
            cx.refresh_windows();
        });
    })
    .detach();
    None
}

/// Where an add-on's logo is kept: beside the add-ons, by its id and the address's kind of file.
fn logo_path(id: &str, url: &str) -> Option<std::path::PathBuf> {
    // (an id with a path in it would name a file elsewhere)
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || id.starts_with('.') {
        return None;
    }
    let ext = url.rsplit('.').next().filter(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "ico" | "svg")).unwrap_or("png");
    Some(addons::root()?.join("logos").join(format!("{id}.{}", ext.to_ascii_lowercase())))
}

/// The logo: the copy kept on disk while it is younger than [`LOGO_KEEP`], else from the web (and kept), and the kept copy again
/// when the web does not answer. `fresh_wanted` (the page's Refresh) asks the web whatever the copy's age. Runs off the interface
/// thread.
fn read_logo(id: &str, url: &str, fresh_wanted: bool) -> Option<Arc<RenderImage>> {
    let path = logo_path(id, url);
    if !fresh_wanted
        && kept_is_enough(path.as_deref().and_then(file_age), Some(LOGO_KEEP))
        && let Some(kept) = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| decode_logo(&b, url))
    {
        return Some(kept);
    }
    let fresh = addons::read_source_max(url, 2 << 20).ok().filter(|b| decode_logo(b, url).is_some());
    if let (Some(bytes), Some(path)) = (&fresh, &path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, bytes);
    }
    let bytes = fresh.or_else(|| path.and_then(|p| std::fs::read(p).ok()))?;
    decode_logo(&bytes, url)
}

/// A PNG, ICO or SVG's picture for the card (twice its 44 px, for a 2x screen). Pure.
fn decode_logo(bytes: &[u8], url: &str) -> Option<Arc<RenderImage>> {
    if url.to_ascii_lowercase().ends_with(".svg") {
        return crate::icon_theme::raster_svg_bytes(bytes, 88);
    }
    let img = image::load_from_memory(bytes).ok()?;
    let mut buf = img.resize(88, 88, image::imageops::FilterType::Lanczos3).to_rgba8();
    crate::icon_theme::to_bgra(buf.as_mut());
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// The add-ons with a page of their own in Settings (design 1.10, M23), in the order the left list shows them: the ones
/// `has_settings` names.
const PAGES: [(&str, crate::settings_nav::Sub); 5] = {
    use crate::settings_nav::Sub;
    [
        (crate::hyperdownload::ID, Sub::AddonHyperDownload),
        ("hypertask", Sub::AddonHyperTask),
        (crate::ctx_menu::INALTERM, Sub::AddonInalterm),
        ("hypersnip", Sub::AddonHypersnip),
        ("hyperdrive", Sub::AddonHyperdrive),
    ]
};

/// Which of [`PAGES`] are installed now (bit i: `PAGES[i]`), and the `addons::CHANGES` count it was read at. WHY kept here: the left
/// list asks on every draw, and whether an add-on is installed is read from its folder, which must not happen on the interface thread.
static PAGES_INSTALLED: AtomicU8 = AtomicU8::new(0);
static PAGES_READ_AT: AtomicU64 = AtomicU64::new(u64::MAX);
/// Whether [`PAGES_INSTALLED`] was read once. WHY: until then every add-on reads as not installed, and an add-on's page asked for
/// before Settings was ever drawn (`--settings=addons/<id>` at the start, a what's-new card) went to the store instead.
static PAGES_KNOWN: AtomicBool = AtomicBool::new(false);

/// Whether it is known yet which add-ons with a page are installed ([`watch_pages`] has read it once).
pub(crate) fn pages_known() -> bool {
    PAGES_KNOWN.load(Ordering::Relaxed)
}

/// The add-on whose page `sub` is.
pub(crate) fn id_of_page(sub: crate::settings_nav::Sub) -> Option<&'static str> {
    PAGES.iter().find(|x| x.1 == sub).map(|x| x.0)
}

/// The page of an add-on that has one.
fn page_of(id: &str) -> Option<crate::settings_nav::Sub> {
    PAGES.iter().find(|x| x.0 == id && has_settings(id)).map(|x| x.1)
}

/// Whether an add-on's page is shown: the add-on is installed (as last read) and has settings on this system.
pub(crate) fn has_page(sub: crate::settings_nav::Sub) -> bool {
    PAGES.iter().position(|x| x.1 == sub).is_some_and(|i| has_settings(PAGES[i].0) && PAGES_INSTALLED.load(Ordering::Relaxed) & (1 << i) != 0)
}

/// Notes that an add-on is installed (a click on its row knows it): its page can be opened before the next read.
fn note_installed(id: &str) {
    if let Some(i) = PAGES.iter().position(|x| x.0 == id) {
        PAGES_INSTALLED.fetch_or(1 << i, Ordering::Relaxed);
    }
}

/// Reads again which add-ons with a page are installed, off the interface thread, when one was installed or removed since the
/// last read (and once at the start); the window is drawn again if that changed.
pub(crate) fn watch_pages(cx: &mut App) {
    let now = addons::CHANGES.load(Ordering::Relaxed);
    if PAGES_READ_AT.swap(now, Ordering::Relaxed) == now {
        return;
    }
    cx.spawn(async move |cx| {
        let mask = cx
            .background_spawn(async { PAGES.iter().enumerate().filter(|(_, (id, _))| addons::installed(id).is_some()).fold(0u8, |m, (i, _)| m | (1 << i)) })
            .await;
        let changed = PAGES_INSTALLED.swap(mask, Ordering::Relaxed) != mask;
        // (the first read is drawn even when it found none: a page kept for it is left then, see `settings_view::render`)
        let first = !PAGES_KNOWN.swap(true, Ordering::Relaxed);
        if changed || first {
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

/// Opens an installed add-on's page in Settings.
fn open_addon_page(id: &str, cx: &mut App) {
    if let Some(sub) = page_of(id) {
        note_installed(id);
        crate::settings_view::open_place(crate::settings_nav::Place::sub(sub), cx);
        cx.refresh_windows();
    }
}

/// Whether an add-on has settings of its own in rustyfiles (its card gets a "Settings" button).
fn has_settings(id: &str) -> bool {
    id == crate::hyperdownload::ID || id == "hypertask" || id == crate::ctx_menu::INALTERM || id == "hypersnip" || (cfg!(windows) && id == "hyperdrive")
}

/// hypersnip's drawing tools as its card shows them: read from its file the first time (true, its default, until then).
fn hypersnip_tools(cx: &mut App) -> bool {
    let st = state(cx);
    // (not for Settings' search, which only wants the card's name: it left hypersnip out for this, and found nothing of it, issue 7007)
    if st.hypersnip_tools.is_none() && !st.hypersnip_tools_reading && !crate::settings_view::collecting() {
        st.hypersnip_tools_reading = true;
        cx.spawn(async move |cx| {
            let on = cx.background_spawn(async { addons::hypersnip_tools() }).await;
            cx.update(|cx| {
                let st = state(cx);
                st.hypersnip_tools = Some(on);
                st.hypersnip_tools_reading = false;
                cx.refresh_windows();
            });
        })
        .detach();
    }
    state(cx).hypersnip_tools.unwrap_or(true)
}

/// The card's switch: shown at once, written to hypersnip's file on a worker thread (a failure is said under the card).
fn set_hypersnip_tools(on: bool, cx: &mut App) {
    state(cx).hypersnip_tools = Some(on);
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let r = cx.background_spawn(async move { addons::set_hypersnip_tools(on) }).await;
        cx.update(|cx| {
            let st = state(cx);
            match r {
                Ok(()) => {
                    st.errors.remove("hypersnip");
                }
                Err(e) => {
                    log::warn!("add-on: hypersnip's setting was not written: {e}");
                    st.errors.insert("hypersnip".into(), e);
                    st.hypersnip_tools = None;
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The terminal rustyfiles should use once the add-on `id` is installed, when that changes it: inalterm becomes the terminal
/// (the user, 2026-12-18: "let it be the default") unless another terminal was chosen by hand (`current` is not empty).
fn terminal_after_install(id: &str, current: &str) -> Option<String> {
    (id == crate::ctx_menu::INALTERM && current.trim().is_empty()).then(|| crate::ctx_menu::INALTERM.to_string())
}

/// "Check for updates" on one add-on's card: the list is read again now, and the card says whether there is something newer.
fn check_one(id: String, cx: &mut App) {
    let st = state(cx);
    if !st.checking.insert(id.clone()) {
        return;
    }
    st.up_to_date.remove(&id);
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let got = cx.background_spawn(async { addons::fetch_manifest() }).await;
        cx.update(|cx| {
            let installed = installed_on_page(&id, cx);
            let st = state(cx);
            st.checking.remove(&id);
            match got {
                Ok(m) => {
                    let newer = m.addons.iter().find(|i| i.id == id).is_some_and(|i| {
                        i.file().is_some() && newer_than_installed(i, installed.as_ref())
                    });
                    if !newer {
                        st.up_to_date.insert(id.clone());
                    }
                    st.errors.remove(&id);
                    st.manifest = Some(Ok(std::rc::Rc::new(m)));
                }
                Err(e) => {
                    st.errors.insert(id, e);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The settings of an installed add-on, under the cards when its "Settings" button is on, and always while Settings' search reads
/// the pages (so they are found by name: an add-on's settings belong to the search only while it is installed).
fn addon_settings(id: &str, info: Option<&AddonInfo>, p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    let mut out = Vec::new();
    match id {
        #[cfg(windows)]
        crate::hyperdrive::ID => {
            let on = cx.global::<crate::settings::Settings>().hyperdrive_enabled;
            let error = (on && crate::hyperdrive::failed()).then(|| t!("hyperdrive yanıt vermedi. Yeniden denemek için kapatıp açın."));
            out.push(card(
                p,
                L::Cloud,
                t!("hyperdrive hesaplarını göster"),
                error.or(Some(t!("hyperdrive, rclone kullanır. Hesap bilgileri rclone yapılandırmasında saklanır."))),
                crate::settings_view::switch("hyperdrive-enabled", p, on, move |_, cx| crate::settings::update(cx, |s| s.hyperdrive_enabled = !on)),
            ));
            if on && matches!(crate::hyperdrive::accounts(cx), crate::hyperdrive::Accounts::Ready(_)) {
                out.push(card(p, L::Plus, t!("hyperdrive hesabı ekle"), None,
                    button("hyperdrive-add", p, t!("Ekle"), crate::hyperdrive::account::show)));
            }
        }
        crate::hyperdownload::ID => {
            let has_window_exe = hd_window_exe_on_page(cx);
            // a hyperdownload with a window of its own keeps its engine's settings there (speed limits, queue, torrents)
            if has_window_exe {
                out.push(card(p, L::Settings, t!("hyperdownload'ın kendi ayarları"), Some(t!("Hız sınırı, sıra ve torrent ayarları hyperdownload'ın penceresinde")),
                    button("hd-window-settings", p, t!("Aç"), |_, cx| { crate::hyperdownload::open_window(vec!["--settings".into()], cx); })));
            }
            out.push(download_folder_card(p, cx));
            let own = cx.global::<crate::settings::Settings>().hd_own_window;
            out.push(card(
                p,
                L::PictureInPicture2,
                t!("İndirilenler ayrı pencerede açılsın"),
                Some(t!("Kenar çubuğundaki hyperdownload satırı, sayfayı sekme yerine kendi penceresinde açar")),
                crate::settings_view::switch("hd-own-window", p, own, move |_, cx| crate::settings::update(cx, |s| s.hd_own_window = !own)),
            ));
            if has_window_exe {
                let in_tab = cx.global::<crate::settings::Settings>().hd_downloads_in_tab;
                out.push(card(
                    p,
                    L::PanelTop,
                    t!("İndirilenler rustyfiles sekmesinde açılsın"),
                    Some(t!("Kenar çubuğundaki hyperdownload satırı, hyperdownload'ın kendi penceresi yerine rustyfiles'ın sayfasını açar")),
                    crate::settings_view::switch("hd-in-tab", p, in_tab, move |_, cx| crate::settings::update(cx, |s| s.hd_downloads_in_tab = !in_tab)),
                ));
            }
            let notices = cx.global::<crate::settings::Settings>().hd_torrent_notices;
            out.push(card(
                p,
                L::Bell,
                t!("Torrent başlayınca ve bitince bildir"),
                Some(t!("Windows bildirimi gösterir: videoysa İzle düğmesiyle, bitince Klasörde göster ile")),
                crate::settings_view::switch("hd-torrent-notices", p, notices, move |_, cx| crate::settings::update(cx, |s| s.hd_torrent_notices = !notices)),
            ));
            if let Some(info) = info {
                out.extend(extension_card(info, p, cx));
            }
        }
        crate::ctx_menu::INALTERM => {
            let on = rf_win::shell::is_inalterm(&cx.global::<crate::settings::Settings>().terminal_path);
            out.push(card(
                p,
                L::SquareTerminal,
                t!("rustyfiles'ın terminali inalterm olsun"),
                Some(t!("Sağ tık menüsündeki \"Terminalde aç\" ve \"Terminalde yönetici olarak aç\" satırları, araç çubuğundaki terminal düğmesi ve kısayolu inalterm'i açar. Kapalıyken terminal kendiliğinden seçilir; başka bir terminali Ayarlar'daki terminal seçiminden belirleyebilirsiniz.")),
                crate::settings_view::switch("addon-inalterm-default", p, on, move |_, cx| {
                    crate::settings::update(cx, |s| s.choose_terminal(if on { String::new() } else { crate::ctx_menu::INALTERM.to_string() }))
                }),
            ));
        }
        "hypersnip" => {
            let snip = cx.global::<crate::settings::Settings>().hypersnip_snip;
            out.push(card(
                p,
                L::Scissors,
                t!("Ekran alıntısını hypersnip alsın"),
                Some(t!("Kontrol merkezindeki Ekran alıntısı düğmesi, rustyfiles --snip ve rustyfiles Explorer'ın yerine çalışırken Win+Shift+S, rustyfiles'ın kendi alıntısı yerine hypersnip'i açar. Explorer çalışırken Win+Shift+S Windows'undur; hypersnip'in kendi ayarlarından başka bir kısayol seçebilirsiniz.")),
                crate::settings_view::switch("addon-hypersnip-snip", p, snip, move |_, cx| crate::settings::update(cx, |s| s.hypersnip_snip = !snip)),
            ));
            // (the same switch as the pen button on hypersnip's toolbar: its setting "Copy as soon as a region is drawn", turned around)
            let on = hypersnip_tools(cx);
            out.push(card(
                p,
                L::PenTool,
                t!("Bölge seçilince çizim araçları açılsın"),
                Some(t!("Seçilen bölgenin yanında oklar, şekiller, yazı, bulanıklaştırma gibi araçlar çıkar; Enter ya da Ctrl+C ile kopyalanır. Kapalıyken bölge çizilir çizilmez panoya kopyalanır. Aynı düğme hypersnip'in araç çubuğunda da var.")),
                crate::settings_view::switch("addon-hypersnip-tools", p, on, move |_, cx| set_hypersnip_tools(!on, cx)),
            ));
            // (hypersnip keeps the rest of its settings in a window of its own: what the row's Settings button started before M23)
            out.push(card(
                p,
                L::Settings,
                t!("hypersnip'in kendi ayarları"),
                Some(t!("Kısayol tuşu, kayıt klasörü ve hypersnip'in diğer ayarları kendi penceresindedir.")),
                button("addon-hypersnip-own-settings", p, t!("Aç"), |_, cx| {
                    if let Some(exe) = addons::program("hypersnip") {
                        start_program(exe, Some("--settings"), cx);
                    }
                }),
            ));
        }
        "hypertask" => {
            // (the Dock's row, drawn by the Dock's table: its home is here, design 1.10 and 5.1 M16, and it was a second card for
            // the same setting beside the Dock page's; on Windows only, where the Dock and its table are)
            #[cfg(windows)]
            out.extend(crate::dock_page::rows_of(p, cx.global::<crate::settings::Settings>(), crate::dock_page::Section::HyperTask));
            #[cfg(not(windows))]
            {
                let on = cx.global::<crate::settings::Settings>().dock_hypertask;
                out.push(card(
                    p,
                    L::Activity,
                    t!("Windows Görev Yöneticisi yerine HyperTask'ı aç"),
                    Some(t!("Dock'un sağ tık menüsündeki ve Başlat'taki Görev Yöneticisi, HyperTask kuruluysa onu açar (Ayarlar › Eklentiler). Kurulu değilse Windows'un Görev Yöneticisi eskisi gibi açılır.")),
                    crate::settings_view::switch("addon-hypertask-dock", p, on, move |_, cx| crate::settings::update(cx, |s| s.dock_hypertask = !on)),
                ));
            }
            // (no administrator right and no registry change: rustyfiles' own keyboard layer catches the keys, so it works while rustyfiles runs)
            let key_on = cx.global::<crate::settings::Settings>().hypertask_key;
            out.push(card(
                p,
                L::Keyboard,
                t!("Ctrl+Shift+Esc HyperTask'i açsın"),
                Some(t!("Ctrl+Shift+Esc tuşlarına basınca Windows'un Görev Yöneticisi yerine HyperTask açılır. Yönetici izni ya da kayıt defteri değişikliği gerekmez; rustyfiles çalışırken geçerlidir. HyperTask kurulu değilse ya da açılamazsa Windows'un Görev Yöneticisi açılır.")),
                crate::settings_view::switch("addon-hypertask-key", p, key_on, move |_, cx| crate::settings::update(cx, |s| s.hypertask_key = !key_on)),
            ));
        }
        _ => {}
    }
    out
}

fn symbol(id: &str) -> L {
    match id {
        "hyperdrive" => L::Cloud,
        "hyperdownload" => L::CloudDownload,
        "hypertask" => L::Activity,
        "inalterm" => L::SquareTerminal,
        "hypersnip" => L::Scissors,
        _ => L::Package,
    }
}

/// A button of a store card. `primary` is the card's one main action (accent filled); the others are quiet. Tab reaches it, and
/// the focus ring shows where it stands (the plain `button` has none).
fn action(id: impl Into<ElementId>, p: &Palette, label: impl Into<SharedString>, primary: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let ring = p.text;
    let label: SharedString = label.into();
    let base = rf_ui::a11y::button(div().id(id), label.clone())
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .rounded(crate::theme::RADIUS_SM)
        .border_1()
        .text_sm()
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(move |s| s.border_color(ring))
        .active(|s| s.opacity(0.8));
    let base = if primary {
        let accent = p.accent;
        base.bg(accent).border_color(accent).text_color(p.accent_text).font_weight(FontWeight::MEDIUM).hover(|s| s.opacity(0.9))
    } else {
        base.bg(p.hover).border_color(p.border).hover(|s| s.bg(p.pressed))
    };
    base.child(label).on_click(move |_, window, cx| run(window, cx)).into_any_element()
}

/// The small pill of a card: who made it, "Installed", "Experimental".
pub(crate) fn pill(p: &Palette, icon: Option<L>, text: impl Into<SharedString>, tint: bool) -> AnyElement {
    let (fg, bg, line) = if tint { (p.accent, p.accent.opacity(0.14), p.accent.opacity(0.0)) } else { (p.text_secondary, p.hover, p.border) };
    h_flex()
        .flex_shrink_0()
        .h(px(20.))
        .px(px(7.))
        .gap_1()
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(line)
        .bg(bg)
        .text_size(px(11.))
        .text_color(fg)
        .whitespace_nowrap()
        .children(icon.map(|i| Icon::new(i).size(px(11.)).text_color(fg)))
        .child(text.into())
        .into_any_element()
}

/// The maker's badge: "rustyfiles" (accent) or "Community · author" (neutral).
pub(crate) fn maker_badge(p: &Palette, maker: addons::Maker, author: Option<&str>) -> AnyElement {
    match maker {
        addons::Maker::Rustyfiles => pill(p, Some(L::BadgeCheck), "rustyfiles", true),
        addons::Maker::Community => {
            let who = author.map(str::trim).filter(|a| !a.is_empty());
            let text = match who {
                Some(a) => format!("{} · {a}", t!("Topluluk")),
                None => t!("Topluluk").to_string(),
            };
            pill(p, Some(L::Users), text, false)
        }
    }
}

/// A store card's frame: it takes the width the grid gives it and the height of the tallest in its row.
pub(crate) fn tile(p: &Palette) -> Div {
    v_flex().flex_1().min_w_0().gap_3().p_4().rounded(crate::theme::RADIUS).bg(p.hover).border_1().border_color(p.border)
}

/// Cards in rows of `cols` of equal width. A row that is not full gets empty places, so the last card keeps the width of the others.
pub(crate) fn grid(cards: Vec<AnyElement>, cols: usize) -> AnyElement {
    let cols = cols.max(1);
    let mut rows = v_flex().w_full().gap_3();
    let mut it = cards.into_iter().peekable();
    while it.peek().is_some() {
        let mut row = h_flex().w_full().gap_3().items_stretch();
        for n in 0..cols {
            row = row.child(match it.next() {
                Some(c) => v_flex().flex_1().min_w_0().child(c).into_any_element(),
                None => div().id(SharedString::from(format!("grid-gap-{n}"))).flex_1().min_w_0().into_any_element(),
            });
        }
        rows = rows.child(row);
    }
    rows.into_any_element()
}

/// How many cards fit in a row of the Settings pane: two, three when it is wide, one when it is narrow. A pane not measured yet gets two.
pub(crate) fn columns(cx: &mut App) -> usize {
    match crate::settings_view::content_width(cx) {
        w if w <= 0.0 => 2,
        w if w >= 900.0 => 3,
        w if w >= 560.0 => 2,
        _ => 1,
    }
}

/// A section's title, with the number of what it holds.
pub(crate) fn heading(p: &Palette, title: &str, note: Option<String>) -> AnyElement {
    h_flex()
        .pt_5()
        .pb_1()
        .gap_2()
        .items_baseline()
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.to_string()))
        .children(note.map(|n| div().text_xs().text_color(p.text_secondary).child(n)))
        .into_any_element()
}

/// A page's empty, loading or failed state: a symbol, what is the matter, what to do.
pub(crate) fn notice(p: &Palette, icon: L, title: &str, body: Option<&str>, control: Option<AnyElement>) -> AnyElement {
    v_flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_4()
        .py_6()
        .rounded(crate::theme::RADIUS)
        .border_1()
        .border_color(p.border)
        .child(Icon::new(icon).size(px(24.)).text_color(p.text_tertiary))
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(p.text).child(title.to_string()))
        .children(body.map(|b| div().max_w(px(460.)).text_xs().text_center().text_color(p.text_secondary).child(b.to_string())))
        .children(control.map(|c| div().pt_1().child(c)))
        .into_any_element()
}

/// A download's progress: a thin bar under the card's words.
pub(crate) fn progress_bar(p: &Palette, fraction: Option<f32>) -> AnyElement {
    let track = div().w_full().h(px(4.)).rounded_full().bg(p.border).overflow_hidden();
    match fraction {
        Some(f) => track.child(div().h_full().rounded_full().bg(p.accent).w(relative(f.clamp(0.02, 1.0)))).into_any_element(),
        // (size not known: a part of the bar stands for the work going on)
        None => track.child(div().h_full().rounded_full().bg(p.accent).w(relative(0.3))).into_any_element(),
    }
}

/// One add-on's row of the store. Closed, it is one line: the logo, the name, who made it, what it is, where it stands. A click
/// opens it in place (one row at a time): what it does at length, how it is used, its pictures, its buttons, and its settings.
///
/// WHY A LIST THAT OPENS (the user, 2026-12-17; before it, Discord: "hyperdownload settings button goes nowhere"). The cards showed
/// every add-on at the same size with every button, and an add-on's settings opened under ALL the cards, a screen further down.
fn addon_row(info: &AddonInfo, p: &Palette, cx: &mut App) -> AnyElement {
    let id = info.id.clone();
    let have = installed_on_page(&id, cx);
    if id == "hyperdrive" && state(cx).installed_checking.contains(&id) {
        return div().into_any_element();
    }
    let busy = state(cx).busy.get(&id).map(|b| (b.done.load(Ordering::Relaxed), b.total, b.cancel.clone()));
    let error = state(cx).errors.get(&id).cloned();
    let available = info.file().is_some();
    let update = available && newer_than_installed(info, have.as_ref());
    let open = state(cx).open.as_deref() == Some(id.as_str());
    let stats = state(cx).stats.get(&id).copied();

    let mut badges = h_flex().gap_1p5().flex_shrink_0().items_center().child(maker_badge(p, info.maker(), info.author.as_deref()));
    if info.experimental {
        badges = badges.child(crate::settings_view::experimental_pill(p));
    }
    // the systems it has a build for (the user, 2026-12-20: which add-on runs where, at a glance)
    for sys in info.systems() {
        badges = badges.child(pill(p, Some(L::Monitor), sys.name(), false));
    }
    // the add-on's own logo when it has come (the web, or the copy kept for no connection), else our symbol for it
    let mark: AnyElement = match logo(info, cx) {
        Some(l) => img(l).flex_shrink_0().size(px(36.)).rounded(crate::theme::RADIUS_SM).into_any_element(),
        None => div()
            .flex_shrink_0()
            .size(px(36.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(crate::theme::RADIUS_SM)
            .bg(p.accent.opacity(0.14))
            .child(Icon::new(symbol(&id)).size(icon::LG).text_color(p.accent))
            .into_any_element(),
    };
    let toggle = {
        let id = id.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let st = state(cx);
            st.open = if st.open.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
            cx.refresh_windows();
        }
    };
    let ring = p.text;
    // (the part that opens the row: the buttons at its end are beside it, not inside it, so a press on one does not open or close)
    let head = rf_ui::a11y::toggle_button(h_flex().id(SharedString::from(format!("addon-row-{id}"))), info.name.clone(), open)
        .flex_1()
        .min_w_0()
        .gap_3()
        .items_center()
        .cursor_pointer()
        .tab_index(0)
        .rounded(crate::theme::RADIUS_SM)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |s| s.border_color(ring))
        .child(Icon::new(if open { L::ChevronDown } else { L::ChevronRight }).size(icon::SM).text_color(p.text_tertiary))
        .child(mark)
        // three lines (the user, 2026-12-24: "isim, altında taglar, altında açıklama"): the name, with its downloads; under it its
        // tags (who makes it, experimental, the systems it runs on); under them what it does, two lines with an ellipsis while the
        // row is closed, the whole sentence when it is open (issue 3643)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        // (a narrow window cuts the numbers at the line's end off; nothing runs under the buttons)
                        .overflow_hidden()
                        .child(div().flex_shrink_0().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(info.name.clone()))
                        .children(stats.filter(|_| !open).map(|s| stats_marks(p, s, false))),
                )
                .child(badges.flex_wrap())
                .child({
                    let line = div().text_xs().text_color(p.text_secondary);
                    if open { line } else { line.line_clamp(2).text_ellipsis() }.child(summary(info))
                }),
        )
        .on_click(toggle);

    // At the right, where it stands and what to do with it: installed, its version, its settings and a check for a new version
    // (or the update itself when there is one); not installed, Install (the user, 2026-12-24).
    let mut stand = h_flex().flex_shrink_0().gap_2().items_center();
    if update {
        stand = stand.child(pill(p, Some(L::ArrowUp), format!("{} {}", t!("Yeni sürüm:"), info.version), true));
    } else if let Some(h) = &have {
        stand = stand.child(pill(p, Some(L::CircleCheck), format!("{} {}", t!("Kurulu"), h.version), false));
    }
    // (closed only: the opened row has every button at its foot)
    if busy.is_none() && !open {
        if have.is_some() && has_settings(&id) {
            let sid = id.clone();
            // (its page in Settings since M23, design 1.10: the settings were inside the opened row, under all its cards; hypersnip's
            // page has the button for hypersnip's own window, what this button started before)
            stand = stand.child(action(SharedString::from(format!("addon-quick-settings-{id}")), p, t!("Ayarlar"), false, move |_, cx| {
                open_addon_page(&sid, cx);
            }));
        }
        if update {
            let i = info.clone();
            stand = stand.child(action(SharedString::from(format!("addon-quick-update-{id}")), p, t!("Güncelle"), true, move |_, cx| install(i.clone(), true, cx)));
        } else if have.is_some() {
            // a small round button beside the version, its word in the tooltip (the user: "sadece ikon da olabilir")
            let checking = state(cx).checking.contains(&id);
            let up_to_date = state(cx).up_to_date.contains(&id);
            let cid = id.clone();
            stand = stand.child(crate::settings_view::icon_button(
                SharedString::from(format!("addon-quick-check-{id}")),
                p,
                if up_to_date && !checking { L::Check } else { L::RefreshCw },
                if checking { t!("Denetleniyor…") } else if up_to_date { t!("Güncel") } else { t!("Güncellemeleri denetle") },
                move |_, cx| check_one(cid.clone(), cx),
            ));
        } else if available {
            let i = info.clone();
            stand = stand.child(action(SharedString::from(format!("addon-quick-install-{id}")), p, t!("Kur"), true, move |_, cx| install(i.clone(), false, cx)));
        }
    }

    let mut frame = v_flex()
        .w_full()
        .rounded(crate::theme::RADIUS)
        .bg(p.hover)
        .border_1()
        .border_color(if open { p.accent.opacity(0.5) } else { p.border })
        .child(h_flex().w_full().gap_3().p_3().items_center().child(head).child(stand));
    // a download shows on the closed row too
    if let Some((done, total, _)) = &busy {
        let fraction = (*total > 0).then(|| *done as f32 / *total as f32);
        frame = frame.child(div().px_3().pb_3().child(progress_bar(p, fraction)));
    }
    if let Some(e) = &error {
        frame = frame.child(div().px_3().pb_3().text_xs().text_color(p.danger).child(e.clone()));
    }
    if !open {
        return frame.into_any_element();
    }

    let mut meta = h_flex().gap_x_3().gap_y_1().flex_wrap().items_center().text_xs().text_color(p.text_tertiary);
    meta = meta.child(format!("v{}", info.version)).child(info.license.clone());
    if let Some(f) = info.file().filter(|f| f.size > 0) {
        meta = meta.child(rf_core::format::size(f.size));
    }
    if let Some(s) = stats {
        meta = meta.child(stats_marks(p, s, true));
    }
    // (a web page only: Windows would start a program or open a network folder named here)
    if info.source.starts_with("https://") {
        let source = info.source.clone();
        meta = meta.child(
            rf_ui::a11y::link(h_flex().id(SharedString::from(format!("addon-source-{id}"))), t!("Kaynak kodu"))
                .gap_1()
                .items_center()
                .text_color(p.accent)
                .cursor_pointer()
                .tab_index(0)
                .hover(|s| s.underline())
                .child(Icon::new(L::ExternalLink).size(px(11.)).text_color(p.accent))
                .child(t!("Kaynak kodu"))
                .on_click(move |_, _, _| open_url(source.clone())),
        );
    }
    if have.is_some() && !update && state(cx).up_to_date.contains(&id) {
        meta = meta.child(pill(p, Some(L::Check), t!("Güncel"), false));
    }

    let footer: AnyElement = match (&busy, &have) {
        (Some((done, total, cancel)), _) => {
            let (done, total, cancel) = (*done, *total, cancel.clone());
            let text = if total > 0 { format!("{} {}", t!("İndiriliyor"), crate::i18n::pct((done * 100 / total.max(1)).min(100) as f32)) } else { format!("{} {}", t!("İndiriliyor"), rf_core::format::size(done)) };
            let fraction = (total > 0).then(|| done as f32 / total as f32);
            v_flex()
                .gap_2()
                .child(progress_bar(p, fraction))
                .child(
                    h_flex().gap_2().items_center().justify_between().child(div().text_sm().text_color(p.text_secondary).child(text)).child(action(
                        SharedString::from(format!("addon-cancel-{id}")),
                        p,
                        t!("İptal"),
                        false,
                        move |_, _| cancel.store(true, Ordering::Relaxed),
                    )),
                )
                .into_any_element()
        }
        (None, Some(h)) => {
            let mut row = h_flex().gap_2().flex_wrap().items_center();
            // a program of its own (HyperTask, RustyWallpaper, Atonacht): opened from here. It had no other way in (Discord, 2026-12-10: "I don't even know how
            // to start it"). HyperDownload is not: it runs in the background and its window is the app's Downloads page.
            let program = addons::opens(&id).then(|| addons::program(&id)).flatten();
            let can_open = program.is_some();
            if let Some(exe) = program {
                // hypersnip's own start is its settings window, so its card says so with a Settings button, and Open takes a snip
                // (asked for on 2026-12-20: "the settings button did not come here")
                let snip = id == "hypersnip";
                let (label, extra) = if snip { (t!("Ekran alıntısı al"), Some("--snip")) } else { (t!("Aç"), None) };
                let open_exe = exe.clone();
                row = row.child(action(SharedString::from(format!("addon-open-{id}")), p, label, !update, move |_, cx| {
                    start_program(open_exe.clone(), extra, cx)
                }));
                if snip {
                    row = row.child(action(SharedString::from(format!("addon-settings-{id}")), p, t!("Ayarlar"), false, move |_, cx| {
                        start_program(exe.clone(), Some("--settings"), cx)
                    }));
                }
            }
            // its settings are on its page in Settings (design 1.10, M23); hypersnip's own window is the button above
            if id != "hypersnip" && has_settings(&id) {
                let sid = id.clone();
                row = row.child(action(SharedString::from(format!("addon-page-{id}")), p, t!("Ayarlar"), false, move |_, cx| open_addon_page(&sid, cx)));
            }
            if update {
                let i = info.clone();
                row = row.child(action(SharedString::from(format!("addon-update-{id}")), p, t!("Güncelle"), true, move |_, cx| install(i.clone(), true, cx)));
            } else {
                // each add-on can be asked about now, apart from the background check every six hours
                let checking = state(cx).checking.contains(&id);
                let cid = id.clone();
                row = row.child(action(
                    SharedString::from(format!("addon-check-{id}")),
                    p,
                    if checking { t!("Denetleniyor…") } else { t!("Güncellemeleri denetle") },
                    false,
                    move |_, cx| check_one(cid.clone(), cx),
                ));
            }
            // a desktop shortcut, only when asked for (the Start menu entry is made on its own)
            if addons::can_add_desktop_link(&id) {
                let did = id.clone();
                row = row.child(action(SharedString::from(format!("addon-desktop-{id}")), p, t!("Masaüstüne kısayol"), false, move |_, cx| {
                    let did = did.clone();
                    cx.spawn(async move |cx| {
                        let r = cx.background_spawn(async move { addons::add_desktop_link(&did) }).await;
                        if let Err(e) = r {
                            log::warn!("add-on: the desktop shortcut was not made: {e}");
                        }
                        cx.update(|cx| cx.refresh_windows());
                    })
                    .detach();
                }));
            }
            let _ = (h, can_open);
            let rid = id.clone();
            row.child(action(SharedString::from(format!("addon-remove-{id}")), p, t!("Kaldır"), false, move |_, cx| remove(rid.clone(), cx))).into_any_element()
        }
        (None, None) if available => {
            let i = info.clone();
            h_flex().child(action(SharedString::from(format!("addon-install-{id}")), p, t!("Kur"), true, move |_, cx| install(i.clone(), false, cx))).into_any_element()
        }
        (None, None) => div().text_xs().text_color(p.text_secondary).child(t!("Bu işlemci için henüz bir sürümü yok.")).into_any_element(),
    };


    let part = |title: &str| div().pt_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.to_string());
    let mut body = v_flex().w_full().gap_2().px_4().pb_4().pt_3().border_t_1().border_color(p.border);
    if let Some(text) = details(info) {
        body = body.child(div().max_w(px(720.)).text_sm().text_color(p.text_secondary).child(text));
    }
    if let Some(text) = usage(info) {
        body = body.child(part(t!("Nasıl kullanılır"))).child(div().max_w(px(720.)).text_sm().text_color(p.text_secondary).child(text));
    }
    // its pictures, in a strip that scrolls sideways; one that could not be read is left out, one still coming holds its place
    let shots: Vec<AnyElement> = info
        .screenshots
        .iter()
        .filter(|u| u.starts_with("https://"))
        .enumerate()
        .filter_map(|(n, url)| {
            let known = state(cx).shots.contains_key(url);
            let frame = div().flex_shrink_0().h(px(SHOT_H)).rounded(crate::theme::RADIUS_SM).border_1().border_color(p.border).overflow_hidden();
            match shot(url, cx) {
                Some((picture, ratio)) => {
                    let url = url.clone();
                    Some(
                        rf_ui::a11y::link(frame.id(SharedString::from(format!("addon-shot-{id}-{n}"))), url.clone())
                            .w(px(SHOT_H * ratio))
                            .cursor_pointer()
                            .child(img(picture).size_full())
                            .on_click(move |_, _, _| open_url(url.clone()))
                            .into_any_element(),
                    )
                }
                None if known => None,
                None => Some(frame.w(px(SHOT_H * 16. / 9.)).bg(p.pressed).into_any_element()),
            }
        })
        .collect();
    if !shots.is_empty() {
        let st = state(cx);
        if st.shot_strip.of != info.id {
            st.shot_strip = ShotStrip { of: info.id.clone(), ..Default::default() };
        }
        let strip = st.shot_strip.clone();
        body = body
            .child(part(t!("Ekran görüntüleri")))
            .child(
                h_flex()
                    .id(SharedString::from(format!("addon-shots-{id}")))
                    .w_full()
                    .gap_2()
                    .pb_1()
                    .overflow_x_scroll()
                    .track_scroll(&strip.scroll)
                    // (the strip has scrolled by the time this is called; the page behind it scrolled along)
                    .on_scroll(move |_, _, cx| {
                        if strip.moved(strip.scroll.offset().x) {
                            cx.stop_propagation();
                        }
                    })
                    .children(shots),
            );
    }
    // an add-on someone else makes: said plainly before it is installed (the list pins its file, but what is in it is its maker's)
    if info.maker() == addons::Maker::Community {
        body = body.child(
            // (`min_w_0`: without it the text's own width is the row's least width, and the line ran out of the card instead of
            // wrapping; the user's screenshot, 2026-12-21)
            h_flex()
                .w_full()
                .gap_2()
                .items_start()
                .text_xs()
                .text_color(p.text_secondary)
                .child(Icon::new(L::ShieldAlert).size(px(13.)).text_color(p.text_tertiary))
                .child(div().flex_1().min_w_0().child(t!("Bu eklentiyi rustyfiles değil, yazarı yapıyor. İndirilen dosya listedeki sürümle karşılaştırılır; ama eklenti her program gibi sizin yetkilerinizle çalışır. Yalnızca yazarına güveniyorsanız kurun."))),
        );
    }
    body = body.child(meta).child(div().pt_1().child(footer));
    frame.child(body).into_any_element()
}

// ---------------------------------------------------------------- themes

/// One theme's card: its colours as a strip, its words, and the button for where it stands (Install, Apply, Remove).
fn theme_card(info: &ThemeInfo, p: &Palette, cx: &mut App) -> AnyElement {
    let key = theme_key(&info.id);
    let have = state(cx).theme_installed.contains(&info.id);
    let applied = have && cx.global::<crate::settings::Settings>().theme_folder == info.id;
    let busy = state(cx).busy.contains_key(&key);
    let error = state(cx).errors.get(&key).cloned();

    let colors: Vec<gpui::Hsla> = info.colors.iter().filter_map(|c| crate::themes::parse_hex(c)).collect();
    let strip = h_flex()
        .w_full()
        .h(px(52.))
        .rounded(crate::theme::RADIUS_SM)
        .border_1()
        .border_color(p.border)
        .overflow_hidden()
        .children(colors.into_iter().enumerate().map(|(n, c)| {
            // (the first colour is the theme's ground, so it gets the most of the strip)
            if n == 0 { div().h_full().flex_shrink_0().w(relative(0.5)).bg(c) } else { div().h_full().flex_1().bg(c) }
        }));

    let strip = match info.preview.as_deref().filter(|s| s.starts_with("thumbnail:")).and_then(|s| shot(s, cx)) {
        Some((picture, _)) => img(picture).w_full().h(px(106.)).object_fit(ObjectFit::Cover).rounded(crate::theme::RADIUS_SM).into_any_element(),
        None => strip.into_any_element(),
    };
    let mut pills = h_flex().gap_1p5().flex_wrap().items_center().child(maker_badge(p, info.maker(), short_author(info.author.as_deref()).as_deref()));
    if applied {
        pills = pills.child(pill(p, Some(L::Check), t!("Uygulanıyor"), true));
    } else if have {
        pills = pills.child(pill(p, Some(L::CircleCheck), t!("Kurulu"), false));
    }

    let id = info.id.clone();
    let footer: AnyElement = if busy {
        div().text_sm().text_color(p.text_secondary).child(t!("Hazırlanıyor…")).into_any_element()
    } else if have {
        let (apply_id, remove_id) = (id.clone(), id.clone());
        let mut row = h_flex().gap_2().flex_wrap().items_center();
        if !applied {
            row = row.child(action(SharedString::from(format!("theme-apply-{id}")), p, t!("Uygula"), true, move |_, cx| {
                let n = apply_id.clone();
                crate::theme_bundle::select(n, cx)
            }));
        }
        row.child(action(SharedString::from(format!("theme-remove-{id}")), p, t!("Kaldır"), false, move |_, cx| remove_theme(remove_id.clone(), cx))).into_any_element()
    } else {
        let i = info.clone();
        h_flex().child(action(SharedString::from(format!("theme-install-{id}")), p, t!("Kur"), true, move |_, cx| install_theme(i.clone(), cx))).into_any_element()
    };

    tile(p)
        .child(strip)
        .child(
            v_flex()
                .gap_1()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(info.name.clone()))
                .child(pills),
        )
        .child(div().flex_1().text_xs().text_color(p.text_secondary).child(info.description_for(crate::i18n::active().code(), t!("{author} tarafından yapılan Zed teması"))))
        .child(div().text_xs().text_color(p.text_tertiary).child(format!("v{}", info.version)))
        .children(error.map(|e| div().text_xs().text_color(p.danger).child(e)))
        .child(footer)
        .into_any_element()
}

/// A long author line ("A, B, C") would push the card's badge past its edge: at most 26 characters, with "…".
fn short_author(a: Option<&str>) -> Option<String> {
    let a = a?.trim();
    Some(if a.chars().count() > 26 { format!("{}…", a.chars().take(25).collect::<String>().trim_end()) } else { a.to_string() })
}

/// The key of a theme in the page's state (what is busy, what went wrong); an add-on's id never has a colon.
fn theme_key(id: &str) -> String {
    format!("theme:{id}")
}

fn load_themes(cx: &mut App) {
    let st = state(cx);
    if st.themes_loading {
        return;
    }
    st.themes_loading = true;
    cx.spawn(async move |cx| {
        // (which of them are installed is read here too: it is a look in the themes folder for each, not for the interface thread)
        let got = cx
            .background_spawn(async {
                themes_market::fetch_list().map(|l| {
                    let root = crate::themes::dir();
                    let have: std::collections::HashSet<String> =
                        l.themes.iter().filter(|t| root.as_deref().is_some_and(|r| themes_market::installed_in(r, &t.id))).map(|t| t.id.clone()).collect();
                    (l, have)
                })
            })
            .await;
        cx.update(|cx| {
            let (got, have) = match got {
                Ok((l, have)) => (Ok(std::rc::Rc::new(l)), have),
                Err(e) => (Err(e), Default::default()),
            };
            let st = cx.global_mut::<State>();
            st.themes_loading = false;
            st.theme_hay = match &got {
                Ok(l) => l.themes.iter().map(theme_hay).collect(),
                Err(_) => Vec::new(),
            };
            st.themes = Some(got);
            st.theme_installed = have;
            start_theme_order(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Brings a theme into the themes folder, off the interface thread. It is not applied: that is the next click.
fn install_theme(info: ThemeInfo, cx: &mut App) {
    let key = theme_key(&info.id);
    let st = state(cx);
    st.errors.remove(&key);
    st.busy.insert(key.clone(), Busy { done: Arc::new(AtomicU64::new(0)), total: 0, cancel: Arc::new(AtomicBool::new(false)) });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let id = info.id.clone();
        let got = cx
            .background_spawn(async move {
                let root = crate::themes::dir().ok_or("no folder for themes")?;
                themes_market::install_in(&root, &info, &|| false)
            })
            .await;
        cx.update(|cx| {
            // (a theme that is the one in use is read again: its colours or type may have changed)
            if got.is_ok() && cx.global::<crate::settings::Settings>().theme_folder == id {
                crate::themes::set("");
                crate::themes::set(&id);
                cx.global::<crate::settings::Settings>().apply_text_size();
                crate::settings::apply_window_theme(cx);
            }
            let st = cx.global_mut::<State>();
            st.busy.remove(&key);
            match got {
                Ok(_) => {
                    st.theme_installed.insert(id);
                }
                Err(e) => {
                    st.errors.insert(key, e);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Removes a theme's folder; when it is the theme in use, the built-in look comes back first.
fn remove_theme(id: String, cx: &mut App) {
    if cx.global::<crate::settings::Settings>().theme_folder == id {
        crate::settings::update(cx, |s| crate::theme_bundle::switch(s, String::new(), None));
    }
    let key = theme_key(&id);
    let gone = id.clone();
    let task = cx.background_spawn(async move {
        let root = crate::themes::dir().ok_or("no folder for themes")?;
        themes_market::remove_in(&root, &id)
    });
    cx.spawn(async move |cx| {
        let got = task.await;
        let _ = cx.update(|cx| {
            let st = state(cx);
            match got {
                Ok(()) => {
                    st.errors.remove(&key);
                    st.theme_installed.remove(&gone);
                }
                Err(e) => {
                    st.errors.insert(key, e);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The search box and the Dark / Light / All choice over the store's themes.
fn theme_toolbar(p: &Palette, search: Option<&Entity<InputState>>, filter: ThemeFilter) -> AnyElement {
    let chip = |id: &'static str, label: &str, me: ThemeFilter| {
        chip(p, id, label, filter == me).on_click(move |_, _, cx| {
            let st = state(cx);
            st.theme_filter = me;
            st.theme_shown = THEMES_AT_FIRST;
            start_theme_order(cx);
            cx.refresh_windows();
        })
    };
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_3()
        .items_center()
        .children(search.map(|e| {
            crate::text_menu::search(e, p).w(px(280.)).max_w_full()
        }))
        .child(
            h_flex()
                .gap_1p5()
                .child(chip("themes-all", t!("Tümü"), ThemeFilter::All))
                .child(chip("themes-dark", t!("Koyu"), ThemeFilter::Dark))
                .child(chip("themes-light", t!("Aydınlık"), ThemeFilter::Light)),
        )
        .into_any_element()
}

/// The Themes part of the page.
fn themes_section(p: &Palette, cols: usize, cx: &mut App) -> Vec<AnyElement> {
    if state(cx).themes.is_none() {
        load_themes(cx);
    }
    let list = state(cx).themes.clone();
    let mut out = Vec::new();
    match list {
        None => {
            out.push(heading(p, t!("Temalar"), None));
            out.push(notice(p, L::LoaderCircle, t!("Tema listesi okunuyor…"), None, None));
        }
        Some(Err(e)) => {
            out.push(heading(p, t!("Temalar"), None));
            out.push(notice(
                p,
                L::CircleAlert,
                t!("Tema listesi okunamadı"),
                Some(&e),
                Some(action("themes-retry", p, t!("Yeniden dene"), true, |_, cx| {
                    state(cx).themes = None;
                    load_themes(cx);
                })),
            ));
        }
        Some(Ok(list)) => {
            let total = list.themes.len();
            let search = state(cx).theme_search.clone();
            let query = search.as_ref().map(|e| e.read(cx).value().trim().to_string()).unwrap_or_default();
            let (filter, shown, restarted) = {
                let st = state(cx);
                // (a new search starts at the first cards again)
                let restarted = query != st.theme_query;
                if restarted {
                    st.theme_query = query.clone();
                    st.theme_shown = THEMES_AT_FIRST;
                }
                (st.theme_filter, st.theme_shown.max(THEMES_AT_FIRST), restarted)
            };
            if restarted {
                start_theme_order(cx);
            }
            let hits = matching_themes(&list.themes, &state(cx).theme_hay, &query, filter);
            let hits = {
                let (installed, applied) = &state(cx).theme_first;
                installed_first(&list.themes, hits, installed, applied)
            };
            let note = match total {
                0 => None,
                n if hits.len() == n => Some(n.to_string()),
                n => Some(format!("{} / {n}", hits.len())),
            };
            out.push(heading(p, t!("Temalar"), note));
            if list.themes.is_empty() {
                out.push(notice(p, L::Palette, t!("Şu an kurulabilecek bir tema yok."), Some(t!("Kendi temanızı Ayarlar › Görünüm › Tema klasörü'nden de kullanabilirsiniz.")), None));
            } else {
                out.push(theme_toolbar(p, search.as_ref(), filter));
                if hits.is_empty() {
                    out.push(notice(p, L::SearchX, t!("Eşleşen tema yok"), Some(t!("Başka bir ad ya da yapımcı yazın, ya da süzgeci Tümü yapın.")), None));
                } else {
                    let cards: Vec<AnyElement> = hits.iter().take(shown).map(|&i| theme_card(&list.themes[i], p, cx)).collect();
                    out.push(grid(cards, cols));
                    if hits.len() > shown {
                        let more = hits.len() - shown;
                        out.push(
                            h_flex()
                                .w_full()
                                .justify_center()
                                .items_center()
                                .gap_3()
                                .pt_1()
                                .child(action("themes-more", p, t!("Daha fazla göster"), false, |_, cx| {
                                    let st = state(cx);
                                    st.theme_shown = st.theme_shown.max(THEMES_AT_FIRST) + THEMES_AT_FIRST;
                                    cx.refresh_windows();
                                }))
                                .child(div().text_xs().text_color(p.text_secondary).child(format!("{shown} / {}", shown + more)))
                                .into_any_element(),
                        );
                    }
                }
            }
        }
    }
    out
}

/// The store's own setting. It is made before the list is read, and while the search reads the pages: it was drawn only once the
/// list had come from the web, so it was missing while the list loaded or could not be read, and the search never found it
/// (settings redesign 1.10).
fn auto_update_card(p: &Palette, cx: &mut App) -> AnyElement {
    let auto = cx.global::<crate::settings::Settings>().addons_auto_update;
    card(
        p,
        L::RefreshCw,
        t!("Eklentileri kendiliğinden güncelle"),
        Some(t!("Yeni sürüm çıkınca kendiliğinden kurulur; hyperdownload bir şey indiriyorsa indirme bitene kadar bekler. Kapalıyken yeni sürüm durum çubuğunda haber verilir.")),
        crate::settings_view::switch("addons-auto-update", p, auto, move |_, cx| crate::settings::update(cx, |s| s.addons_auto_update = !auto)),
    )
}

/// Whether the windowed add-ons are in the Start menu. Turning it brings the shortcuts there in line at once, in the background.
fn start_menu_card(p: &Palette, cx: &mut App) -> AnyElement {
    let on = cx.global::<crate::settings::Settings>().addons_in_start;
    card(
        p,
        L::Menu,
        t!("Eklentiler Başlat menüsünde"),
        Some(t!("Kendi penceresi olan eklentilerin Başlat menüsünde bir kısayolu olur ve güncellemeden sonra yeni sürümü açar. Kapatınca rustyfiles'ın oraya koyduğu kısayollar kaldırılır; kendi yaptıkların kalır.")),
        crate::settings_view::switch("addons-in-start", p, on, move |_, cx| {
            crate::settings::update(cx, |s| s.addons_in_start = !on);
            cx.background_spawn(async move { addons::sync_start_entries_with(!on) }).detach();
        }),
    )
}

/// The store and, after it, each installed add-on's settings, each marked as its own page (design 1.10, M23).
pub fn page(p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    let collecting = crate::settings_view::collecting();
    // Settings' search reads every page: the installed add-ons' settings are found by name, the list from the web or not
    let mut out = if collecting { vec![auto_update_card(p, cx), start_menu_card(p, cx)] } else { store(p, cx) };
    let manifest = state(cx).manifest.clone().and_then(Result::ok);
    for (id, sub) in PAGES {
        if !has_page(sub) {
            continue;
        }
        crate::settings_view::part_at(out.len(), sub);
        let info = manifest.as_ref().and_then(|m| m.addons.iter().find(|i| i.id == id).cloned());
        out.extend(addon_settings(id, info.as_ref(), p, cx));
    }
    out
}

/// The add-on store: what add-ons are, the list read from the web, each add-on a row, and the themes.
fn store(p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    if state(cx).manifest.is_none() {
        load(cx);
    }
    let mut out: Vec<AnyElement> = vec![
        v_flex()
            .pb_1()
            // (the page's title, "Eklenti mağazası", is the Settings shell's own)
            .child(div().max_w(px(640.)).text_sm().text_color(p.text_secondary).child(t!("Eklentiler rustyfiles'a ayrı programlar olarak eklenir: yalnızca siz kurunca indirilir, rustyfiles'ın listesindeki parmak iziyle (SHA-256) denetlenir ve istediğiniz zaman kaldırılır.")))
            .into_any_element(),
        auto_update_card(p, cx),
        start_menu_card(p, cx),
    ];
    let st = state(cx);
    let manifest = match &st.manifest {
        None => {
            out.push(notice(p, L::LoaderCircle, t!("Eklenti listesi okunuyor…"), None, None));
            return out;
        }
        Some(Err(e)) => {
            let e = e.clone();
            out.push(notice(
                p,
                L::CircleAlert,
                t!("Eklenti listesi okunamadı"),
                Some(&e),
                Some(action("addons-retry", p, t!("Yeniden dene"), true, |_, cx| {
                    state(cx).manifest = None;
                    load(cx);
                })),
            ));
            return out;
        }
        Some(Ok(m)) => m.clone(),
    };
    // the list read now, and every waiting update at once (the user, 2026-12-18)
    let (refreshing, refresh_error) = {
        let st = state(cx);
        (st.refreshing, st.refresh_error.clone())
    };
    let waiting = updates_in(&manifest, |id| installed_on_page(id, cx));
    let mut buttons = h_flex().gap_2().items_center();
    if !waiting.is_empty() {
        let all = waiting.clone();
        buttons = buttons.child(action("addons-update-all", p, format!("{} ({})", t!("Tümünü güncelle"), waiting.len()), true, move |_, cx| {
            for info in all.clone() {
                install(info, true, cx);
            }
        }));
    }
    buttons = buttons.child(action("addons-refresh", p, if refreshing { t!("Okunuyor…") } else { t!("Yenile") }, false, |_, cx| refresh_list(cx)));
    out.push(card(
        p,
        L::Package,
        t!("Eklenti listesi"),
        Some(t!("Liste açılıştan yarım dakika sonra, sonra altı saatte bir kendiliğinden okunur. Yenile onu şimdi okur: yeni eklentiler ve kurulu eklentilerin yeni sürümleri hemen görünür.")),
        buttons.into_any_element(),
    ));
    if let Some(e) = refresh_error {
        out.push(notice(p, L::CircleAlert, t!("Eklenti listesi okunamadı"), Some(&e), None));
    }
    out.push(heading(p, t!("Eklentiler"), (!manifest.addons.is_empty()).then(|| manifest.addons.len().to_string())));
    if manifest.addons.is_empty() {
        out.push(notice(p, L::Package, t!("Şu an kurulabilecek bir eklenti yok."), Some(t!("Yeni eklentiler çıkınca burada görünür.")), None));
    }
    // the search over them (the user, 2026-12-18: "there are not many now, there will be"): the same box as the themes' below
    let search = state(cx).addon_search.clone();
    let query = search.as_ref().map(|e| e.read(cx).value().trim().to_string()).unwrap_or_default();
    if !manifest.addons.is_empty() {
        let sort = state(cx).addon_sort;
        let order = |id: &'static str, label: &str, me: AddonSort| {
            chip(p, id, label, sort == me).on_click(move |_, _, cx| {
                state(cx).addon_sort = me;
                cx.refresh_windows();
            })
        };
        out.push(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_3()
                .items_center()
                .children(search.as_ref().map(|e| {
                    crate::text_menu::search(e, p).w(px(280.)).max_w_full()
                }))
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(order("addons-sort-list", t!("Varsayılan"), AddonSort::List))
                        .child(order("addons-sort-downloads", t!("En çok indirilen"), AddonSort::Downloads))
                        .child(order("addons-sort-stars", t!("En çok yıldız"), AddonSort::Stars))
                        .child(order("addons-sort-name", t!("Ada göre"), AddonSort::Name)),
                )
                .into_any_element(),
        );
    }
    load_stats(&manifest.addons, cx);
    let (sort, stats) = {
        let st = state(cx);
        (st.addon_sort, st.stats.clone())
    };
    let shown = sorted_addons(&manifest.addons, matching_addons(&manifest.addons, &query, addon_words), sort, &stats);
    // (other words or another order: the list starts over)
    let asked = (query, sort);
    if state(cx).addon_first_for != asked {
        state(cx).addon_first_for = asked;
        start_addon_order(cx);
    }
    let shown = addons_installed_first(&manifest.addons, shown, &state(cx).addon_first);
    if shown.is_empty() && !manifest.addons.is_empty() {
        out.push(notice(p, L::SearchX, t!("Eşleşen eklenti yok"), Some(t!("Başka bir ad ya da başka bir sözcük yazın.")), None));
    }
    // a list: each add-on one row, opened in place for the rest of it (`addon_row`)
    let rows: Vec<AnyElement> = shown.iter().map(|&i| addon_row(&manifest.addons[i], p, cx)).collect();
    if !rows.is_empty() {
        out.push(v_flex().w_full().gap_2().children(rows).into_any_element());
    }
    let cols = columns(cx);
    out.extend(themes_section(p, cols, cx));
    out
}

#[cfg(test)]
mod tests {
    use super::{ThemeFilter, ThemeInfo, decode_logo, downloading, has_settings, installed_first, matching_addons, matching_themes};
    use serde_json::json;

    #[test]
    fn add_ons_sort_by_downloads_stars_and_name_and_keep_the_lists_order_otherwise() {
        use super::AddonSort::*;
        use crate::addons::Stats;
        let list: crate::addons::Manifest = serde_json::from_value(json!({"addons": [
            {"id": "hd", "name": "hyperdownload", "version": "1", "license": "MIT", "source": ""},
            {"id": "ht", "name": "hypertask", "version": "1", "license": "MIT", "source": ""},
            {"id": "new", "name": "Brand new", "version": "1", "license": "MIT", "source": ""},
            {"id": "bt", "name": "Battray", "version": "1", "license": "MIT", "source": ""},
        ]}))
        .unwrap();
        let stats: std::collections::HashMap<String, Stats> = [("hd", (77, 32_115)), ("ht", (90, 23_884)), ("bt", (27, 9_620))]
            .into_iter()
            .map(|(id, (stars, downloads))| (id.to_string(), Stats { stars, downloads }))
            .collect();
        let ids = |sort, shown: Vec<usize>| super::sorted_addons(&list.addons, shown, sort, &stats).into_iter().map(|i| list.addons[i].id.as_str()).collect::<Vec<_>>();
        let all = || vec![0, 1, 2, 3];
        assert_eq!(ids(List, all()), ["hd", "ht", "new", "bt"]);
        assert_eq!(ids(Downloads, all()), ["hd", "ht", "bt", "new"], "the one with no numbers yet comes last");
        assert_eq!(ids(Stars, all()), ["ht", "hd", "bt", "new"]);
        assert_eq!(ids(Name, all()), ["bt", "new", "hd", "ht"], "capitals do not decide the order");
        assert_eq!(ids(Downloads, vec![3, 1]), ["ht", "bt"], "only what the search left");
        assert_eq!(ids(Stars, all()), ids(Stars, all()));
        let none = std::collections::HashMap::new();
        assert_eq!(super::sorted_addons(&list.addons, all(), Downloads, &none), all(), "before any number has come: the list's order");
    }

    #[test]
    fn installed_add_ons_come_first_and_each_part_keeps_the_chosen_order() {
        let list: crate::addons::Manifest = serde_json::from_value(json!({"addons": [
            {"id": "a", "name": "Delta", "version": "1", "license": "MIT", "source": ""},
            {"id": "b", "name": "Charlie", "version": "1", "license": "MIT", "source": ""},
            {"id": "c", "name": "Bravo", "version": "1", "license": "MIT", "source": ""},
            {"id": "d", "name": "Alfa", "version": "1", "license": "MIT", "source": ""},
        ]}))
        .unwrap();
        let first = |shown: Vec<usize>, ids: &[&str]| super::addons_installed_first(&list.addons, shown, &ids.iter().map(|s| s.to_string()).collect());
        assert_eq!(first(vec![0, 1, 2, 3], &[]), [0, 1, 2, 3], "nothing installed: the list's order");
        assert_eq!(first(vec![0, 1, 2, 3], &["d", "b"]), [1, 3, 0, 2]);
        let by_name = super::sorted_addons(&list.addons, vec![0, 1, 2, 3], super::AddonSort::Name, &Default::default());
        assert_eq!(first(by_name, &["a", "c"]), [2, 0, 3, 1], "by name among the installed ones and among the rest");
        assert_eq!(first(vec![0, 3], &["b", "d"]), [3, 0], "only what the search left");
        assert_eq!(first(vec![0, 1], &["gone"]), [0, 1], "an installed add-on that left the list changes nothing");
    }

    #[test]
    fn a_count_is_short_on_the_row_with_the_language_s_decimal_mark() {
        let short = |n| super::short_count(n, '.');
        assert_eq!([short(0), short(830), short(999)], ["0", "830", "999"]);
        assert_eq!([short(1_000), short(9_620), short(13_066), short(32_115)], ["1K", "9.6K", "13K", "32K"]);
        assert_eq!([short(999_499), short(999_500), short(1_234_567), short(25_000_000)], ["999K", "1M", "1.2M", "25M"]);
        assert_eq!([super::short_count(9_620, ','), super::short_count(1_000, ','), super::short_count(1_234_567, ',')], ["9,6K", "1K", "1,2M"]);
    }

    #[test]
    fn a_logo_is_read_from_an_svg_and_a_broken_file_keeps_the_symbol() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;
        assert!(decode_logo(svg, "https://x/icon.svg").is_some());
        assert!(decode_logo(b"not a picture", "https://x/icon.png").is_none(), "a broken download falls back to the symbol");
    }

    #[test]
    fn hyperdrive_has_a_pinned_windows_package_for_each_processor() {
        let list: crate::addons::Manifest = serde_json::from_slice(&std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../addons.json")).unwrap()).unwrap();
        let info = list.addons.iter().find(|i| i.id == "hyperdrive").unwrap();
        assert_eq!(info.name, "hyperdrive");
        assert_eq!(info.license, "MIT");
        // (rustyfiles' own add-on: rclone is the program it downloads and runs)
        assert_eq!(info.maker(), crate::addons::Maker::Rustyfiles);
        assert!(info.file().is_some());
        // (rclone.org's own zip: 1.3.4-beta.2 reads this list too and knows only that layout, see addons::package_layout)
        for (arch, cpu) in [("x64", "amd64"), ("arm64", "arm64")] {
            let file = &info.files[arch];
            let v = &info.version;
            assert_eq!(file.url, format!("https://downloads.rclone.org/v{v}/rclone-v{v}-windows-{cpu}.zip"));
            assert!(file.size > 0);
            assert!(file.sha256.len() == 64 && file.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert_ne!(info.files["x64"].sha256, info.files["arm64"].sha256);
        let mut have = crate::addons::Installed { version: "0.0.1".into(), exe: "rclone.exe".into(), name: None };
        assert!(super::newer_than_installed(info, Some(&have)));
        have.version = info.version.clone();
        assert!(!super::newer_than_installed(info, Some(&have)));
        assert!(!super::newer_than_installed(info, None), "an update cannot reinstall a removed helper");
    }

    #[test]
    fn every_listed_add_on_names_a_logo_and_the_ones_with_settings_have_the_button() {
        let list: crate::addons::Manifest = serde_json::from_slice(&std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../addons.json")).unwrap()).unwrap();
        for a in &list.addons {
            assert!(a.icon.as_deref().is_some_and(|u| u.starts_with("https://")), "{} has no logo", a.id);
        }
        assert!(has_settings("hyperdownload") && has_settings("hypertask") && has_settings("inalterm") && !has_settings("battray"));
        assert_eq!(has_settings("hyperdrive"), cfg!(windows));
        // inalterm becomes the terminal when it is installed, unless a terminal was chosen by hand; no other add-on touches it
        assert_eq!(super::terminal_after_install("inalterm", ""), Some("inalterm".to_string()));
        assert_eq!(super::terminal_after_install("inalterm", "  "), Some("inalterm".to_string()));
        assert_eq!(super::terminal_after_install("inalterm", r"C:\tools\wezterm.exe"), None);
        assert_eq!(super::terminal_after_install("hypertask", ""), None);
    }

    #[test]
    fn every_listed_add_on_locale_has_a_known_code_and_non_empty_texts() {
        let list: crate::addons::Manifest = serde_json::from_slice(&std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../addons.json")).unwrap()).unwrap();
        let known: std::collections::HashSet<&'static str> = crate::i18n::Lang::all().into_iter().map(|l| l.code()).collect();
        for a in &list.addons {
            for (code, loc) in &a.locales {
                assert!(known.contains(code.as_str()), "{} has unknown locale code {:?}", a.id, code);
                let fields = [("summary", &loc.summary), ("description", &loc.description), ("usage", &loc.usage)];
                assert!(fields.iter().any(|(_, v)| v.is_some()), "{} locale {:?} has no fields", a.id, code);
                for (field, val) in fields {
                    if let Some(text) = val {
                        assert!(!text.trim().is_empty(), "{} locale {:?} has empty {}", a.id, code, field);
                    }
                }
            }
        }
    }

    #[test]
    fn the_add_on_search_finds_translated_and_english_texts() {
        let list: crate::addons::Manifest = serde_json::from_str(
            r#"{"addons":[{"id":"demo","name":"Demo","version":"1.0.0","license":"MIT","source":"",
            "summary":"Screen snips with arrows","description":"Records short GIF clips","usage":"Press Copy",
            "locales":{"zh-Hans":{"summary":"带箭头的屏幕截图","description":"录制简短 GIF 动图","usage":"点击复制"}}}]}"#,
        )
        .unwrap();
        let words = |a: &crate::addons::AddonInfo| super::addon_words_for(a, "zh-Hans");
        assert_eq!(matching_addons(&list.addons, "屏幕截图", words), vec![0]);
        assert_eq!(matching_addons(&list.addons, "动图", words), vec![0]);
        assert_eq!(matching_addons(&list.addons, "点击复制", words), vec![0]);
        assert_eq!(matching_addons(&list.addons, "arrows GIF", words), vec![0]);
        assert!(matching_addons(&list.addons, "不存在的词", words).is_empty());
    }

    #[test]
    fn the_store_search_finds_words_typed_without_accents_or_with_a_straight_apostrophe() {
        let list: crate::addons::Manifest = serde_json::from_str(
            r#"{"addons":[{"id":"demo","name":"Demo","version":"1.0.0","license":"MIT","source":"",
            "locales":{"fr-FR":{"summary":"Capture d’écran, contrôle d’un côté où l’œil se pose"}}}]}"#,
        )
        .unwrap();
        let words = |a: &crate::addons::AddonInfo| super::addon_words_for(a, "fr-FR");
        for typed in ["écran", "ÉCRAN", "ecran", "d’écran", "d'ecran", "controle", "cote ou", "oeil", "œil"] {
            assert_eq!(matching_addons(&list.addons, typed, words), vec![0], "{typed:?} should find it");
        }
        assert!(matching_addons(&list.addons, "ecrin", words).is_empty());
        let themes = [theme("Éclipse d’été", "Chloé", None)];
        let hay: Vec<String> = themes.iter().map(super::theme_hay).collect();
        for typed in ["eclipse d'ete", "chloe", "Éclipse"] {
            assert_eq!(matching_themes(&themes, &hay, typed, ThemeFilter::All), vec![0], "{typed:?} should find the theme");
        }
    }

    fn theme(name: &str, author: &str, appearance: Option<&str>) -> ThemeInfo {
        serde_json::from_value(json!({"id": name, "name": name, "author": author, "version": "1", "appearance": appearance,
                                       "file": {"url": "u", "sha256": "s"}}))
        .unwrap()
    }

    /// The store's search looks in name and author (every word, any case), the filter in the appearance; a theme that states none
    /// shows under both.
    #[test]
    fn the_theme_search_and_filter_pick_the_right_cards() {
        let list = vec![theme("Nord Ice", "Ann Lee", Some("dark")), theme("Paper", "Bo", Some("light")), theme("Plain", "Cy", None)];
        let hay: Vec<String> = list.iter().map(|t| rf_core::entry::fold_case(&format!("{} {}", t.name, t.author.as_deref().unwrap_or("")))).collect();
        assert_eq!(matching_themes(&list, &hay, "", ThemeFilter::All), vec![0, 1, 2]);
        assert_eq!(matching_themes(&list, &hay, "", ThemeFilter::Dark), vec![0, 2]);
        assert_eq!(matching_themes(&list, &hay, "", ThemeFilter::Light), vec![1, 2]);
        assert_eq!(matching_themes(&list, &hay, "NORD lee", ThemeFilter::All), vec![0]);
        assert!(matching_themes(&list, &hay, "nord", ThemeFilter::Light).is_empty());
    }

    /// The applied theme comes first, then the other installed ones, then the rest, each part in the list's order; a search or a
    /// filter keeps that order among its matches, and a theme in use that is not installed (a folder of one's own) is not lifted.
    #[test]
    fn installed_themes_come_first_and_the_applied_one_before_them() {
        let list: Vec<ThemeInfo> = ["a", "b", "c", "d", "e", "f"].iter().map(|n| theme(n, "x", None)).collect();
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<std::collections::HashSet<String>>();
        let all: Vec<usize> = (0..list.len()).collect();
        assert_eq!(installed_first(&list, all.clone(), &set(&[]), ""), [0, 1, 2, 3, 4, 5], "nothing installed: the list's order");
        assert_eq!(installed_first(&list, all.clone(), &set(&["e", "b"]), ""), [1, 4, 0, 2, 3, 5]);
        assert_eq!(installed_first(&list, all.clone(), &set(&["e", "b"]), "e"), [4, 1, 0, 2, 3, 5]);
        assert_eq!(installed_first(&list, all.clone(), &set(&["e"]), "mine"), [4, 0, 1, 2, 3, 5]);
        assert_eq!(installed_first(&list, all, &set(&["b"]), "c"), [1, 0, 2, 3, 4, 5], "applied but not installed stays in place");
        assert_eq!(installed_first(&list, vec![0, 2, 5], &set(&["f", "b"]), "f"), [5, 0, 2], "among a search's matches");
    }

    /// The add-ons' search: every typed word has to be in what the page says about the add-on, in any case; nothing typed shows all.
    #[test]
    fn the_add_on_search_finds_by_name_maker_and_what_it_does() {
        let list: crate::addons::Manifest = serde_json::from_slice(&std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../addons.json")).unwrap()).unwrap();
        let words = |a: &crate::addons::AddonInfo| format!("{} {} {} {}", a.name, a.id, a.author.as_deref().unwrap_or(""), a.summary.as_deref().unwrap_or(""));
        let ids = |q: &str| matching_addons(&list.addons, q, words).into_iter().map(|i| list.addons[i].id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("").len(), list.addons.len());
        assert_eq!(ids("   ").len(), list.addons.len());
        assert_eq!(ids("HYPERTASK"), ["hypertask"]);
        assert_eq!(ids("rclone"), ["hyperdrive"]);
        assert_eq!(ids("Dropbox"), ["hyperdrive"]);
        // (ours come first; a community add-on of such a name follows them)
        assert_eq!(ids("hyper")[..4], ["hyperdownload", "hyperdrive", "hypertask", "hypersnip"]);
        assert!(ids("hyper task download").is_empty(), "every word has to match");
        assert_eq!(ids("task hyper"), ["hypertask"], "in any order");
        assert!(ids("no such add-on anywhere").is_empty());
    }

    /// The list's pictures come from the disk while the kept copy is young enough; only a missing or an old one asks the web.
    #[test]
    fn a_turn_of_the_wheel_moves_the_screenshots_or_the_page_not_both() {
        let strip = super::ShotStrip::default();
        assert!(!strip.moved(gpui::px(0.)), "all pictures fit: the page scrolls");
        assert!(strip.moved(gpui::px(-60.)));
        assert!(strip.moved(gpui::px(-90.)), "the last bit up to the end");
        assert!(!strip.moved(gpui::px(-90.)), "at the end: the page scrolls");
        assert!(strip.moved(gpui::px(-30.)), "and back");
    }

    #[test]
    fn a_kept_picture_is_used_until_it_is_old() {
        use std::time::Duration;
        let week = Some(Duration::from_secs(7 * 24 * 3600));
        assert!(!super::kept_is_enough(None, week), "nothing kept: the web");
        assert!(super::kept_is_enough(Some(Duration::from_secs(60)), week));
        assert!(super::kept_is_enough(Some(Duration::from_secs(7 * 24 * 3600)), week));
        assert!(!super::kept_is_enough(Some(Duration::from_secs(8 * 24 * 3600)), week), "older than a week: asked again");
        assert!(super::kept_is_enough(Some(Duration::from_secs(400 * 24 * 3600)), None), "a screenshot's copy never ages");
    }

    /// An automatic update waits while something downloads, not while a finished torrent seeds.
    #[test]
    fn only_unfinished_downloads_hold_an_update() {
        assert!(!downloading(&[]));
        assert!(!downloading(&[json!({"totalLength": "100", "completedLength": "100"})]));
        assert!(downloading(&[json!({"totalLength": "100", "completedLength": "40"})]));
        // a magnet still looking for its metadata has no size yet
        assert!(downloading(&[json!({"totalLength": "0", "completedLength": "0"})]));
        assert!(downloading(&[json!({"totalLength": 100, "completedLength": 99})]));
    }

    /// Every add-on with settings has its page (design 1.10, M23), under Add-ons, at `addons/<its id>`; one without settings has
    /// none, and a page that is not installed is not in the list.
    #[test]
    fn every_addon_with_settings_has_a_page_of_its_own() {
        use crate::settings_nav::{Cat, arg_of, cat_of, on_this_system};
        for (id, sub) in super::PAGES {
            assert_eq!(super::page_of(id), has_settings(id).then_some(sub), "{id}");
            assert_eq!(super::id_of_page(sub), Some(id));
            assert_eq!(cat_of(sub), Cat::Addons, "{id}");
            assert_eq!(arg_of(sub), id, "its address is addons/{id}");
        }
        for id in ["hyperdownload", "hypertask", "inalterm", "hypersnip", "hyperdrive", "battray", "rustyeq"] {
            assert_eq!(has_settings(id), super::PAGES.iter().any(|x| x.0 == id) && (id != "hyperdrive" || cfg!(windows)), "{id}");
        }
        // (nothing is installed in a test: no add-on page is listed, and the store is)
        for (_, sub) in super::PAGES {
            assert!(!on_this_system(sub));
        }
        assert!(on_this_system(crate::settings_nav::Sub::Addons));
    }
}
