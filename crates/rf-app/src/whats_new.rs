//! THE "WHAT'S NEW" PAGE (`Location::WhatsNew`): after rustyfiles was updated, the first main window opens one tab that tells what the
//! new version brings, once, as Chrome's page after an update does. It is a page of our own (not the release notes, not a browser):
//! a hero with the version, then a card for each of a few highlights, drawn in the app's own look and entering calmly.
//!
//! THE CONTENT is written per release in `whats_new/<version>.toml` (title, subtitle, cards with an icon, a title, a text, and
//! optionally a Settings page the card links to), in English and Turkish, and compiled into the program (`FILES`). A release with no
//! file shows nothing. The page speaks Turkish when the interface is Turkish and English otherwise.
//!
//! WHEN IT SHOWS (`decide`, pure): `Settings::whats_new_seen` holds the last version the page was decided for. A copy whose version is
//! newer gets the page (if the switch is on and the version has a file) and records the version either way, so turning the switch
//! on later does not bring an old page back. A new install has nothing to compare with: it records its version and shows nothing; a
//! copy from before this page existed (empty record, but first started long ago) counts as updated. Versions skipped between the
//! recorded one and this one with a file of their own are listed under the newest page, smaller.
//!
//! WHY NOT VELOPACK'S "after update" HOOK ALONE: it only runs for an installed copy that was just updated by Velopack. A portable
//! copy, a copy replaced by hand and the Store edition update without it; the recorded version sees all of them.
//!
//! Only a main (file manager) window offers it (`offer`, from `open_main_window_handle`), once per process: the dock, the desktop,
//! the pickers and DirectLook are other windows or other processes and never come here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use serde::Deserialize;

use crate::settings_nav::{Place, Sub};
use crate::t;
use crate::theme::{self, Palette};

/// The bundled pages, one file per release. A new release's file is listed here (a test fails for a file in the folder that is not).
const FILES: &[&str] = &[include_str!("../whats_new/1.3.3.toml")];

const NOTES_URL: &str = "https://github.com/gelenmedya/rustyfiles/releases/tag/v";

/// A text in both languages.
#[derive(Debug, Deserialize)]
pub struct Text {
    pub en: String,
    pub tr: String,
}

impl Text {
    fn shown(&self, turkish: bool) -> &str {
        if turkish { &self.tr } else { &self.en }
    }
}

#[derive(Debug, Deserialize)]
pub struct Card {
    pub icon: String,
    pub title: Text,
    pub text: Text,
    /// A Settings page the card offers to open (see [`action_place`]).
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Release {
    pub version: String,
    pub title: Text,
    pub subtitle: Text,
    #[serde(rename = "card")]
    pub cards: Vec<Card>,
}

/// The bundled releases, newest first. A file that does not parse is logged and left out: a broken page must not stop the window.
pub fn releases() -> &'static [Release] {
    static ALL: OnceLock<Vec<Release>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<Release> = FILES
            .iter()
            .filter_map(|text| match toml::from_str::<Release>(text) {
                Ok(r) => Some(r),
                Err(e) => {
                    log::error!("what's new: a bundled page does not parse: {e}");
                    None
                }
            })
            .collect();
        all.sort_by_key(|r| std::cmp::Reverse(core_of(&r.version)));
        all
    })
}

/// A version's x.y.z (a pre-release or build part is dropped: a beta of 1.3.3 and 1.3.3 itself are one page, shown once).
pub type Core = (u32, u32, u32);

pub fn core_of(version: &str) -> Option<Core> {
    let core = version.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// What to do at the first main window of a start.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    /// The version to write to `whats_new_seen` (`None`: leave it).
    pub record: Option<String>,
    /// Open the page.
    pub show: bool,
    /// The recorded version before this one, when it is known: the versions after it that have a page are listed too.
    pub since: Option<Core>,
}

/// How long after the first start a copy still counts as a new install (the record is empty on a new install too, and on a copy that
/// is older than this page: only its first start tells them apart).
const NEW_INSTALL_MS: i64 = 10 * 60 * 1000;

/// Whether this copy started for the first time long ago, so an empty record means "updated from a version without this page".
pub fn is_existing_install(first_start_ms: i64, now_ms: i64) -> bool {
    first_start_ms > 0 && now_ms - first_start_ms > NEW_INSTALL_MS
}

/// Pure: the choice at the first main window of a start. `seen` is `Settings::whats_new_seen`, `current` the running version.
pub fn decide(seen: &str, current: &str, enabled: bool, existing_install: bool, releases: &[Release]) -> Decision {
    let nothing = Decision { record: None, show: false, since: None };
    let Some(now) = core_of(current) else { return nothing };
    let record = Some(format!("{}.{}.{}", now.0, now.1, now.2));
    let since = core_of(seen);
    let updated = match since {
        // same or older than the record (a downgrade): nothing to tell, and the record stays so the next update still counts
        Some(was) if was >= now => return nothing,
        Some(_) => true,
        None => existing_install,
    };
    if !updated {
        return Decision { record, show: false, since: None };
    }
    let has_page = releases.iter().any(|r| core_of(&r.version) == Some(now));
    Decision { record, show: enabled && has_page, since }
}

/// The pages to draw, the running version's first: then, newest first, the versions with a page between `since` and it.
pub fn pages<'a>(releases: &'a [Release], current: Core, since: Option<Core>) -> Vec<&'a Release> {
    let mut out: Vec<&Release> = releases.iter().filter(|r| core_of(&r.version) == Some(current)).collect();
    if let Some(was) = since {
        let mut between: Vec<&Release> = releases.iter().filter(|r| core_of(&r.version).is_some_and(|c| c > was && c < current)).collect();
        between.sort_by_key(|r| std::cmp::Reverse(core_of(&r.version)));
        out.extend(between);
    }
    out
}

/// The version this copy runs. A test copy (its own settings folder) may name another one in `RUSTYFILES_WHATS_NEW_VERSION`, so the page
/// can be tried without building another version.
fn running_version() -> String {
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some()
        && let Ok(v) = std::env::var("RUSTYFILES_WHATS_NEW_VERSION")
    {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// Whether the running version has a page (the About page lists a row that opens it again).
pub fn has_page_for_running_version() -> bool {
    core_of(&running_version()).is_some_and(|now| !pages(releases(), now, None).is_empty())
}

/// The recorded version the page of this start lists skipped versions from (`Decision::since`).
static SINCE: Mutex<Option<Core>> = Mutex::new(None);

/// The first main window of a process is up: decide, record, and open the page after the window has settled. Called once per process;
/// a later window never offers it.
pub fn offer(cx: &mut App) {
    static OFFERED: AtomicBool = AtomicBool::new(false);
    if OFFERED.swap(true, Ordering::Relaxed) {
        return;
    }
    let (seen, enabled, first_start_ms) = {
        let s = cx.global::<crate::settings::Settings>();
        (s.whats_new_seen.clone(), s.show_whats_new, s.first_start_ms)
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let d = decide(&seen, &running_version(), enabled, is_existing_install(first_start_ms, now_ms), releases());
    if let Some(v) = d.record {
        crate::settings::update(cx, |s| s.whats_new_seen = v);
    }
    if !d.show {
        return;
    }
    *SINCE.lock().unwrap_or_else(|e| e.into_inner()) = d.since;
    // (after the window's session came back and its first frames: the page opens in front of what was restored)
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(600)).await;
        let _ = cx.update(|cx| {
            crate::workspace::show_whats_new(cx);
        });
    })
    .detach();
}

// ---------------------------------------------------------------- the page

/// The entrance: every part fades in and rises a little, one after another. [`ITEM_MS`] each, [`STEP_MS`] apart, the first
/// [`STAGGER_MAX`] parts staggered and the rest together with the last of them: the whole is [`TOTAL_MS`], a calm 400 ms at most.
const ITEM_MS: f32 = 240.0;
const STEP_MS: f32 = 40.0;
const STAGGER_MAX: usize = 4;
const TOTAL_MS: f32 = ITEM_MS + STEP_MS * STAGGER_MAX as f32;
/// How far a part rises while it comes in.
const RISE_PX: f32 = 14.0;

/// How far part `index` has come (0 to 1, eased out) at `t` (0 to 1) of the whole entrance. Pure.
fn entrance(t: f32, index: usize) -> f32 {
    let start = index.min(STAGGER_MAX) as f32 * STEP_MS;
    let local = ((t * TOTAL_MS - start) / ITEM_MS).clamp(0.0, 1.0);
    1.0 - (1.0 - local).powi(3)
}

/// Whether the entrance still plays. It plays once for the page of a process: the moment the page is first drawn starts it, and a tab
/// that is drawn again later (another tab came and went) shows the page at rest.
fn entering() -> bool {
    static STARTED: Mutex<Option<Instant>> = Mutex::new(None);
    let started = *STARTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
    started.elapsed() < Duration::from_millis(TOTAL_MS as u64 + 150)
}

/// One part of the page, entering when `animate`.
fn stage(inner: AnyElement, index: usize, animate: bool) -> AnyElement {
    let part = div().w_full().child(inner);
    if !animate {
        return part.into_any_element();
    }
    part.with_animation(("whats-new-in", index), Animation::new(Duration::from_millis(TOTAL_MS as u64)), move |el, t| {
        let k = entrance(t, index);
        el.relative().top(px((1.0 - k) * RISE_PX)).opacity(k)
    })
    .into_any_element()
}

/// The icon a page names (a name outside this table is a mistake the tests catch).
fn icon_named(name: &str) -> Option<L> {
    Some(match name {
        "snowflake" => L::Snowflake,
        "move-vertical" => L::MoveVertical,
        "pointer" => L::MousePointer,
        "refresh" => L::RefreshCw,
        "languages" => L::Languages,
        "keyboard" => L::Keyboard,
        "sparkles" => L::Sparkles,
        "eye" => L::Eye,
        "panel-bottom" => L::PanelBottom,
        _ => return None,
    })
}

/// The Settings page a card's `action` names.
fn action_place(name: &str) -> Option<Place> {
    Some(Place::sub(match name {
        "seasonal" => Sub::GeneralSeasonal,
        "dock" => Sub::DockGeneral,
        "desktop" => Sub::Desktop,
        "about" => Sub::About,
        "language" => Sub::GeneralLanguage,
        _ => return None,
    }))
}

fn open_notes(version: String) {
    std::thread::spawn(move || {
        let _ = rf_win::shell::open(std::path::Path::new(&format!("{NOTES_URL}{version}")));
    });
}

/// The page of the tab (`scroll`: the tab's scroll handle).
pub fn render(p: &Palette, cx: &App, scroll: &ScrollHandle) -> AnyElement {
    let turkish = crate::i18n::is_tr();
    let current = core_of(&running_version());
    let since = *SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let all = releases();
    let shown: Vec<&Release> = match current {
        Some(now) => pages(all, now, since),
        None => Vec::new(),
    };
    // (a copy that names no page of its own still has something to show: the newest one)
    let shown = if shown.is_empty() { all.iter().take(1).collect() } else { shown };
    let animate = crate::settings::animations() && entering();
    let _ = cx;

    let mut parts: Vec<AnyElement> = Vec::new();
    if let Some(newest) = shown.first() {
        parts.push(hero(p, newest, turkish));
        for (i, card) in newest.cards.iter().enumerate() {
            parts.push(card_view(p, i, card, turkish));
        }
    }
    let mut column = v_flex().w_full().max_w(px(760.)).px_6().pt_8().pb_10().gap_4();
    for (i, part) in parts.into_iter().enumerate() {
        column = column.child(stage(part, i, animate));
    }
    if shown.len() > 1 {
        column = column.child(div().pt_4().px_1().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(t!("Aradaki sürümlerde de")));
        for (i, release) in shown.iter().skip(1).enumerate() {
            column = column.child(older_release(p, i, release, turkish));
        }
    }
    if let Some(newest) = shown.first() {
        let version = newest.version.clone();
        column = column.child(
            h_flex()
                .id("whats-new-notes")
                .mt_2()
                .px_1()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .text_sm()
                .text_color(p.accent)
                .hover(|s| s.opacity(0.8))
                .on_click(move |_, _, _| open_notes(version.clone()))
                .child(Icon::new(L::ExternalLink).size(icon::SM).text_color(p.accent))
                .child(t!("Tüm sürüm notlarını GitHub'da oku")),
        );
    }

    div()
        .relative()
        .size_full()
        .child(
            div()
                .id("whats-new-page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(h_flex().w_full().justify_center().child(column)),
        )
        .child(Scrollbar::vertical("whats-new-scrollbar", scroll, ScrollbarMode::Always))
        .into_any_element()
}

/// The top: the version, the title and the subtitle on a wash of the accent colour. The one striking part of the page.
fn hero(p: &Palette, release: &Release, turkish: bool) -> AnyElement {
    let (strong, faint) = if p.dark { (0.30, 0.05) } else { (0.22, 0.04) };
    v_flex()
        .w_full()
        .gap_3()
        .px_8()
        .py_8()
        .rounded(px(16.))
        .border_1()
        .border_color(p.border)
        .bg(linear_gradient(135., linear_color_stop(p.accent.opacity(strong), 0.), linear_color_stop(p.accent.opacity(faint), 1.)))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(L::Sparkles).size(icon::MD).text_color(p.accent))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(p.accent).child(format!("rustyfiles {}", release.version))),
        )
        .child(div().text_3xl().font_weight(FontWeight::BOLD).whitespace_normal().child(release.title.shown(turkish).to_string()))
        .child(div().text_base().text_color(p.text_secondary).whitespace_normal().child(release.subtitle.shown(turkish).to_string()))
        .into_any_element()
}

/// One highlight: its icon on an accent tile, its words, and the button to its setting where it has one.
fn card_view(p: &Palette, index: usize, card: &Card, turkish: bool) -> AnyElement {
    let place = card.action.as_deref().and_then(action_place).filter(|pl| pl.sub.is_none_or(crate::settings_nav::on_this_system));
    let icon = icon_named(&card.icon).unwrap_or(L::Sparkles);
    let words = v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).whitespace_normal().child(card.title.shown(turkish).to_string()))
        .child(div().text_sm().text_color(p.text_secondary).whitespace_normal().child(card.text.shown(turkish).to_string()))
        .when_some(place, |d, place| {
            d.child(h_flex().pt_2().child(crate::settings_view::button(("whats-new-open", index), p, t!("Bu ayarı aç"), move |_, cx| {
                // (deferred: this click runs inside the window's update, which Settings' own window update cannot nest in)
                cx.defer(move |cx| {
                    crate::settings_view::open_place(place, cx);
                    crate::workspace::show_settings(cx);
                });
            })))
        });
    h_flex()
        .w_full()
        .gap_4()
        .px_5()
        .py_4()
        .items_start()
        .rounded(theme::RADIUS)
        .bg(p.tile_bg)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .size(px(40.))
                .flex_shrink_0()
                .rounded(px(10.))
                .bg(p.accent.opacity(0.14))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(icon::XL).text_color(p.accent)),
        )
        .child(words)
        .into_any_element()
}

/// A skipped version's page, smaller: its title and a line for each of its cards.
fn older_release(p: &Palette, index: usize, release: &Release, turkish: bool) -> AnyElement {
    let rows = release.cards.iter().map(|card| {
        h_flex()
            .gap_3()
            .items_start()
            .child(div().pt(px(2.)).child(Icon::new(icon_named(&card.icon).unwrap_or(L::Sparkles)).size(icon::SM).text_color(p.accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .whitespace_normal()
                    .child(div().font_weight(FontWeight::MEDIUM).child(card.title.shown(turkish).to_string()))
                    .child(div().text_xs().text_color(p.text_secondary).child(card.text.shown(turkish).to_string())),
            )
    });
    v_flex()
        .id(("whats-new-older", index))
        .w_full()
        .gap_2()
        .px_5()
        .py_3()
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(p.border)
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("{} · {}", release.version, release.title.shown(turkish))))
        .children(rows)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Explicit imports keep GPUI's test attribute from shadowing #[test].
    use super::{FILES, ITEM_MS, NEW_INSTALL_MS, Release, TOTAL_MS, Text, Decision, action_place, core_of, decide, entrance, icon_named, is_existing_install, pages, releases};

    fn page(version: &str) -> Release {
        Release {
            version: version.into(),
            title: Text { en: "t".into(), tr: "t".into() },
            subtitle: Text { en: "s".into(), tr: "s".into() },
            cards: Vec::new(),
        }
    }

    #[test]
    fn versions_compare_by_x_y_z_and_ignore_the_pre_release_part() {
        assert_eq!(core_of("1.3.3"), Some((1, 3, 3)));
        assert_eq!(core_of("v1.3.3-beta.2"), Some((1, 3, 3)));
        assert_eq!(core_of("1.3.3+abc"), Some((1, 3, 3)));
        assert_eq!(core_of("1.3"), None);
        assert_eq!(core_of("1.3.3.4"), None);
        assert_eq!(core_of(""), None);
        assert!(core_of("1.10.0") > core_of("1.9.9"), "numbers, not text");
    }

    #[test]
    fn decide_covers_install_update_switch_downgrade_and_skipped_versions() {
    // a_new_install_records_its_version_and_shows_nothing
    {
        let all = [page("1.3.3")];
        let d = decide("", "1.3.3", true, false, &all);
        assert_eq!(d, Decision { record: Some("1.3.3".into()), show: false, since: None });
    }
    // an_update_shows_the_page_once
    {
        let all = [page("1.3.3")];
        let d = decide("1.3.2", "1.3.3", true, true, &all);
        assert!(d.show);
        assert_eq!(d.record.as_deref(), Some("1.3.3"));
        assert_eq!(d.since, Some((1, 3, 2)));
        // the next start has the record: nothing
        assert_eq!(decide("1.3.3", "1.3.3", true, true, &all), Decision { record: None, show: false, since: None });
    }
    // a_copy_from_before_the_page_existed_counts_as_updated
    {
        let all = [page("1.3.3")];
        let d = decide("", "1.3.3", true, true, &all);
        assert!(d.show, "empty record, first started long ago");
        assert_eq!(d.since, None, "no known version to list the skipped ones from");
        assert!(is_existing_install(1_000, 1_000 + NEW_INSTALL_MS + 1));
        assert!(!is_existing_install(1_000, 1_000 + NEW_INSTALL_MS - 1), "a first start a minute ago is a new install");
        assert!(!is_existing_install(0, 5_000_000_000_000), "a test copy never counted a first start");
    }
    // a_version_without_a_page_records_and_shows_nothing
    {
        let all = [page("1.3.3")];
        let d = decide("1.3.3", "1.3.4", true, true, &all);
        assert_eq!(d, Decision { record: Some("1.3.4".into()), show: false, since: Some((1, 3, 3)) });
    }
    // the_switch_off_records_without_showing
    {
        let all = [page("1.3.3")];
        let d = decide("1.3.2", "1.3.3", false, true, &all);
        assert!(!d.show);
        assert_eq!(d.record.as_deref(), Some("1.3.3"), "turning it on later does not bring this page back");
    }
    // a_downgrade_or_a_beta_of_the_recorded_version_leaves_the_record_alone
    {
        let all = [page("1.3.3")];
        assert_eq!(decide("1.3.3", "1.3.2", true, true, &all), Decision { record: None, show: false, since: None });
        assert_eq!(decide("1.3.3", "1.3.3-beta.1", true, true, &all), Decision { record: None, show: false, since: None });
        assert_eq!(decide("1.3.3", "not a version", true, true, &all), Decision { record: None, show: false, since: None });
    }
    // skipped_versions_with_a_page_come_after_the_newest_one
    {
        let all = [page("1.4.0"), page("1.3.5"), page("1.3.3"), page("1.3.1")];
        let d = decide("1.3.2", "1.4.0", true, true, &all);
        assert!(d.show);
        let shown: Vec<&str> = pages(&all, (1, 4, 0), d.since).iter().map(|r| r.version.as_str()).collect();
        assert_eq!(shown, ["1.4.0", "1.3.5", "1.3.3"], "1.3.1 was seen already");
        let alone: Vec<&str> = pages(&all, (1, 4, 0), None).iter().map(|r| r.version.as_str()).collect();
        assert_eq!(alone, ["1.4.0"]);
    }
    }

    #[test]
    fn the_entrance_is_staggered_calm_and_ends_at_rest() {
        assert!(TOTAL_MS <= 400.0, "at most 400 ms in all");
        assert_eq!(entrance(0.0, 0), 0.0);
        assert_eq!(entrance(1.0, 0), 1.0);
        assert_eq!(entrance(1.0, 9), 1.0, "a late part is at rest at the end too");
        // a later part starts later: while the first is half in, the fifth has not begun
        let t = (ITEM_MS / 2.0) / TOTAL_MS;
        assert!(entrance(t, 0) > 0.5);
        assert_eq!(entrance(t, 4), 0.0);
        // and it only ever goes forward
        let mut last = 0.0;
        for i in 0..=100 {
            let k = entrance(i as f32 / 100.0, 2);
            assert!(k >= last);
            last = k;
        }
    }

    #[test]
    fn every_bundled_page_parses_and_speaks_both_languages() {
        assert_eq!(releases().len(), FILES.len(), "a page that does not parse is left out");
        for r in releases() {
            let core = core_of(&r.version).unwrap_or_else(|| panic!("{}: not an x.y.z version", r.version));
            assert!(core.2 < 10, "{}: a last part has one digit (after 1.3.9 comes 1.4.0)", r.version);
            for text in [&r.title, &r.subtitle] {
                assert!(!text.en.trim().is_empty() && !text.tr.trim().is_empty(), "{}: a title or subtitle lacks a language", r.version);
            }
            assert!(!r.cards.is_empty(), "{}: no cards", r.version);
            assert!(r.cards.len() <= 8, "{}: a few highlights, not a list", r.version);
            for c in &r.cards {
                let name = &c.title.en;
                for text in [&c.title, &c.text] {
                    assert!(!text.en.trim().is_empty() && !text.tr.trim().is_empty(), "{}: card '{name}' lacks a language", r.version);
                }
                assert_ne!(c.title.en, c.title.tr, "{}: card '{name}' was not translated", r.version);
                assert!(icon_named(&c.icon).is_some(), "{}: card '{name}': unknown icon '{}'", r.version, c.icon);
                if let Some(a) = &c.action {
                    assert!(action_place(a).is_some(), "{}: card '{name}': unknown action '{a}'", r.version);
                }
            }
        }
    }

    #[test]
    fn versions_are_unique_and_every_file_in_the_folder_is_bundled() {
        let mut seen = std::collections::HashSet::new();
        for r in releases() {
            assert!(seen.insert(core_of(&r.version)), "{}: two pages for one version", r.version);
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("whats_new");
        let files = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.path().extension().is_some_and(|x| x == "toml")).count();
        assert_eq!(files, FILES.len(), "a file in whats_new/ is not listed in FILES");
        // (each file is named after its version)
        for r in releases() {
            assert!(dir.join(format!("{}.toml", r.version)).exists(), "{}: the file is not named after its version", r.version);
        }
    }
}
