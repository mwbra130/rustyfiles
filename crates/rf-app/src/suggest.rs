//! Suggestions (the user, 2026-12-07: the app should suggest what helps people most, "can sıkmadan", without being a nuisance):
//! Quick setup on Home, and one tip at a time in a strip at the window's foot.
//!
//! Nothing is turned on without a click. A tip comes once: answered either way, it does not come back. At most one a day, never
//! while a copy runs, never beside the star or coffee strip, none at all with "Önerileri gösterme" (Settings › Genel).

use crate::settings::Settings;

const DAY_MS: i64 = 24 * 3600 * 1000;

/// A tip of the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tip {
    /// Win+E and the desktop's folders still open Explorer.
    FileManager,
    /// Folders open here, but the Explorer windows other programs open do not.
    CatchExplorer,
    /// An archive was browsed here: Windows' default app for archives can be rustyfiles too.
    Archives,
    /// Disk usage walked a hard disk whose file table the administrator switch would have read.
    Admin,
    /// After some days of use: the Dock.
    Dock,
    /// Running in the background is off (a settings file from before 1.2.0 keeps it off): every window is a start from scratch, and
    /// a folder takes several times as long to open (the user, 2026-12-11: people who have it off must hear that it is faster on).
    Background,
}

impl Tip {
    pub const ALL: [Tip; 6] = [Tip::FileManager, Tip::CatchExplorer, Tip::Archives, Tip::Admin, Tip::Dock, Tip::Background];

    pub fn key(self) -> &'static str {
        match self {
            Tip::FileManager => "file-manager",
            Tip::CatchExplorer => "catch-explorer",
            Tip::Archives => "archives",
            Tip::Admin => "admin",
            Tip::Dock => "dock",
            Tip::Background => "background",
        }
    }

    pub fn from_key(k: &str) -> Option<Tip> {
        Tip::ALL.into_iter().find(|t| t.key() == k)
    }
}

/// What the tips are decided from, besides the settings: what is read elsewhere (the registry, the helper's task) and the moment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub now_ms: i64,
    /// rustyfiles is the default file manager.
    pub file_manager: bool,
    /// The administrator switch is on.
    pub admin: bool,
    /// A copy, move or delete is running.
    pub busy: bool,
    /// The star or coffee strip is due: it has the window's foot.
    pub other_strip: bool,
}

/// Whether a tip is answered already (either way) or what it offers is on already.
fn settled(t: Tip, s: &Settings, f: &Facts) -> bool {
    s.tips_done.iter().any(|d| d == t.key())
        || match t {
            Tip::FileManager => f.file_manager,
            Tip::CatchExplorer => s.catch_explorer_windows,
            Tip::Archives => s.quick_setup_clicked.iter().any(|k| k == "archives"),
            Tip::Admin => f.admin,
            Tip::Dock => s.dock_enabled,
            Tip::Background => s.run_in_background,
        }
}

/// The tip the strip shows now, if any.
pub fn due(s: &Settings, f: &Facts) -> Option<Tip> {
    if s.tips_off || f.busy || f.other_strip || s.first_start_ms == 0 {
        return None;
    }
    // one a day: none within a day of the last answer
    if s.tip_answered_ms > 0 && f.now_ms - s.tip_answered_ms < DAY_MS {
        return None;
    }
    // asked for by something on screen, in the order they were
    if let Some(t) = s.tips_waiting.iter().filter_map(|k| Tip::from_key(k)).find(|&t| !settled(t, s, f)) {
        return Some(t);
    }
    // the speed it costs comes first, from the second start on (Quick setup or not: there it is one row among nine)
    if s.starts >= 2 && !settled(Tip::Background, s, f) {
        return Some(Tip::Background);
    }
    // the rest after some days of use, and not while Quick setup on Home shows them anyway
    if !s.quick_setup_closed {
        return None;
    }
    let days = (f.now_ms - s.first_start_ms) / DAY_MS;
    let after = |t: Tip, d: i64| (days >= d && !settled(t, s, f)).then_some(t);
    if f.file_manager {
        after(Tip::CatchExplorer, 2)
    } else {
        after(Tip::FileManager, 2)
    }
    .or_else(|| if s.starts >= 10 { after(Tip::Dock, 3) } else { None })
}

/// The strips stop being due as soon as they are answered. Keep the rest of that local day for them too.
fn same_day(a: i64, b: i64) -> bool {
    let day = |ms| chrono::DateTime::from_timestamp_millis(ms).map(|d| d.with_timezone(&chrono::Local).date_naive());
    a > 0 && day(a) == day(b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Invitation {
    Discord,
    Review,
}

#[derive(Clone, Copy)]
enum InvitationAnswer {
    Open,
    Later,
    Never,
}

/// One place on Home. An unanswered invitation keeps it for every visit that local day, even after a restart.
fn invitation_due(s: &Settings, f: &Facts) -> Option<Invitation> {
    if s.tips_off || f.busy || f.other_strip || same_day(s.strip_answered_ms, f.now_ms) {
        return None;
    }
    let age = f.now_ms.saturating_sub(s.first_start_ms);
    if s.first_start_ms <= 0 || s.starts < 5 || age < 5 * DAY_MS {
        return None;
    }
    let ready = |shown, answered, next| {
        shown == 0 || (next > 0 && f.now_ms >= next) || (answered < shown && same_day(shown, f.now_ms))
    };
    // A Discord reminder can fall due partway through the review's day, even after the review was answered.
    if ready(s.discord_shown_ms, s.discord_answered_ms, s.discord_next_ms)
        && !same_day(s.review_shown_ms.max(s.review_answered_ms), f.now_ms)
    {
        return Some(Invitation::Discord);
    }
    // If both were waiting, leave a week after the Discord reminder too.
    let discord = s.discord_shown_ms.max(s.discord_answered_ms);
    if age >= 14 * DAY_MS && discord > 0 && f.now_ms.saturating_sub(discord) >= 7 * DAY_MS
        && ready(s.review_shown_ms, s.review_answered_ms, s.review_next_ms)
    {
        return Some(Invitation::Review);
    }
    None
}

impl Invitation {
    fn shown(self, s: &mut Settings, now_ms: i64) {
        let (shown, next) = match self {
            Self::Discord => (&mut s.discord_shown_ms, &mut s.discord_next_ms),
            Self::Review => (&mut s.review_shown_ms, &mut s.review_next_ms),
        };
        // Reserve the one reminder now: the app need not be running when an unanswered day ends.
        *next = if *shown == 0 {
            let tomorrow = chrono::DateTime::from_timestamp_millis(now_ms)
                .and_then(|d| d.with_timezone(&chrono::Local).date_naive().succ_opt())
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .and_then(|d| d.and_local_timezone(chrono::Local).earliest());
            tomorrow.map_or(now_ms.saturating_add(DAY_MS), |d| d.timestamp_millis()).saturating_add(30 * DAY_MS)
        } else {
            0
        };
        *shown = now_ms;
    }

    fn answered(self, s: &mut Settings, answer: InvitationAnswer, now_ms: i64) {
        let (shown, answered, next) = match self {
            Self::Discord => (s.discord_shown_ms, &mut s.discord_answered_ms, &mut s.discord_next_ms),
            Self::Review => (s.review_shown_ms, &mut s.review_answered_ms, &mut s.review_next_ms),
        };
        // A clock correction while Home was open must not make an answer look older than the card.
        *answered = now_ms.max(shown);
        *next = if matches!(answer, InvitationAnswer::Later) && *next > 0 {
            answered.saturating_add(30 * DAY_MS)
        } else {
            0
        };
    }

    fn url(self, packaged: bool) -> &'static str {
        use crate::settings_view::{DISCORD_URL, SOURCEFORGE_REVIEW_URL, STORE_REVIEW_URL};
        match self {
            Self::Discord => DISCORD_URL,
            Self::Review if packaged => STORE_REVIEW_URL,
            Self::Review => SOURCEFORGE_REVIEW_URL,
        }
    }
}

/// The speed test page can answer the star strip too, even before the strip is due.
pub(crate) fn star_answered(s: &mut Settings) {
    if crate::installer::star_due(s) {
        s.strip_answered_ms = chrono::Utc::now().timestamp_millis();
    }
    s.star_asked = true;
}

/// Something on screen showed that a tip would help: it waits for its turn (once).
pub fn note_wanted(t: Tip, s: &mut Settings) {
    if !s.tips_done.iter().any(|d| d == t.key()) && !s.tips_waiting.iter().any(|w| w == t.key()) {
        s.tips_waiting.push(t.key().to_string());
    }
}

/// A tip was answered (turned on, or "Hayır"): it does not come back, and the next waits a day.
pub fn answered(t: Tip, s: &mut Settings, now_ms: i64) {
    s.tips_waiting.retain(|w| w != t.key());
    if !s.tips_done.iter().any(|d| d == t.key()) {
        s.tips_done.push(t.key().to_string());
    }
    s.tip_answered_ms = now_ms;
}

#[cfg(test)]
mod tests {
    use super::{DAY_MS, Facts, Tip, answered, due, note_wanted};
    use super::{Invitation, Invitation::{Discord, Review}, InvitationAnswer, invitation_due};
    use crate::settings::Settings;

    const NOW: i64 = 1_800_000_000_000;

    #[test]
    fn background_off_is_suggested_first_from_the_second_start() {
        let mut s = used_for(0, 1);
        s.run_in_background = false;
        assert_eq!(due(&s, &at(NOW)), None, "not on the very first start");
        s.starts = 2;
        assert_eq!(due(&s, &at(NOW)), Some(Tip::Background));
        s.run_in_background = true;
        assert_eq!(due(&s, &at(NOW)), None, "on already: nothing to suggest");
        s.run_in_background = false;
        answered(Tip::Background, &mut s, NOW);
        assert_ne!(due(&s, &at(NOW + 2 * DAY_MS)), Some(Tip::Background), "answered once, never again");
    }

    fn used_for(days: i64, starts: u32) -> Settings {
        Settings { first_start_ms: NOW - days * DAY_MS, starts, quick_setup_closed: true, ..Default::default() }
    }

    fn at(now_ms: i64) -> Facts {
        Facts { now_ms, ..Default::default() }
    }

    #[test]
    fn discord_waits_five_days_and_five_starts_with_or_without_quick_setup() {
        let mut s = used_for(5, 5);
        assert_eq!(invitation_due(&s, &at(NOW - 1)), None);
        assert_eq!(invitation_due(&used_for(20, 4), &at(NOW)), None);
        assert_eq!(invitation_due(&s, &at(NOW)), Some(Discord));
        s.quick_setup_closed = false;
        assert_eq!(invitation_due(&s, &at(NOW)), Some(Discord));
        s.first_start_ms = 0;
        assert_eq!(invitation_due(&s, &at(NOW)), None);
    }

    #[test]
    fn discord_waits_out_a_copy_and_the_day_of_a_star_or_coffee_strip() {
        use chrono::TimeZone;
        let noon = chrono::Local.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap().timestamp_millis();
        let mut s = Settings { first_start_ms: noon - 20 * DAY_MS, starts: 50, ..Default::default() };
        assert_eq!(invitation_due(&s, &Facts { busy: true, ..at(noon) }), None);
        assert_eq!(invitation_due(&s, &Facts { other_strip: true, ..at(noon) }), None);
        s.strip_answered_ms = noon;
        assert_eq!(invitation_due(&s, &at(noon + DAY_MS / 3)), None);
        assert_eq!(invitation_due(&s, &at(noon + DAY_MS)), Some(Discord));
        s.tips_off = true;
        assert_eq!(invitation_due(&s, &at(noon + DAY_MS)), None);
    }

    #[test]
    fn review_waits_two_weeks_and_a_week_from_discords_answer_or_showing() {
        let mut s = used_for(14, 5);
        assert_eq!(invitation_due(&s, &at(NOW)), Some(Discord), "the first Home visit");
        let shown = NOW - 7 * DAY_MS;
        Discord.shown(&mut s, shown);
        assert_eq!(invitation_due(&s, &at(NOW - 1)), None);
        assert_eq!(invitation_due(&s, &at(NOW)), Some(Review), "Discord went unanswered");
        s.first_start_ms += 1;
        assert_eq!(invitation_due(&s, &at(NOW)), None, "not quite two weeks");
        s.first_start_ms -= 1;
        Discord.answered(&mut s, InvitationAnswer::Never, shown + 100);
        assert_eq!(invitation_due(&s, &at(NOW + 99)), None);
        assert_eq!(invitation_due(&s, &at(NOW + 100)), Some(Review));
    }

    #[test]
    fn review_waits_out_a_copy_and_the_day_of_a_star_or_coffee_strip() {
        let mut s = used_for(20, 50);
        Discord.shown(&mut s, NOW - 10 * DAY_MS);
        assert_eq!(invitation_due(&s, &Facts { busy: true, ..at(NOW) }), None);
        assert_eq!(invitation_due(&s, &Facts { other_strip: true, ..at(NOW) }), None);
        s.strip_answered_ms = NOW;
        assert_eq!(invitation_due(&s, &at(NOW)), None);
        assert_eq!(invitation_due(&s, &at(NOW + 2 * DAY_MS)), Some(Review));
        s.quick_setup_closed = false;
        assert_eq!(invitation_due(&s, &at(NOW + 2 * DAY_MS)), Some(Review));
        s.tips_off = true;
        assert_eq!(invitation_due(&s, &at(NOW + 2 * DAY_MS)), None);
    }

    #[test]
    fn the_first_invitation_on_home_keeps_the_day_even_after_an_answer() {
        use chrono::TimeZone;
        let noon = chrono::Local.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap().timestamp_millis();
        let mut s = Settings { first_start_ms: noon - 40 * DAY_MS, starts: 5, ..Default::default() };
        Discord.shown(&mut s, noon - 30 * DAY_MS);
        Discord.answered(&mut s, InvitationAnswer::Later, noon - 30 * DAY_MS);
        assert_eq!(invitation_due(&s, &at(noon - 1)), Some(Review));
        let mut morning = s.clone();
        Review.shown(&mut morning, noon - 1);
        assert_eq!(invitation_due(&morning, &at(noon)), Some(Review), "Discord became due at noon");
        Review.answered(&mut morning, InvitationAnswer::Open, noon);
        assert_eq!(invitation_due(&morning, &at(noon + 1)), None);
        assert_eq!(invitation_due(&morning, &at(noon + DAY_MS)), Some(Discord));

        assert_eq!(invitation_due(&s, &at(noon)), Some(Discord), "both were waiting");
        Discord.shown(&mut s, noon);
        Discord.answered(&mut s, InvitationAnswer::Later, noon);
        assert_eq!(invitation_due(&s, &at(noon + 1)), None);
        assert_eq!(invitation_due(&s, &at(noon + 7 * DAY_MS)), Some(Review));
    }

    fn ready_for(card: Invitation, now: i64) -> Settings {
        let mut s = Settings { first_start_ms: now - 20 * DAY_MS, starts: 5, ..Default::default() };
        if card == Review {
            Discord.shown(&mut s, now - 10 * DAY_MS);
            Discord.answered(&mut s, InvitationAnswer::Never, now - 10 * DAY_MS);
        }
        assert_eq!(invitation_due(&s, &at(now)), Some(card));
        s
    }

    #[test]
    fn opening_or_declining_either_invitation_ends_it() {
        for card in [Discord, Review] {
            for answer in [InvitationAnswer::Open, InvitationAnswer::Never] {
                let mut s = ready_for(card, NOW);
                card.shown(&mut s, NOW);
                assert_eq!(invitation_due(&s, &at(NOW + 1)), Some(card), "a redraw");
                card.answered(&mut s, answer, NOW + 1);
                assert_eq!(invitation_due(&s, &at(NOW + 1)), None);
                assert_ne!(invitation_due(&s, &at(NOW + 60 * DAY_MS)), Some(card));
            }
        }
    }

    #[test]
    fn later_allows_one_more_showing_a_month_after_the_answer() {
        for card in [Discord, Review] {
            let mut s = ready_for(card, NOW);
            card.shown(&mut s, NOW);
            card.answered(&mut s, InvitationAnswer::Later, NOW + 100);
            let again = NOW + 100 + 30 * DAY_MS;
            assert_ne!(invitation_due(&s, &at(again - 1)), Some(card));
            assert_eq!(invitation_due(&s, &at(again)), Some(card));
            card.shown(&mut s, again);
            assert_eq!(invitation_due(&s, &at(again)), Some(card));
            assert_ne!(invitation_due(&s, &at(again + 31 * DAY_MS)), Some(card), "the reminder was seen");
            card.answered(&mut s, InvitationAnswer::Later, again + 1);
            assert_ne!(invitation_due(&s, &at(again + 31 * DAY_MS)), Some(card));
        }
    }

    #[test]
    fn ignoring_an_invitation_gets_one_more_day_after_a_month() {
        use chrono::TimeZone;
        let midnight = chrono::Local.with_ymd_and_hms(2026, 12, 16, 0, 0, 0).unwrap().timestamp_millis();
        for card in [Discord, Review] {
            let mut s = ready_for(card, midnight - DAY_MS / 2);
            card.shown(&mut s, midnight - DAY_MS / 2);
            assert_eq!(invitation_due(&s, &at(midnight - 1)), Some(card), "back on Home that evening");
            assert_eq!(invitation_due(&s, &at(midnight)), None);
            let again = midnight + 30 * DAY_MS;
            assert_ne!(invitation_due(&s, &at(again - 1)), Some(card));
            assert_eq!(invitation_due(&s, &at(again)), Some(card));
            card.shown(&mut s, again);
            assert_eq!(invitation_due(&s, &at(again + 1)), Some(card));
            assert_ne!(invitation_due(&s, &at(again + 60 * DAY_MS)), Some(card), "no third day");
        }
    }

    #[test]
    fn only_the_review_link_changes_in_the_store_edition() {
        assert_eq!(Review.url(false), "https://sourceforge.net/projects/rustyfiles/reviews/");
        assert_eq!(Review.url(true), "ms-windows-store://review/?ProductId=9N240DPGLG00");
        assert_eq!(Discord.url(false), crate::settings_view::DISCORD_URL);
        assert_eq!(Discord.url(true), Discord.url(false));
    }

    #[test]
    fn nothing_on_the_first_days_and_the_file_manager_first() {
        assert_eq!(due(&used_for(0, 3), &at(NOW)), None, "a new install has Quick setup, no tip");
        assert_eq!(due(&used_for(2, 5), &at(NOW)), Some(Tip::FileManager));
        let f = Facts { file_manager: true, ..at(NOW) };
        assert_eq!(due(&used_for(2, 5), &f), Some(Tip::CatchExplorer), "folders open here: the Explorer windows next");
        let mut s = used_for(3, 12);
        s.catch_explorer_windows = true;
        assert_eq!(due(&s, &f), Some(Tip::Dock));
        s.dock_enabled = true;
        assert_eq!(due(&s, &f), None, "everything is on");
    }

    #[test]
    fn a_tip_comes_once_and_the_next_waits_a_day() {
        let mut s = used_for(5, 20);
        assert_eq!(due(&s, &at(NOW)), Some(Tip::FileManager));
        answered(Tip::FileManager, &mut s, NOW);
        assert_eq!(due(&s, &at(NOW + DAY_MS / 2)), None, "one a day");
        assert_eq!(due(&s, &at(NOW + DAY_MS)), Some(Tip::Dock), "the file manager is not offered again");
    }

    #[test]
    fn a_tip_asked_for_on_screen_comes_first_but_never_beside_another_strip_or_a_copy() {
        let mut s = used_for(5, 20);
        note_wanted(Tip::Archives, &mut s);
        note_wanted(Tip::Archives, &mut s);
        assert_eq!(s.tips_waiting.len(), 1, "waits once");
        assert_eq!(due(&s, &at(NOW)), Some(Tip::Archives));
        assert_eq!(due(&s, &Facts { busy: true, ..at(NOW) }), None, "not while a copy runs");
        assert_eq!(due(&s, &Facts { other_strip: true, ..at(NOW) }), None, "not beside the star or coffee strip");
        answered(Tip::Archives, &mut s, NOW);
        note_wanted(Tip::Archives, &mut s);
        assert!(s.tips_waiting.is_empty(), "an answered tip is not asked for again");
    }

    #[test]
    fn quick_setup_open_keeps_the_dated_tips_away_and_the_switch_keeps_all_away() {
        let mut s = used_for(5, 20);
        s.quick_setup_closed = false;
        assert_eq!(due(&s, &at(NOW)), None, "Home shows them already");
        note_wanted(Tip::Admin, &mut s);
        assert_eq!(due(&s, &at(NOW)), Some(Tip::Admin), "one asked for on screen still comes");
        s.tips_off = true;
        assert_eq!(due(&s, &at(NOW)), None);
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// What the suggestions show and do

use std::sync::atomic::Ordering::Relaxed;

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::settings::{self, BackdropPref};
use crate::t;
use crate::theme::{self, Palette};

/// An item of Quick setup on Home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    FileManager,
    CatchExplorer,
    Dock,
    Glass,
    Archives,
    Dialogs,
    Background,
    StartWithWindows,
    Admin,
}

const ITEMS: [Item; 9] = [
    Item::FileManager,
    Item::CatchExplorer,
    Item::Dock,
    Item::Glass,
    Item::Archives,
    Item::Dialogs,
    Item::Background,
    Item::StartWithWindows,
    Item::Admin,
];

/// What is read outside the settings: the registrations (kept by the start-up and the switches) and the helper's task.
struct Now {
    file_manager: bool,
    dialogs: bool,
    has_dialog_dll: bool,
    start_with_windows: bool,
    admin: bool,
}

/// What is read from the disk and the registry for Quick setup: whether the dialogs' DLL is beside the program, whether rustyfiles
/// starts with Windows. Read off the interface's thread and kept for a few seconds: Home is drawn often, and each read was a file
/// look and a registry read on every frame.
static SLOW: std::sync::Mutex<Option<(std::time::Instant, bool, bool)>> = std::sync::Mutex::new(None);
static SLOW_READING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn slow_facts() -> (bool, bool) {
    let last = *SLOW.lock().unwrap_or_else(|e| e.into_inner());
    let stale = last.is_none_or(|(at, _, _)| at.elapsed() > std::time::Duration::from_secs(3));
    if stale && !SLOW_READING.swap(true, Relaxed) {
        std::thread::spawn(|| {
            read_slow_facts();
            SLOW_READING.store(false, Relaxed);
        });
    }
    last.map_or((false, false), |(_, dll, start)| (dll, start))
}

/// Reads them now (off the interface's thread): also right after a switch changed one, so the row shows the new state at once.
fn read_slow_facts() {
    // (only looks, as Settings does: the copy is made when the switch is turned on)
    let dll = std::env::current_exe().is_ok_and(|e| e.with_file_name(rf_win::dialog_reg::DLL_NAME).exists());
    let start = rf_win::dialogs::starts_with_windows();
    *SLOW.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), dll, start));
}

fn now() -> Now {
    let (has_dialog_dll, start_with_windows) = slow_facts();
    Now {
        file_manager: crate::DEFAULT_FM.load(Relaxed),
        dialogs: crate::FILE_DIALOGS.load(Relaxed),
        has_dialog_dll,
        start_with_windows,
        admin: crate::admin_helper::ON.load(Relaxed),
    }
}

impl Item {
    fn texts(self) -> (L, &'static str, &'static str) {
        match self {
            Item::FileManager => (
                L::AppWindow,
                t!("Klasörler rustyfiles'ta açılsın"),
                t!("Win+E, masaüstündeki klasörler ve diğer programların \"Klasörde göster\" komutu"),
            ),
            Item::CatchExplorer => (
                L::ExternalLink,
                t!("Explorer pencerelerini yakala"),
                t!("Explorer'da açılan bir klasör, onu kim açmış olursa olsun rustyfiles'ta açılır"),
            ),
            Item::Dock => (L::PanelBottom, t!("Dock"), t!("Görev çubuğu yerine Başlat, uygulamalar, tepsi ve saat; tek anahtarla kapanır")),
            Item::Glass => (L::Sparkles, "HyperGlass", t!("Pencerelerin arkası cam gibi buzlu görünür")),
            Item::Archives => (
                L::FileArchive,
                t!("Arşivler rustyfiles'ta açılsın"),
                t!("Zip, 7z, rar çift tıklayınca açılır; Windows'un sayfasında rustyfiles'ı seçin"),
            ),
            Item::Dialogs => (L::FolderOpen, t!("Aç / Kaydet pencereleri"), t!("Diğer programların dosya açma ve kaydetme pencereleri rustyfiles ile açılır")),
            Item::Background => (L::Zap, t!("Arka planda çalış"), t!("Pencere kapanınca da hazır bekler; klasörler birkaç kat hızlı açılır")),
            Item::StartWithWindows => (L::Power, t!("Windows ile başlat"), t!("Oturum açılınca arka planda başlar")),
            Item::Admin => (
                L::ShieldCheck,
                t!("Yönetici izni gereken özellikler"),
                t!("Windows bir kez izin sorar; sonra örneğin sabit diskte Disk kullanımı çok daha hızlı çıkar"),
            ),
        }
    }

    /// Shown at all: the dialogs need their DLL beside the program, the administrator switch a feature that uses it.
    fn offered(self, n: &Now) -> bool {
        // Linux has no Explorer to replace or catch, no dock or HyperGlass, no Windows dialogs, archive page or start-up entry:
        // a switch for one of them did nothing there
        if cfg!(target_os = "linux") && self != Item::Background {
            return false;
        }
        match self {
            Item::Dialogs => n.has_dialog_dll || n.dialogs,
            Item::Admin => crate::admin_helper::OFFERED || n.admin,
            _ => true,
        }
    }

    fn is_on(self, s: &Settings, n: &Now) -> bool {
        match self {
            Item::FileManager => n.file_manager,
            Item::CatchExplorer => s.catch_explorer_windows,
            Item::Dock => s.dock_enabled,
            Item::Glass => s.backdrop == BackdropPref::Glass,
            Item::Archives => s.quick_setup_clicked.iter().any(|k| k == "archives"),
            Item::Dialogs => n.dialogs,
            Item::Background => s.run_in_background,
            Item::StartWithWindows => n.start_with_windows,
            Item::Admin => n.admin,
        }
    }
}

/// Registry work off the interface's thread; the windows are drawn again when it is done.
fn in_background(cx: &mut App, job: impl FnOnce() + Send + 'static) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .spawn(async move {
                job();
                read_slow_facts();
            })
            .await;
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// Windows' Default apps page for rustyfiles: only the user can pick the default app for archives there.
fn open_default_apps() {
    let page = format!("ms-settings:defaultapps?registeredAppUser={}", rf_win::default_fm::APP_NAME);
    if let Err(e) = rf_win::shell::open(std::path::Path::new(&page)) {
        log::warn!("default apps page: {e:#}");
    }
}

fn turn(item: Item, on: bool, cx: &mut App) {
    match item {
        Item::FileManager => in_background(cx, move || {
            let classes = rf_win::default_fm::CLASSES;
            let exe = std::env::current_exe().map(|e| rf_win::package::launch_path(&e).display().to_string()).unwrap_or_default();
            let r = if on { rf_win::default_fm::enable(&exe, classes) } else { rf_win::default_fm::disable(classes) };
            if let Err(e) = r {
                log::warn!("default file manager: {e:#}");
            }
            crate::DEFAULT_FM.store(rf_win::default_fm::is_enabled(classes), Relaxed);
        }),
        Item::CatchExplorer => settings::update(cx, |s| s.catch_explorer_windows = on),
        Item::Dock => settings::update(cx, |s| s.dock_enabled = on),
        Item::Glass => settings::update(cx, |s| {
            s.backdrop = if on {
                BackdropPref::Glass
            } else if settings::materials_available() {
                BackdropPref::Mica
            } else {
                BackdropPref::Solid
            }
        }),
        Item::Archives => {
            std::thread::spawn(open_default_apps);
            settings::update(cx, |s| {
                if !s.quick_setup_clicked.iter().any(|k| k == "archives") {
                    s.quick_setup_clicked.push("archives".into());
                }
            });
        }
        Item::Dialogs => in_background(cx, move || {
            let classes = rf_win::dialog_reg::CLASSES;
            let r = crate::set_file_dialogs(on);
            if let Err(e) = r {
                log::warn!("file dialogs: {e:#}");
            }
            crate::FILE_DIALOGS.store(rf_win::dialog_reg::is_enabled(classes), Relaxed);
        }),
        Item::Background => settings::update(cx, |s| s.run_in_background = on),
        Item::StartWithWindows => in_background(cx, move || {
            if let Ok(exe) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) {
                if let Err(e) = rf_win::dialogs::set_start_with_windows(&exe, on) {
                    log::warn!("start with Windows: {e}");
                }
            }
        }),
        Item::Admin => {
            if !crate::admin_helper::busy() {
                crate::admin_helper::toggle(on, cx);
            }
        }
    }
}

/// The first start's question answered with Yes (`installer::ask_first_start`): what the rows of Quick setup do, in one go.
pub(crate) fn open_folders_in_rustyfiles(dialogs: bool, cx: &mut App) {
    turn(Item::FileManager, true, cx);
    turn(Item::CatchExplorer, true, cx);
    if dialogs {
        turn(Item::Dialogs, true, cx);
    }
}

/// Whether Home shows Quick setup: not when it was closed, nor when it would be empty (on Linux, with running in the
/// background on, nothing is left in it).
pub fn quick_setup_shown(cx: &App) -> bool {
    let s = cx.global::<Settings>();
    !s.quick_setup_closed && !shown_items(s, &now()).is_empty()
}

/// The rows Quick setup shows.
fn shown_items(s: &Settings, n: &Now) -> Vec<Item> {
    // running in the background is on by default: its row is shown only while it is off, or it would be turned off by people who
    // take a switch that is on already for one they do not need (the user, 2026-12-11)
    ITEMS.into_iter().filter(|i| i.offered(n) && !(*i == Item::Background && s.run_in_background)).collect()
}

fn home_card(p: &Palette) -> Div {
    v_flex()
        .p_4()
        .gap_2()
        .rounded(theme::RADIUS)
        .bg(p.tile_bg)
        .border_1()
        .border_color(p.border)
}

/// Home has this spot even after Quick setup was closed.
pub(crate) fn invitation(p: &Palette, now_ms: i64, cx: &mut App) -> Option<AnyElement> {
    use crate::settings_view::button;
    let s = cx.global::<Settings>();
    let facts = Facts {
        now_ms,
        busy: cx.global::<crate::status_center::OpsGlobal>().0.read(cx).running() > 0,
        other_strip: crate::installer::star_due(s) || crate::installer::donate_due(s),
        ..Default::default()
    };
    let card = invitation_due(s, &facts)?;
    let packaged = rf_win::package::is_packaged();
    let (shown, icon, title, line, action) = match card {
        Invitation::Discord => (
            s.discord_shown_ms,
            L::Users,
            t!("rustyfiles Discord sunucusu"),
            t!("Sorularını sor, fikirlerini paylaş ve yeni özellikleri ilk deneyenlerden ol."),
            t!("Discord'a katıl"),
        ),
        Invitation::Review => (
            s.review_shown_ms,
            L::Star,
            if packaged { t!("rustyfiles'ı Microsoft Store'da değerlendir") } else { t!("rustyfiles'ı SourceForge'da değerlendir") },
            t!("Deneyimini paylaşarak başkalarının da rustyfiles'ı keşfetmesine yardımcı olabilirsin."),
            t!("Değerlendir"),
        ),
    };
    if !same_day(shown, now_ms) {
        // Remember the day before another pane draws it, without reapplying settings on a render.
        cx.update_global::<Settings, _>(|s, _| card.shown(s, now_ms));
        let snapshot = cx.global::<Settings>().clone();
        std::thread::spawn(move || snapshot.save());
    }
    let answer = move |choice: InvitationAnswer, cx: &mut App| {
        let now = chrono::Utc::now().timestamp_millis();
        settings::update(cx, |s| card.answered(s, choice, now));
        if matches!(choice, InvitationAnswer::Open) {
            crate::settings_view::open_url(card.url(packaged));
        }
    };
    Some(home_card(p)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(icon).size(px(16.)).text_color(p.accent))
                .child(div().flex_1().min_w_0().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title))
                .child(
                    div()
                        .id(("invitation-close", card as usize))
                        .p_1()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|st| st.bg(p.hover))
                        .tooltip(|_, cx| rf_ui::tooltip::label(t!("Sonra"), cx))
                        .child(Icon::new(L::X).size(px(14.)).text_color(p.text_secondary))
                        .on_click(move |_, _, cx| answer(InvitationAnswer::Later, cx)),
                ),
        )
        .child(div().text_xs().text_color(p.text_secondary).child(line))
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(button(("invitation-open", card as usize), p, action, move |_, cx| answer(InvitationAnswer::Open, cx)))
                .child(button(("invitation-later", card as usize), p, t!("Sonra"), move |_, cx| answer(InvitationAnswer::Later, cx)))
                .child(button(("invitation-never", card as usize), p, t!("Bir daha gösterme"), move |_, cx| answer(InvitationAnswer::Never, cx))),
        )
        .into_any_element())
}

/// Quick setup, at the top of Home: what makes the most of rustyfiles, each a click away; closed with its ✕.
pub fn quick_setup(p: &Palette, width: f32, cx: &App) -> AnyElement {
    let s = cx.global::<Settings>();
    let n = now();
    let items = shown_items(s, &n);
    let done = items.iter().filter(|i| i.is_on(s, &n)).count();
    let cols = if width >= 900. { 2 } else { 1 };
    let mut grid = div().grid().grid_cols(cols).gap_x_4().gap_y_1();
    for item in items.iter().copied() {
        let (icon, title, line) = item.texts();
        let on = item.is_on(s, &n);
        let control = if item == Item::Archives {
            crate::settings_view::button("qs-archives", p, t!("Seç"), |_, cx| turn(Item::Archives, true, cx))
        } else {
            crate::settings_view::switch(("qs", item as usize), p, on, move |window, cx| {
                turn(item, !on, cx);
                window.refresh();
            })
        };
        grid = grid.child(
            h_flex()
                .gap_3()
                .py_1p5()
                .items_center()
                .min_w_0()
                .child(Icon::new(icon).size(icon::MD).text_color(if on { p.accent } else { p.text_secondary }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().text_color(p.text).child(title))
                        .child(div().text_xs().text_color(p.text_tertiary).child(line)),
                )
                .child(control),
        );
    }
    home_card(p)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(L::Wand).size(icon::MD).text_color(p.accent))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(t!("Hızlı kurulum")))
                .child(div().text_xs().text_color(p.text_tertiary).child(format!("{done} / {}", items.len())))
                .child(div().flex_1())
                .child(
                    div()
                        .id("qs-close")
                        .p_1()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|st| st.bg(p.hover))
                        .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kapat; Ayarlar › Genel'den yeniden açılır"), cx))
                        .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                        .on_click(|_, _, cx| settings::update(cx, |s| s.quick_setup_closed = true)),
                ),
        )
        .child(div().text_xs().text_color(p.text_secondary).child(t!(
            "rustyfiles'tan en iyi şekilde yararlanmak için önerilenler. Hiçbiri siz açmadan açılmaz; hepsi Ayarlar'dan geri alınır."
        )))
        .child(grid)
        .into_any_element()
}

impl Tip {
    fn texts(self) -> (L, &'static str, &'static str) {
        match self {
            Tip::FileManager => (L::AppWindow, t!("Win+E ve masaüstündeki klasörler hâlâ Explorer'ı açıyor. rustyfiles'ta açılsınlar mı?"), t!("Aç")),
            Tip::CatchExplorer => (
                L::ExternalLink,
                t!("Bazı programlar Explorer'ı kendileri açıyor. O pencereler de rustyfiles'ta açılsın mı?"),
                t!("Aç"),
            ),
            Tip::Archives => (
                L::FileArchive,
                t!("Arşivler çift tıklayınca da rustyfiles'ta açılabilir: Windows'un sayfasında rustyfiles'ı seçin."),
                t!("Seç"),
            ),
            Tip::Admin => (
                L::ShieldCheck,
                t!("Bu sabit diskte Disk kullanımı çok daha hızlı çıkabilir. Yönetici izni gereken özellikleri açarsanız Windows bir kez sorar."),
                t!("Aç"),
            ),
            Tip::Dock => (L::PanelBottom, t!("rustyfiles Dock'unu denemek ister misiniz? Görev çubuğunun yerine geçer, tek anahtarla kapanır."), t!("Dene")),
            Tip::Background => (
                L::Zap,
                t!("Arka planda çalışma kapalı, bu yüzden rustyfiles her pencerede sıfırdan başlıyor. Açarsanız klasörler birkaç kat hızlı açılır."),
                t!("Aç"),
            ),
        }
    }

    fn take(self, cx: &mut App) {
        match self {
            Tip::FileManager => turn(Item::FileManager, true, cx),
            Tip::CatchExplorer => turn(Item::CatchExplorer, true, cx),
            Tip::Archives => turn(Item::Archives, true, cx),
            Tip::Admin => turn(Item::Admin, true, cx),
            Tip::Dock => turn(Item::Dock, true, cx),
            Tip::Background => turn(Item::Background, true, cx),
        }
    }
}

/// Something on screen showed that a tip would help (an archive browsed here, a hard disk walked without the helper).
pub fn wanted(t: Tip, cx: &mut App) {
    let s = cx.global::<Settings>();
    if s.tips_off || s.tips_done.iter().any(|d| d == t.key()) || s.tips_waiting.iter().any(|w| w == t.key()) {
        return;
    }
    settings::update(cx, |s| note_wanted(t, s));
}

/// The tip's strip at the window's foot, when one is due.
pub fn strip(p: &Palette, busy: bool, cx: &mut App) -> Option<AnyElement> {
    let p = *p;
    // Disk usage walked a hard disk the helper would have read (admin_helper::fast_tree)
    if crate::admin_helper::WOULD_HELP.swap(false, Relaxed) {
        cx.defer(|cx| wanted(Tip::Admin, cx));
    }
    let s = cx.global::<Settings>();
    let facts = Facts {
        now_ms: chrono::Utc::now().timestamp_millis(),
        file_manager: crate::DEFAULT_FM.load(Relaxed),
        admin: crate::admin_helper::ON.load(Relaxed),
        busy,
        other_strip: crate::installer::star_due(s) || crate::installer::donate_due(s),
    };
    let tip = due(s, &facts)?;
    let (icon, text, yes) = tip.texts();
    let answer = move |id: &'static str, label: &'static str, take: bool| {
        div()
            .id(id)
            .px_2()
            .py_0p5()
            .flex_shrink_0()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .when(take, |d| d.text_color(p.accent))
            .hover(|st| st.bg(p.hover))
            .child(label)
            .on_click(move |_, _, cx| {
                if take {
                    tip.take(cx);
                }
                let now = chrono::Utc::now().timestamp_millis();
                settings::update(cx, |s| answered(tip, s, now));
            })
    };
    Some(
        h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(p.divider)
            .text_xs()
            .text_color(p.text_secondary)
            .child(Icon::new(icon).size(icon::XS).text_color(p.accent))
            .child(div().flex_1().min_w_0().child(text))
            .child(answer("tip-yes", yes, true))
            .child(answer("tip-no", t!("Hayır"), false))
            .into_any_element(),
    )
}
