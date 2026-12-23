//! Settings page (Location::Settings), laid out like Files: a navigation column on the left,
//! one page of cards on the right. Every card is one setting: icon, title, optional
//! description, and its control (a switch, a drop-down that opens our Acrylic menu, buttons) —
//! or an expander with child settings.

use crate::settings_find::{FIND_PEAK, FIND_PULSES, FIND_PULSE_MS, find_mark_for, pulse_opacity};
use std::collections::HashSet;
use std::path::PathBuf;

use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::tokens::{self, space, typography};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
#[cfg(windows)]
use gpui_platform_windows::hybrid;
#[cfg(target_os = "linux")]
use crate::gpui_platform_windows::hybrid;

use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::select_box::{Choice, select_box};
use crate::i18n::Lang;
use crate::settings::{
    self, AnimPref, BackdropPref, ClickPref, DatePref, DefaultView, DeletePref, DialogPlacement, FolderAnimPref, IconThemePref, IdePref, PlaceholderIconsPref,
    ProgramCommands, RendererPref, Settings, StartupPref, ThemePref,
};
use crate::settings_nav::{self as nav, Cat, Place, Sub};
use crate::t;
use crate::look::config::LookSettings;
use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    General,
    Appearance,
    Dock,
    Desktop,
    Layout,
    Files,
    FileTypes,
    Actions,
    Tags,
    Look,
    Ferry,
    Search,
    Addons,
    Advanced,
    Speed,
    Organizer,
    About,
}

const PAGES: [(Page, L, &str); 17] = [
    (Page::General, L::Settings, "Genel"),
    (Page::Appearance, L::Palette, "Görünüm"),
    (Page::Dock, L::PanelBottom, "Dock"),
    (Page::Desktop, L::Monitor, "Masaüstü"),
    (Page::Layout, L::LayoutGrid, "Sayfa düzeni"),
    (Page::Files, L::Folder, "Dosyalar ve klasörler"),
    (Page::FileTypes, L::FileType, "Dosya türleri"),
    (Page::Actions, L::Keyboard, "Eylemler"),
    (Page::Tags, L::Tag, "Etiketler"),
    (Page::Look, L::Eye, "DirectLook"),
    (Page::Search, L::Search, "HyperSearch"),
    (Page::Ferry, L::Send, "Ferry"),
    (Page::Addons, L::Package, "Eklenti mağazası"),
    (Page::Advanced, L::Wrench, "Gelişmiş"),
    (Page::Speed, L::Gauge, "Hız testi"),
    (Page::Organizer, L::WandSparkles, "Dosya düzenleyici"),
    (Page::About, L::Info, "Hakkında"),
];

/// The pages that are experimental: marked with a small "Deneysel" pill in the page list and "(deneysel)" in their title. The mark is
/// NOT part of the page name in [`PAGES`], so the search and the translations still know the pages as "Dock" and "Masaüstü".
fn experimental(page: Page) -> bool {
    // (the Dock and the desktop are no longer experimental since 1.0.7)
    matches!(page, Page::Ferry)
}

/// The heading of a page: its name, and "(deneysel)" after it for an experimental page.
fn page_title(page: Page, name: &str) -> String {
    if experimental(page) { format!("{name} ({})", t!("deneysel")) } else { name.to_string() }
}

/// The quiet pill next to an experimental page's name in the page list (the same for every such page).
pub(crate) fn experimental_pill(p: &Palette) -> Div {
    div().flex_shrink_0().whitespace_nowrap().px(px(6.)).py(px(1.)).rounded_full().border_1().border_color(p.border).text_size(px(10.)).text_color(p.text_secondary).child(t!("Deneysel"))
}

/// Which page is shown and which expanders are open (kept while the app runs).
struct Ui {
    /// Where Settings stands: a category, and a sub-page in it or its list of cards (`settings_nav`).
    at: Place,
    /// The search box's text at the last paint (Back needs to know whether the results are on screen).
    query_now: String,
    /// The query a search result was picked for: its page is shown with the query kept in the box (D1268); Back, or a change of
    /// the query, shows the results again.
    result_for: Option<String>,
    open: HashSet<&'static str>,
    /// The search box above the pages (made at the first draw: it needs a window).
    search: Option<Entity<rf_ui::input::InputState>>,
    /// One focus handle per HyperGlass slider (made at the first draw, kept so the arrow keys have something to be focused on).
    hg_focus: Vec<FocusHandle>,
    /// How wide the Settings pane was at its last paint, logical px (0: not painted yet). The list of pages is drawn as a strip of
    /// icons when the pane is narrow ([`nav_is_strip`]).
    pane_w: f32,
}
impl Global for Ui {}

/// The pane's width under which the list of pages is a strip of icons, and the widths of the list in its two forms.
const NAV_STRIP_BELOW: f32 = 640.0;
const NAV_W: f32 = 232.0;
const NAV_STRIP_W: f32 = 60.0;

/// Whether the list of pages is drawn as a strip of icons: the pane is narrow, and the full list (232 px) would leave the settings
/// themselves a column too thin to read (the user's pictures: the app's sidebar and this list took 464 px of a 736 px window, and the
/// settings had 200). A pane that has not been measured yet gets the full list.
pub(crate) fn nav_is_strip(pane_w: f32) -> bool {
    pane_w > 0.0 && pane_w < NAV_STRIP_BELOW
}

fn ui(cx: &mut App) -> &mut Ui {
    if !cx.has_global::<Ui>() {
        cx.set_global(Ui { at: Place::sub(Sub::GeneralLanguage), query_now: String::new(), result_for: None, open: HashSet::new(), search: None, hg_focus: Vec::new(), pane_w: 0.0 });
    }
    cx.global_mut::<Ui>()
}

/// How wide the settings of the page shown are (the pane without the list of pages), logical px; 0 before the first paint. The store
/// page chooses how many cards go in a row by it.
pub(crate) fn content_width(cx: &mut App) -> f32 {
    let w = ui(cx).pane_w;
    if w <= 0.0 { 0.0 } else { w - if nav_is_strip(w) { NAV_STRIP_W } else { NAV_W } - 44.0 }
}

/// A setting found while every page is built for the search: its texts and where it is.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    title: String,
    desc: Option<String>,
    sub: Sub,
    /// The expander it is inside (opened when the result is picked).
    expander: Option<&'static str>,
}

thread_local! {
    /// Some while the pages are being built to list their settings (see [`collect`]).
    static COLLECT: std::cell::RefCell<Option<Vec<Found>>> = const { std::cell::RefCell::new(None) };
    static COLLECT_AT: std::cell::Cell<(Sub, Option<&'static str>)> = const { std::cell::Cell::new((Sub::GeneralLanguage, None)) };
}

thread_local! {
    /// The setting a search result was picked for (issue 126): its row is marked, and the page is scrolled to it once.
    static FIND: std::cell::RefCell<Option<FindTarget>> = const { std::cell::RefCell::new(None) };
    /// The settings page's scroll, for that one scroll (set by every [`render`]).
    /// How many settings were picked from the search so far (names each pick's pulse).
    static FIND_PICKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PAGE_SCROLL: std::cell::RefCell<Option<ScrollHandle>> = const { std::cell::RefCell::new(None) };
    /// Last painted scroll offset of the Settings page, to dismiss an open dropdown popup when the page scrolls.
    static SETTINGS_SCROLL_Y: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

struct FindTarget {
    title: String,
    scrolled: bool,
    /// Which pick this is: a second pick while the first still pulses restarts the pulse on its row (and its timer ends only its own).
    generation: u64,
}

thread_local! {
    /// The descriptions opened in full by a click (their settings' titles). Cleared when another page is opened: a page shows its
    /// long descriptions shortened again.
    static DESC_OPEN: std::cell::RefCell<HashSet<String>> = std::cell::RefCell::new(HashSet::new());
}

/// A description this long or shorter is shown whole; a longer one is cut between `DESC_CUT_FROM` and here (the user, 2026-12-07:
/// "the descriptions should not take so much room", with a reasonable and somewhat flexible character limit rather than one line).
const DESC_FULL: usize = 160;
const DESC_CUT_FROM: usize = 120;
/// Less than this would be hidden: the whole text is shown (a click for a few words is not worth it).
const DESC_HIDDEN_MIN: usize = 40;

/// Where a long description is cut, as the length in bytes of the part shown (on a character boundary); `None`: shown whole. At the
/// last sentence end between the 120th and the 160th character, else at the last space there, else at the 160th character.
pub(crate) fn desc_cut(text: &str) -> Option<usize> {
    let mut sentence = None;
    let mut space = None;
    let mut punctuation = false;
    let mut limit = None;
    for (i, (byte, c)) in text.char_indices().enumerate() {
        if i >= DESC_CUT_FROM && c.is_whitespace() {
            if punctuation { sentence = Some(byte); }
            space = Some(byte);
        }
        if i == DESC_FULL {
            limit = Some(byte);
            break;
        }
        punctuation = matches!(c, '.' | '!' | '?');
    }
    let byte = sentence.or(space).unwrap_or(limit?);
    text[byte..].chars().nth(DESC_HIDDEN_MIN - 1).map(|_| byte)
}

/// The shown part of a cut description: `…` after it when the cut is inside a sentence; none after a full stop (the "More" after it
/// says there is more).
fn desc_short(text: &str, at: usize) -> String {
    let part = text[..at].trim_end();
    if part.ends_with(['.', '!', '?']) { part.to_string() } else { format!("{part}…") }
}

/// The settings whose description is a warning that must stay whole (what the switch does to Windows' sign-in or asks the
/// administrator for).
fn never_cut(title: &str) -> bool {
    [t!("Yönetici izni gereken özellikler"), t!("Windows kabuğu olarak rustyfiles (deneysel)")].contains(&title)
}

/// The inline link is part of the same selectable string as the path or
/// description before it. No punctuation needs quoting, even in a file name.
fn disclosure(desc: &str, at: usize, open: bool, label: &str) -> (SharedString, usize) {
    let mut shown = if open { desc.to_string() } else { desc_short(desc, at) };
    shown.push(' ');
    let link = shown.len();
    shown.push_str(label);
    (shown.into(), link)
}

#[derive(::gpui::IntoElement)]
struct Description {
    title: SharedString,
    desc: SharedString,
    cut: usize,
    link: Hsla,
}

struct Measured {
    source: SharedString,
    width: Pixels,
    style: TextStyle,
    size: Pixels,
    fits: bool,
    shown: Option<(bool, &'static str, SharedString, usize)>,
}

impl RenderOnce for Description {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        use rf_ui::selection::SelectableText;
        let Self { title, desc, cut, link } = self;
        let found = FIND.with(|f| f.borrow().as_ref().is_some_and(|t| t.title == title.as_str()));
        let open = DESC_OPEN.with(|o| o.borrow().contains(title.as_str()));
        let label = if open { t!("Daha az") } else { t!("Devamı") };
        let (measure, shown) = window.with_global_id(title.clone().into(), |id, window| {
            window.with_element_state_mut(id, |slot: &mut Option<std::rc::Rc<std::cell::RefCell<Measured>>>, _| {
                let measure = slot.get_or_insert_with(|| std::rc::Rc::new(std::cell::RefCell::new(Measured {
                    source: desc.clone(), width: px(0.), style: TextStyle::default(), size: px(0.), fits: false, shown: None,
                })));
                let mut m = measure.borrow_mut();
                if m.source != desc {
                    m.source = desc.clone();
                    m.size = px(0.);
                    m.shown = None;
                }
                let shown = if found || m.fits { None } else {
                    if m.shown.as_ref().is_none_or(|(was, last, ..)| *was != open || *last != label) {
                        let (text, start) = disclosure(&desc, cut, open, label);
                        m.shown = Some((open, label, text, start));
                    }
                    m.shown.as_ref().map(|(_, _, text, start)| (text.clone(), *start))
                };
                (measure.clone(), shown)
            })
        });
        let probe = canvas(move |bounds, window, _| {
            let style = window.text_style();
            let size = style.font_size.to_pixels(window.rem_size());
            let mut m = measure.borrow_mut();
            if m.width == bounds.size.width && m.size == size && m.style == style { return; }
            m.width = bounds.size.width;
            m.size = size;
            m.style = style;
            let fits = window.text_system().shape_text(m.source.clone(), size, &[m.style.to_run(m.source.len())], Some(m.width), None)
                .is_ok_and(|lines| lines.iter().map(|l| l.row_count()).sum::<usize>() <= 2);
            if m.fits != fits {
                m.fits = fits;
                window.request_animation_frame();
            }
        }, |_, _, _, _| {}).absolute().size_full();
        let row = div().id(title.clone()).relative().child(probe);
        let Some((shown, start)) = shown else {
            return row.child(SelectableText::new("description", desc));
        };
        row.cursor_pointer()
            .on_click(move |ev, window, cx| {
                // A drag or double click selects text without folding the description
                // or invoking an expander around it. The layer ended the drag in capture (#1518).
                cx.stop_propagation();
                if let ClickEvent::Mouse(m) = ev {
                    let moved = m.up.position - m.down.position;
                    if tokens::selection::dragged(moved) || m.up.click_count > 1 || m.down.modifiers.shift { return; }
                }
                if matches!(ev, ClickEvent::Touch(t) if t.long_press) { return; }
                desc_toggle(&title);
                window.refresh();
            })
            .child(SelectableText::new("description", shown).link_from(start, link))
    }
}

/// Warnings and search results stay whole. Short descriptions need no measurement state.
fn desc_view(p: &Palette, title: SharedString, desc: SharedString) -> AnyElement {
    let text = typography::CAPTION.apply(div()).text_color(p.text_secondary).whitespace_normal();
    if let Some(cut) = desc_cut(&desc).filter(|_| !never_cut(&title)) {
        text.child(Description { title, desc, cut, link: p.text }).into_any_element()
    } else {
        text.child(rf_ui::selection::SelectableText::new(title, desc)).into_any_element()
    }
}

/// Opens a shortened description whole, or shortens it again.
fn desc_toggle(title: &str) {
    DESC_OPEN.with(|o| {
        let mut o = o.borrow_mut();
        if !o.remove(title) {
            o.insert(title.to_string());
        }
    });
}

/// A setting's row as drawn: when a search result was picked for it, with a soft accent wash, and the page scrolled (at its first paint)
/// so that the row stands near the top.
pub(crate) fn found_mark<E: Styled + ParentElement>(title: &str, p: &Palette, row: E) -> E {
    if collecting() {
        return row;
    }
    let Some(generation) = FIND.with(|f| f.borrow().as_ref().filter(|t| t.title == title).map(|t| t.generation)) else {
        return row;
    };
    // the wash over the row (not its own background: the rows under it keep theirs): steady with animations off, else pulsing; one
    // animation per pick, so a pick made while another runs starts the pulse over
    let wash = div().absolute().inset_0().rounded(theme::RADIUS);
    let wash = if crate::settings::animations() {
        let accent = p.accent;
        wash.with_animation(
            ElementId::Name(format!("find-pulse-{generation}").into()),
            Animation::new(std::time::Duration::from_millis(FIND_PULSE_MS * FIND_PULSES as u64)),
            move |el, t| {
                let o = pulse_opacity(t);
                el.bg(accent.opacity(o)).border_1().border_color(accent.opacity((o * 2.5).min(1.0)))
            },
        )
        .into_any_element()
    } else {
        wash.bg(p.accent.opacity(FIND_PEAK)).into_any_element()
    };
    row.relative().rounded(theme::RADIUS).child(wash).child(
        canvas(
            |_, _, _| (),
            |bounds, _, window, _| {
                let first = FIND.with(|f| f.borrow_mut().as_mut().is_some_and(|t| !std::mem::replace(&mut t.scrolled, true)));
                if let (true, Some(scroll)) = (first, PAGE_SCROLL.with(|s| s.borrow().clone())) {
                    let (view, offset) = (scroll.bounds(), scroll.offset());
                    let y = offset.y - (bounds.top() - view.top() - px(24.));
                    scroll.set_offset(point(offset.x, y.min(px(0.))));
                    window.refresh();
                }
            },
        )
        .absolute()
        .size_full(),
    )
}

pub(crate) fn collecting() -> bool {
    COLLECT.with(|c| c.borrow().is_some())
}

/// Notes a setting's texts (the card and row builders call it; a no-op outside a search).
fn note_setting(title: &str, desc: Option<&str>) {
    COLLECT.with(|c| {
        if let Some(list) = c.borrow_mut().as_mut() {
            let (sub, expander) = COLLECT_AT.with(|a| a.get());
            list.push(Found { title: title.to_string(), desc: desc.map(str::to_string), sub, expander });
        }
    });
}

/// The words people use for a setting when they ask for it (on Discord and GitHub, December 2026) that its own title and description
/// do not hold: the search finds the setting by them too, in English and in Turkish. Keyed by the setting's title (its Turkish
/// source text, as drawn); a test checks that every title still exists.
const SEARCH_WORDS: &[(&str, &str)] = &[
    ("Güncelleme kanalı", "update channel stable canary nightly beta test builds prerelease güncelleme kanal beta test"),
    ("Arka plan malzemesi", "glass transparent see-through blur acrylic mica solid screenshot screen sharing cam şeffaf saydam bulanık ekran görüntüsü paylaşım"),
    ("Açılır menü malzemesi", "glass transparent blur right-click context menu cam şeffaf saydam sağ tık"),
    ("Düz arka plan", "glass transparent see-through blur opaque taskbar screenshot screen sharing cam şeffaf saydam bulanık görev çubuğu ekran görüntüsü"),
    ("Simge büyütme", "zoom magnify hover grow bigger animation icons taskbar yakınlaştır büyüt büyüme hover animasyon simge görev çubuğu"),
    ("Pencere büyütüldüğünde dock'u incelt", "zoom grow hover bigger smaller shrink taskbar animation maximized büyüme küçülme görev çubuğu animasyon"),
    ("Windows görev çubuğu tamamen gizli kalsın", "taskbar slides pops up auto-hide autohide windows taskbar shows görev çubuğu otomatik gizle çıkıyor beliriyor"),
    ("Dock'u otomatik gizle", "taskbar auto-hide autohide hide görev çubuğu otomatik gizle sakla"),
    ("Dock boyutu", "size bigger smaller icons tray scale boyut büyük küçük simge tepsi"),
    ("Sıkışık tepsi", "tray icons spacing system tray notification area tepsi simge aralık bildirim alanı"),
    ("Windows Görev Yöneticisi yerine HyperTask'ı aç", "task manager taskmgr ctrl shift esc görev yöneticisi"),
    ("Ctrl+Shift+Esc HyperTask'i açsın", "task manager taskmgr ctrl shift esc shortcut keyboard görev yöneticisi kısayol tuş"),
    ("Klasör boyutlarını hesapla", "folder size sizes size column klasör boyutu boyut sütunu"),
    ("Küçük resimleri göster", "thumbnails previews pictures images önizleme resim görsel"),
    ("Boşluk QuickLook'u açsın", "space spacebar preview quick look boşluk tuşu önizleme"),
    ("Sağ tık menüsünde her zaman tüm komutlar", "right-click context menu missing commands shift create shortcut sağ tık eksik komut kısayol oluştur"),
    ("Animasyonlar", "animation motion effects reduce animasyon hareket efekt"),
    ("Hızlı dosya işlemleri", "copy move speed slow stuck engine kopyala taşı hız yavaş takılıyor motor"),
    ("Başka yerden açılan klasörler", "new tab new window separate windows open folder tabs explorer win+e double click desktop yeni sekme yeni pencere ayrı pencere klasör aç sekmeler masaüstü"),
    ("Varsayılan dosya yöneticisi olarak ayarla", "default file explorer win+e replace explorer open folders varsayılan dosya gezgini explorer yerine"),
    ("Explorer'da açılan klasör pencereleri", "file explorer windows replace explorer catch dosya gezgini explorer yerine"),
    ("Windows kabuğu olarak rustyfiles (deneysel)", "shell explorer.exe replace explorer desktop taskbar start menu kabuk masaüstü görev çubuğu başlat"),
    ("Pencere kapatılınca arka planda çalışmaya devam et", "background tray fast start win+e speed arka plan tepsi hızlı açılış"),
    ("Windows başladığında rustyfiles'ı aç", "startup autostart boot sign in başlangıç otomatik başlat açılış"),
    ("Oturum açıldığında rustyfiles'ı aç", "startup autostart boot sign in login başlangıç otomatik başlat açılış"),
    ("Güncellemeden sonra yenilikleri göster", "whats new changelog release notes update tab page yenilikler sürüm notları güncelleme sekme"),
    ("Masaüstüne kar yağsın", "snow falling desktop wallpaper new year christmas winter flakes kar masaüstü yılbaşı снег рабочий стол новый год снежинки"),
    ("Kar tanesi sayısı", "snow flakes amount density many thick kar yoğunluk снег снежинки количество густота плотность"),
    ("Kar tanesi boyutu", "snow flake size big small kar büyüklük снег размер снежинок крупные мелкие"),
    ("Düşme hızı", "snow falling speed fast slow kar hız снег скорость падения быстро медленно"),
    ("Yana salınım", "snow sway wind sideways drift kar rüzgar снег ветер качание вбок"),
    ("Ses simgesine sağ tık menüyü açsın", "sound volume right click menu output devices speakers mixer ses sağ tık menü çıkış aygıtı hoparlör karıştırıcı"),
    ("Yeniden başlat ve kapat sormadan çalışsın", "shutdown power confirm confirmation restart yeniden başlat kapat onay"),
];

/// [`SEARCH_WORDS`] of a setting by its title as drawn, in whatever language is active ("" when it has none).
fn search_words(title: &str) -> &'static str {
    SEARCH_WORDS.iter().find(|(t, _)| *t == title || crate::i18n::t(t) == title).map_or("", |(_, w)| w)
}

/// The settings whose title, description or [`SEARCH_WORDS`] have every word of `query` (case-insensitive). The name and blurb of
/// the sub-page a setting lives on count too (issue 3448): "HyperMouse" and "hyper mouse" find that page's settings although
/// neither setting spells the page's name, and "Scrolling and mouse" finds the one setting on that page.
///
/// The settings that have the words themselves (title, description, search words) come first, then those found only through their
/// page's name or blurb (issue 4694: "weather" listed the whole "Start, search, weather" page in page order, the weather city at the
/// bottom). Each part keeps the pages' order.
fn matching(all: Vec<Found>, query: &str) -> Vec<Found> {
    let words: Vec<String> = query.split_whitespace().map(rf_core::entry::fold_case).collect();
    let own_match = |f: &Found| {
        let desc = f.desc.as_deref().unwrap_or("");
        let english = [crate::i18n::english_of(&f.title), crate::i18n::english_of(desc)];
        let text = rf_core::entry::fold_case(&format!("{} {} {} {}", f.title, desc, english.iter().flatten().copied().collect::<Vec<_>>().join(" "), search_words(&f.title)));
        words.iter().all(|w| text.contains(w.as_str()))
    };
    let mut found = matching_any(all, &words);
    // (a stable sort: each part stays in the pages' order)
    found.sort_by_key(|f| !own_match(f));
    found
}

/// [`matching`] before the order: every setting the words find, its page's name included.
fn matching_any(all: Vec<Found>, words: &[String]) -> Vec<Found> {
    let mut seen = HashSet::new();
    all.into_iter()
        .filter(|f| {
            // (the English name too, in any other language: issue 381, a setting known from an English issue or changelog)
            let desc = f.desc.as_deref().unwrap_or("");
            let info = nav::info(f.sub);
            let page = [info.name, info.shown_name(), crate::i18n::t(info.shown_name()), info.blurb, crate::i18n::t(info.blurb)];
            let english = [crate::i18n::english_of(&f.title), crate::i18n::english_of(desc), crate::i18n::english_of(info.name), crate::i18n::english_of(info.shown_name()), crate::i18n::english_of(info.blurb)];
            let text = rf_core::entry::fold_case(&format!("{} {} {} {} {}", f.title, desc, page.join(" "), english.iter().flatten().copied().collect::<Vec<_>>().join(" "), search_words(&f.title)));
            !words.is_empty() && words.iter().all(|w| text.contains(w.as_str()))
        })
        // (a setting drawn twice on a page is one result)
        .filter(|f| seen.insert((f.title.clone(), f.sub)))
        // (not one on a page this system leaves out: the Dock's on Linux)
        .filter(|f| nav::on_this_system(f.sub))
        .collect()
}

/// Every setting of every page: the pages are built once with the builders noting their texts.
fn collect(p: &Palette, s: &Settings, cx: &mut App) -> Vec<Found> {
    COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
    // every old page once: its marks say which sub-page each row is noted under
    for (page, _, _) in PAGES {
        let _ = page_parts(page, p, s, cx);
    }
    COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default()
}

/// The old flat page a sub-page is the home of (`nav::from_old`'s other way): its experimental mark and Ferry's "seen" come from it.
fn old_page_of(sub: Sub) -> Option<Page> {
    PAGES.iter().map(|x| x.0).find(|&pg| nav::from_old(pg).sub == Some(sub))
}

thread_local! {
    /// The sub-page whose rows a page function is making now (`part_at`): a heading that only repeats its name is left out.
    static CURRENT_PART: std::cell::Cell<Option<Sub>> = const { std::cell::Cell::new(None) };
}

/// Whether a page's old heading only repeats the name of the sub-page it is on now ("Sağ tık menüsü" on Sağ tık menüsü, "SOL ADA" on
/// "Dock: sol ada"): one name is a part of the other, case aside.
fn heading_repeats(heading: &str, sub_name: &str) -> bool {
    let (h, n) = (rf_core::entry::fold_case(heading), rf_core::entry::fold_case(sub_name));
    !h.is_empty() && (n.contains(&h) || h.contains(&n))
}

thread_local! {
    /// The marks of the page being built (`part_at`): from this row of its list on, the rows are this sub-page's.
    static PARTS: std::cell::RefCell<Vec<(usize, Sub)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// From row `len` of a page function's list on, its rows are `sub`'s; the search notes the rows made from here on there too.
pub(crate) fn part_at(len: usize, sub: Sub) {
    PARTS.with(|x| x.borrow_mut().push((len, sub)));
    CURRENT_PART.with(|c| c.set(Some(sub)));
    note_as(sub);
}

/// The rows made from here on are noted by the search under `sub` (a row made before it is put into its page's list).
pub(crate) fn note_as(sub: Sub) {
    if collecting() {
        COLLECT_AT.with(|a| a.set((sub, None)));
    }
}

/// The old pages that give rows to sub-pages, and to which (in the order a sub-page shows rows from several pages). A page not in
/// the list gives all its rows to its own sub-page (`nav::from_old`).
const SOURCES: &[(Page, &[Sub])] = &[
    (Page::General, &[Sub::GeneralLanguage, Sub::GeneralStartup, Sub::Tabs, Sub::ContextMenu, Sub::TwinPane, Sub::Scrolling, Sub::HyperMouse, Sub::Shortcuts, Sub::GeneralSeasonal]),
    (Page::Files, &[Sub::FilesView, Sub::FilesBehaviour, Sub::FilesDelete, Sub::FilesArchives, Sub::FilesCopy, Sub::FileSearch, Sub::GeneralLanguage, Sub::FilesSizes, Sub::AppearanceSidebar, Sub::Aliases]),
    (Page::Appearance, &[Sub::AppearanceTheme, Sub::AppearanceWindow, Sub::Tabs, Sub::AppearanceBars, Sub::AppearanceSidebar, Sub::FilesView, Sub::FilesPreview, Sub::AppearanceHome]),
    (Page::Advanced, &[Sub::FilesArchives, Sub::GeneralBackup, Sub::GeneralStartup, Sub::GeneralOps, Sub::FilesCopy, Sub::FilesDelete, Sub::Performance, Sub::Integration, Sub::Admin, Sub::ContextMenu, Sub::Diagnostics, Sub::Developer]),
    (Page::Look, &[Sub::LookWindow, Sub::LookContent, Sub::LookTypes]),
    (Page::Dock, &[Sub::DockGeneral, Sub::DockLeft, Sub::DockMiddle, Sub::DockRight]),
];

/// The subs an old page gives rows to.
fn sources_of(page: Page) -> Vec<Sub> {
    SOURCES.iter().find(|x| x.0 == page).map_or_else(|| nav::from_old(page).sub.into_iter().collect(), |x| x.1.to_vec())
}

/// An old page's rows, cut at its marks into the parts of its sub-pages (in the page's order; a sub-page may have several parts).
fn page_parts(page: Page, p: &Palette, s: &Settings, cx: &mut App) -> Vec<(Sub, Vec<AnyElement>)> {
    let home = nav::from_old(page).sub.unwrap_or(Sub::GeneralLanguage);
    PARTS.with(|x| x.borrow_mut().clear());
    CURRENT_PART.with(|c| c.set(Some(home)));
    note_as(home);
    let rows = build_page(page, p, s, cx);
    CURRENT_PART.with(|c| c.set(None));
    let marks = PARTS.with(|x| std::mem::take(&mut *x.borrow_mut()));
    let mut parts: Vec<(Sub, Vec<AnyElement>)> = vec![(home, Vec::new())];
    let mut next = marks.into_iter().peekable();
    for (i, row) in rows.into_iter().enumerate() {
        while next.peek().is_some_and(|m| m.0 <= i) {
            let (_, sub) = next.next().unwrap();
            parts.push((sub, Vec::new()));
        }
        parts.last_mut().unwrap().1.push(row);
    }
    parts
}

/// A sub-page's settings: its parts of every old page that gives it rows.
fn build_sub(sub: Sub, p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for page in PAGES.iter().map(|x| x.0).filter(|&pg| sources_of(pg).contains(&sub)) {
        for (part, rows) in page_parts(page, p, s, cx) {
            if part == sub {
                out.extend(rows);
            }
        }
    }
    out
}

/// Whether a sub-page is experimental (marked in its title and on its card).
fn experimental_sub(sub: Sub) -> bool {
    old_page_of(sub).is_some_and(experimental)
}

fn build_page(page: Page, p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    match page {
        Page::General => general(p, s, cx),
        Page::Appearance => appearance(p, s, cx),
        Page::Dock => {
            let size = crate::dock::size_slider::control(p, s, cx);
            let side = crate::dock::side_card::card(p, s, cx);
            let opacity = crate::dock_page::opacity_slider(p, s, cx);
            // a part of the dock that could not start tells the page so (a look in the background; not while the search builds pages)
            if !collecting() {
                crate::dock::parts_status::poll(cx);
            }
            // (the weather-from-position card is part of the page, directly under the weather city's row: `dock_page::page`)
            crate::dock_page::page(p, s, Some(size), Some(side), Some(opacity))
        }
        Page::Desktop => crate::desktop_page::page(p, s),
        Page::Layout => layout(p, s, cx),
        Page::Files => files(p, s, cx),
        Page::FileTypes => crate::open_rules_page::page(p, s),
        Page::Actions => actions(p, s, cx),
        Page::Tags => tags(p, cx),
        Page::Look => look(p, s, cx),
        Page::Ferry => crate::ferry::page(p, s, cx),
        Page::Search => quick_search_cards(p, s, cx),
        Page::Addons => crate::addons_page::page(p, cx),
        // the developer tools are a part of Gelişmiş (they had a page of their own)
        Page::Advanced => {
            let mut v = advanced(p, s, cx);
            part_at(v.len(), Sub::Developer);
            v.push(section(p, t!("Geliştirici araçları")));
            v.extend(dev(p, s, cx));
            v
        }
        Page::Speed => crate::bench_view::page(p, cx),
        Page::Organizer => crate::organizer::page::page(p, cx),
        Page::About => about(p, cx),
    }
}

/// The message a second launch with `--settings=<page>` sends to the running copy: this, then the page's name.
pub const OPEN_PAGE_PREFIX: &str = "rustyfiles-settings-page:";

/// The page `--settings=<name>` asks for (an unknown name: DirectLook's, what the argument was first made for).
pub fn page_from_arg(name: &str) -> Page {
    match name {
        "speed" => Page::Speed,
        "general" => Page::General,
        "appearance" => Page::Appearance,
        "dock" => Page::Dock,
        "filetypes" => Page::FileTypes,
        "hypersearch" => Page::Search,
        "advanced" => Page::Advanced,
        "addons" => Page::Addons,
        "about" => Page::About,
        _ => Page::Look,
    }
}

pub fn open_page(page: Page, cx: &mut App) {
    open_place(nav::from_old(page), cx);
}

#[cfg(windows)]
pub(crate) fn open_addons(window: &mut Window, cx: &mut App) {
    open_page(Page::Addons, cx);
    if let Some(search) = ui(cx).search.clone() {
        search.update(cx, |s, cx| s.set_value("", window, cx));
    }
    PAGE_SCROLL.with(|s| {
        if let Some(scroll) = s.borrow().as_ref() {
            scroll.set_offset(Point::default());
        }
    });
}

/// Opens a place of Settings. A category with one sub-page opens that sub-page (it has no list of cards).
pub fn open_place(place: Place, cx: &mut App) {
    let subs = nav::subs(place.cat);
    let place = match place.sub {
        // (a page this system leaves out, asked for by `--settings=dock` or a notice: its category instead)
        Some(sub) if !nav::on_this_system(sub) && subs.len() == 1 => Place::sub(subs[0].sub),
        Some(sub) if !nav::on_this_system(sub) => Place::cat(place.cat),
        None if subs.len() == 1 => Place::sub(subs[0].sub),
        _ => place,
    };
    if ui(cx).at != place {
        DESC_OPEN.with(|o| o.borrow_mut().clear());
        // Each page starts at its top (issue 335: the page picked next stood where the last one had been scrolled to). A setting
        // picked from the search is scrolled to afterwards, at its first paint.
        PAGE_SCROLL.with(|s| {
            if let Some(scroll) = s.borrow().as_ref() {
                scroll.set_offset(Point::default());
            }
        });
    }
    ui(cx).at = place;
}

/// Whether Settings shows a page (else the search's results): no query, or a result picked for this very query.
fn shows_page(query: &str, result_for: Option<&str>) -> bool {
    query.is_empty() || result_for == Some(query)
}

/// What Back does in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackStep {
    /// From a page opened from the search back to its results.
    Results,
    /// One level up (a sub-page to its category's cards).
    To(Place),
    /// Out of Settings: the tab's own Back (the results themselves are on screen, or Settings is at its top).
    Leave,
}

fn back_step(query: &str, result_for: Option<&str>, at: Place) -> BackStep {
    if !query.is_empty() {
        // a picked result's page, or the results (going up a level behind them would be a Back nobody sees: review)
        return if result_for == Some(query) { BackStep::Results } else { BackStep::Leave };
    }
    nav::up(at).map_or(BackStep::Leave, BackStep::To)
}

/// The picked result's query, while it still stands: a box cleared since ends it (else typing the same word again showed the old
/// page instead of the results: review).
fn result_for_now(query: &str, result_for: Option<&str>) -> Option<String> {
    if query.is_empty() { None } else { result_for.map(str::to_string) }
}

/// From a page opened from the search back to the results of the query that is still in the box (the results from their top, not
/// where the page was scrolled to).
fn show_results(cx: &mut App) {
    ui(cx).result_for = None;
    PAGE_SCROLL.with(|s| {
        if let Some(scroll) = s.borrow().as_ref() {
            scroll.set_offset(Point::default());
        }
    });
}

/// Whether what happened in the search box asks for the results again: Enter, or the box being clicked into (typing does it already:
/// a changed query is no picked one).
fn shows_results_again(ev: &rf_ui::input::InputEvent) -> bool {
    use rf_ui::input::InputEvent;
    matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Focus)
}

/// Back in Settings (the tab's Back, Alt+Left, the mouse's back button): from a page opened from the search back to its results;
/// else one level up, from a sub-page to its category's cards. False when the tab's own Back is to go on.
pub fn go_up(cx: &mut App) -> bool {
    let step = { let u = ui(cx); back_step(&u.query_now, u.result_for.as_deref(), u.at) };
    if step == BackStep::Results {
        show_results(cx);
        return true;
    }
    match step {
        BackStep::To(place) => {
            open_place(place, cx);
            true
        }
        _ => false,
    }
}

// ---------------------------------------------------------------- controls

/// A Windows 11 switch with its state word ("Açık"/"Kapalı") on the left. Over glass the track and the thumb are the liquid ones
/// (`liquid::switch_track`); the word and the click are the same.
pub(crate) fn switch(id: impl Into<ElementId>, p: &Palette, on: bool, toggle: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let id: ElementId = id.into();
    let track: AnyElement = if p.liquid {
        crate::liquid::switch_track(id, p, on, false, toggle)
    } else {
        let knob = if on { p.accent_text } else { p.text_secondary };
        h_flex()
            .id(id)
            .w(px(40.))
            .h(px(20.))
            .px(px(3.))
            .items_center()
            .rounded_full()
            .border_1()
            // Tab reaches the switch, Enter / Space flips it
            .tab_index(0)
            .when(on, |d| d.bg(p.accent).border_color(p.accent).justify_end())
            .when(!on, |d| d.border_color(p.text_secondary).hover(|s| s.bg(p.hover)))
            .child(div().size(px(12.)).rounded_full().bg(knob))
            .on_click(move |_, window, cx| toggle(window, cx))
            .into_any_element()
    };
    h_flex()
        .gap_3()
        .items_center()
        .child(div().text_sm().text_color(p.text_secondary).child(if on { t!("Açık") } else { t!("Kapalı") }))
        .child(track)
        .into_any_element()
}

/// Switch bound to a boolean setting.
pub(crate) fn sw(id: &'static str, p: &Palette, on: bool, set: fn(&mut Settings, bool)) -> AnyElement {
    switch(id, p, on, move |_, cx| settings::update(cx, |s| set(s, !on)))
}

/// A button showing the current value; clicking opens the choices in our menu.
/// The size steps of the list's rows or of the grid's tiles, by their height in pixels (names like "Medium" read as other
/// things in some languages: "Orta" had become "Fair"); the default step is marked.
fn size_steps<const N: usize>(px: [f32; N], default: u8) -> Vec<(u8, String)> {
    (0..N as u8)
        .map(|i| {
            let mut label = format!("{} px", px[i as usize] as u32);
            if i == default {
                label = format!("{label} ({})", t!("varsayılan"));
            }
            (i, label)
        })
        .collect()
}

pub(crate) fn dropdown<T: Copy + PartialEq + 'static>(id: &'static str, p: &Palette, current: T, options: Vec<(T, String)>, set: fn(&mut Settings, T)) -> AnyElement {
    dropdown_with_disabled(id, p, current, options, |_| false, set)
}

pub(crate) fn dropdown_with_disabled<T: Copy + PartialEq + 'static>(
    id: &'static str,
    p: &Palette,
    current: T,
    options: Vec<(T, String)>,
    is_disabled: impl Fn(T) -> bool + Copy + 'static,
    set: fn(&mut Settings, T),
) -> AnyElement {
    let label = options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_default();
    select_box(id, p, label, move |_| {
        options
            .iter()
            .map(|(v, l)| {
                let v = *v;
                let disabled = is_disabled(v);
                Choice::new(l.clone(), v == current, move |_, cx| {
                    if !disabled {
                        settings::update(cx, |s| set(s, v));
                    }
                })
                .disabled(disabled)
            })
            .collect()
    })
}

/// Picks a freedesktop pack from `%APPDATA%\rustyfiles\icon-themes`. Picking one switches the icon theme to it; "None" goes back
/// to the system pictures. The pack list is read when the menu opens, so a newly installed pack shows without a restart.
fn icon_pack_dropdown(p: &Palette) -> AnyElement {
    let current = settings::icon_theme_pack();
    let label: SharedString = if current.is_empty() {
        t!("Yerel (varsayılan)").into()
    } else {
        current.clone().into()
    };
    select_box("icon-theme-pack", p, label, move |_| {
        crate::icon_theme::refresh_packs();
        let none_label: SharedString = t!("Yerel (varsayılan)").into();
        let mut out = vec![Choice::new(none_label, current.is_empty(), |_, cx| {
            settings::update(cx, |s| {
                s.icon_theme = IconThemePref::Windows;
                s.icon_theme_pack.clear();
            });
        })];
        for name in crate::icon_theme::available_packs() {
            let selected = name == current;
            let pack = name.clone();
            out.push(Choice::new(name, selected, move |_, cx| {
                settings::update(cx, |s| {
                    s.icon_theme = IconThemePref::Freedesktop;
                    s.icon_theme_pack = pack.clone();
                });
            }));
        }
        out
    })
}

/// Helper to open the themes folder using the OpenIconThemesFolder action.
fn open_icon_themes_folder(window: &mut Window, cx: &mut App) {
    if let Some(d) = settings::app_dir() {
        let d = d.join("icon-themes");
        let _ = std::fs::create_dir_all(&d);
        window.dispatch_action(Box::new(crate::actions::OpenIconThemesFolder), cx);
    }
}

/// Variant picker for theme families such as Papirus / Papirus-Dark. Hidden when the selected
/// pack has no installed siblings. The pack name itself is the stored variant.
fn icon_variant_dropdown(p: &Palette) -> Option<AnyElement> {
    let current = settings::icon_theme_pack();
    let variants = crate::icon_theme::theme_variants(&current);
    if variants.len() < 2 {
        return None;
    }
    let selected_label: SharedString = variants
        .iter()
        .find(|(_, pack)| pack == &current)
        .map(|(label, _)| label.clone())
        .unwrap_or_else(|| current.clone())
        .into();
    let label: SharedString = format!("{}: {}", t!("Varyasyon"), selected_label).into();
    Some(select_box("icon-theme-variant", p, label, move |_| {
        crate::icon_theme::refresh_packs();
        variants
            .iter()
            .map(|(label, pack)| {
                let selected = pack == &current;
                let pack = pack.clone();
                let label: SharedString = label.clone().into();
                Choice::new(label, selected, move |_, cx| {
                    settings::update(cx, |s| {
                        s.icon_theme = IconThemePref::Freedesktop;
                        s.icon_theme_pack = pack.clone();
                    });
                })
            })
            .collect()
    }))
}

pub(crate) fn button(id: impl Into<ElementId>, p: &Palette, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    div()
        .id(id)
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .bg(p.hover)
        .border_1()
        .border_color(p.border)
        .text_sm()
        .cursor_pointer()
        // Tab reaches the button, Enter / Space presses it
        .tab_index(0)
        .hover(|s| s.bg(p.pressed))
        .active(|s| s.opacity(0.8))
        .child(label.into())
        .on_click(move |_, window, cx| run(window, cx))
        .into_any_element()
}

fn icon_button(id: impl Into<ElementId>, p: &Palette, icon: L, tip: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let tip: SharedString = tip.into();
    let dark = p.dark;
    let base = div()
        .id(id)
        .size(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tab_index(0)
        .active(|s| s.opacity(0.8));
    let styled = if p.liquid {
        base.rounded_full()
            .bg(crate::liquid::dropdown_fill(dark, false))
            .hover(move |s| s.bg(crate::liquid::dropdown_fill(dark, true)))
    } else {
        base.rounded(theme::RADIUS_SM)
            .bg(p.hover)
            .border_1()
            .border_color(p.border)
            .hover(|s| s.bg(p.pressed))
    };
    styled
        .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
        .child(Icon::new(icon).size(icon::MD).text_color(p.text_secondary))
        .on_click(move |_, window, cx| run(window, cx))
        .into_any_element()
}

// ---------------------------------------------------------------- layout pieces

/// The narrowest a setting's words (its title and the line under it) are drawn, logical px.
///
/// WHY (the General page in a narrow window looked broken). A setting's row was: picture, words, control, side by side, and the words were what gave way: the
/// control kept its width (a list is never narrower than 180 px), so in a narrow window the words were pressed into a column one
/// letter wide and a title stood letter under letter. Now the words never go under this width. When the row has no room for the words
/// and the control side by side, the CONTROL goes to a line of its own under them ([`beside`]), as a form does on a narrow page.
pub(crate) const WORDS_MIN: f32 = 120.0;

/// A setting's control, placed after its words: it keeps its own width, stays at the right end, and wraps to a line of its own when
/// the row is too narrow for both (the row is a wrapping one). It is never wider than the row.
pub(crate) fn beside(control: AnyElement) -> Div {
    h_flex().flex_shrink_0().max_w_full().ml_auto().child(control)
}

pub(crate) fn card_body(p: &Palette, icon: L, title: SharedString, desc: Option<SharedString>, control: Option<AnyElement>) -> Div {
    card_body_marked(p, icon, title, false, desc, control)
}

/// [`card_body`], with the "Experimental" pill after the title when `experimental` (an add-on that says so in `addons.json`).
pub(crate) fn card_body_marked(p: &Palette, icon: L, title: SharedString, experimental: bool, desc: Option<SharedString>, control: Option<AnyElement>) -> Div {
    note_setting(&title, desc.as_deref());
    let marked = title.clone();
    let row = h_flex()
        .min_h(px(64.))
        .px(space::LG)
        .py(space::MD)
        .gap_x(space::LG)
        .gap_y(space::SM)
        .items_center()
        .flex_wrap()
        .child(
            // (the picture and the words stay together: it is the control that wraps)
            h_flex()
                .flex_1()
                .min_w(px(WORDS_MIN + 34.))
                .gap(space::LG)
                .items_center()
                .child(Icon::new(icon).size(icon::LG).text_color(p.text))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(space::XXS)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                // (the title wraps inside the words' room: a long one, as the dock's ignored-apps row has, otherwise
                                // stands on one line under the control and off the card, issue 3554)
                                .child(typography::BODY.apply(div()).flex_1().min_w_0().whitespace_normal().child(title.clone()))
                                .when(experimental, |r| r.child(experimental_pill(p))),
                        )
                        .children(desc.map(|d| desc_view(p, title.clone(), d))),
                ),
        )
        .children(control.map(beside));
    found_mark(&marked, p, row)
}

pub(crate) fn shell(p: &Palette) -> Div {
    v_flex().w_full().rounded(theme::RADIUS).bg(p.hover).border(tokens::BORDER).border_color(p.border)
}

/// One setting row.
pub(crate) fn card(p: &Palette, icon: L, title: &str, desc: Option<&str>, control: AnyElement) -> AnyElement {
    shell(p)
        .child(card_body(p, icon, title.to_string().into(), desc.map(|d| d.to_string().into()), Some(control)))
        .into_any_element()
}

/// A disk kind's name, as Settings shows it.
fn disk_kind_name(kind: rf_win::drives::DiskKind) -> &'static str {
    use rf_win::drives::DiskKind::*;
    match kind {
        Hdd => t!("Sabit disk (HDD)"),
        SataSsd => t!("SATA SSD"),
        NvmeSsd => t!("NVMe SSD"),
        DramlessSsd => t!("DRAM'siz NVMe SSD"),
        UsbStick => t!("USB bellek, hafıza kartı"),
        Network => t!("Ağ"),
        Unknown => t!("Bilinmiyor"),
    }
}

/// What to say when the kind chosen by hand is not the one Windows reports: what the choice costs.
fn disk_kind_warning(detected: rf_win::drives::DiskKind, chosen: rf_win::drives::DiskKind) -> Option<&'static str> {
    use rf_win::drives::DiskKind::*;
    if detected == chosen || detected == Unknown {
        return None;
    }
    Some(match (detected, chosen) {
        (Hdd, _) => t!("Windows bunu dönen bir disk olarak bildiriyor: aynı anda birden çok dosya kopyalamak kafayı dosyalar arasında gezdirir ve kopyaları çok yavaşlatabilir."),
        (DramlessSsd, NvmeSsd) => t!("Windows bunu DRAM'siz bir SSD olarak bildiriyor: büyük kopyalarda diskin önbelleği dolunca hız düşebilir."),
        (_, Hdd) => t!("Windows bunu dönen bir disk olarak bildirmiyor: dosyalar tek tek kopyalanır, kopyalar gereğinden yavaş olur."),
        _ => t!("Windows bu sürücüyü başka bir tür olarak bildiriyor; kopyalama hızı seçtiğiniz türe göre ayarlanır."),
    })
}

/// The drives the copy engine sizes its work for, each with what Windows reports (read once a minute at most: a query per drive is
/// a few device calls, not something to do on every frame).
fn detected_disks() -> Vec<(String, String, rf_win::drives::DiskKind)> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static SEEN: Mutex<Option<(Instant, Vec<(String, String, rf_win::drives::DiskKind)>)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((when, list)) = seen.as_ref()
        && when.elapsed() < Duration::from_secs(60)
    {
        return list.clone();
    }
    let list: Vec<(String, String, rf_win::drives::DiskKind)> = rf_win::drives::list_drives()
        .into_iter()
        .filter(|d| matches!(d.kind, rf_win::drives::DriveKind::Fixed | rf_win::drives::DriveKind::Removable))
        .map(|d| {
            let info = rf_win::drives::disk_info(&d.root);
            let name = info.model.clone().unwrap_or_else(|| d.label.clone());
            (format!("{}:", d.letter.to_ascii_uppercase()), name, rf_win::drives::kind_from(&info))
        })
        .collect();
    *seen = Some((Instant::now(), list.clone()));
    list
}

/// Settings › Advanced › Disk kinds for copying: each drive, what Windows reports, and the kind the copy engine uses (Automatic, or
/// one chosen by hand, with a warning when it is not what Windows reports).
fn disk_kinds(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let chosen = s.copy_disk_kinds.clone();
    let pp = *p;
    expander(
        "disk-kinds",
        p,
        L::HardDrive,
        t!("Kopyalamada disk türleri"),
        Some(t!("Kopyalama motoru her sürücüde aynı anda kaç dosya kopyalayacağını diskin türüne göre seçer: dönen diskte tek tek, SSD'de birçoğunu birden. Otomatik, Windows'un bildirdiğini kullanır.")),
        None,
        move || {
            detected_disks()
                .into_iter()
                .map(|(drive, model, detected)| {
                    let current = chosen.get(&drive).copied();
                    let label: SharedString = match current {
                        None => format!("{} ({})", t!("Otomatik"), disk_kind_name(detected)).into(),
                        Some(k) => disk_kind_name(k).into(),
                    };
                    let key = drive.clone();
                    let picker = select_box(SharedString::from(format!("disk-kind-{drive}")), &pp, label, move |_| {
                        let mut out = vec![{
                            let key = key.clone();
                            Choice::new(format!("{} ({})", t!("Otomatik"), disk_kind_name(detected)), current.is_none(), move |_, cx| {
                                let key = key.clone();
                                settings::update(cx, move |s| {
                                    s.copy_disk_kinds.remove(&key);
                                })
                            })
                        }];
                        for kind in rf_win::drives::DiskKind::CHOICES {
                            let key = key.clone();
                            out.push(Choice::new(disk_kind_name(kind).to_string(), current == Some(kind), move |_, cx| {
                                let key = key.clone();
                                settings::update(cx, move |s| {
                                    s.copy_disk_kinds.insert(key, kind);
                                })
                            }));
                        }
                        out
                    });
                    let mut desc = format!("{model} · {}: {}", t!("Windows'un bildirdiği"), disk_kind_name(detected));
                    if let Some(w) = current.and_then(|c| disk_kind_warning(detected, c)) {
                        desc = format!("{desc}\n⚠ {w}");
                    }
                    card(&pp, L::HardDrive, &drive, Some(&desc), picker)
                })
                .collect()
        },
        cx,
    )
}

/// A card that opens to show `children` (state kept per `key`).
fn expander(key: &'static str, p: &Palette, icon: L, title: &str, desc: Option<&str>, control: Option<AnyElement>, children: impl FnOnce() -> Vec<AnyElement>, cx: &mut App) -> AnyElement {
    let open = ui(cx).open.contains(key);
    let chevron = div()
        .id(SharedString::from(format!("exp-chev-{key}")))
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .child(Icon::new(if open { L::ChevronUp } else { L::ChevronDown }).size(icon::SM));
    // The whole header opens and closes the card, as Windows 11's own Settings do (issue 392: only the small arrow did). A control
    // in the header (a switch, a list) keeps its press to itself, or using it would also open or close the card.
    let control = control.map(|c| div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(c));
    let header_control = h_flex().gap_2().items_center().children(control).child(chevron).into_any_element();
    let body = div()
        .id(SharedString::from(format!("exp-head-{key}")))
        .rounded(theme::RADIUS)
        .cursor_pointer()
        .hover(|s| s.bg(p.pressed))
        .on_click(move |_, window, cx| {
            let u = ui(cx);
            if !u.open.remove(key) {
                u.open.insert(key);
            }
            window.refresh();
        })
        .child(card_body(p, icon, title.to_string().into(), desc.map(|d| d.to_string().into()), Some(header_control)));
    // (a search looks inside closed expanders too)
    let kids = if open || collecting() {
        let at = COLLECT_AT.with(|a| a.get());
        COLLECT_AT.with(|a| a.set((at.0, Some(key))));
        let kids = children();
        COLLECT_AT.with(|a| a.set(at));
        Some(kids)
    } else {
        None
    };
    shell(p).child(body).when_some(kids.filter(|_| open), |d, kids| d.child(div().h(px(1.)).bg(p.divider)).child(v_flex().py_1().children(kids))).into_any_element()
}

/// A child row inside an expander (no icon, indented like Files).
pub(crate) fn sub(p: &Palette, title: &str, desc: Option<&str>, control: AnyElement) -> AnyElement {
    note_setting(title, desc);
    let row = h_flex()
        .min_h(px(48.))
        .pl(px(56.))
        .pr_4()
        .py_2()
        .gap_x_4()
        .gap_y_2()
        .items_center()
        .flex_wrap()
        .child(
            v_flex()
                .flex_1()
                .min_w(px(WORDS_MIN))
                .child(div().min_w_0().whitespace_normal().text_sm().child(title.to_string()))
                .children(desc.map(|d| desc_view(p, SharedString::new(title), SharedString::new(d)))),
        )
        .child(beside(control));
    found_mark(title, p, row).into_any_element()
}

/// [`sub`] with the picture of what it is about in front of its words (the toolbar's buttons, discussion 676: "show each command's
/// actual toolbar icon to the left of its name").
fn sub_icon(p: &Palette, icon: L, title: &str, desc: Option<&str>, control: AnyElement) -> AnyElement {
    note_setting(title, desc);
    let row = h_flex()
        .min_h(px(48.))
        .pl(px(30.))
        .pr_4()
        .py_2()
        .gap_x_4()
        .gap_y_2()
        .items_center()
        .flex_wrap()
        .child(div().w(px(16.)).flex_shrink_0().child(Icon::new(icon).size(icon::MD).text_color(p.text_secondary)))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(WORDS_MIN))
                .child(div().min_w_0().whitespace_normal().text_sm().child(title.to_string()))
                .children(desc.map(|d| desc_view(p, SharedString::new(title), SharedString::new(d)))),
        )
        .child(beside(control));
    found_mark(title, p, row).into_any_element()
}

/// The picture a toolbar button has on the bar, by its key (Settings › Toolbar buttons lists them with it).
fn toolbar_icon_of(key: &str) -> L {
    match key {
        "new" => L::CirclePlus,
        "newfolder" => L::FolderPlus,
        "cut" => L::Scissors,
        "copy" => L::Copy,
        "paste" => L::ClipboardPaste,
        "rename" => L::TextCursorInput,
        "share" => L::Share2,
        "ferry" => L::Send,
        "delete" => L::Trash,
        "props" => L::Wrench,
        "edit" => L::FilePen,
        "terminal" => L::SquareTerminal,
        "terminaladmin" => L::ShieldCheck,
        "hidden" => L::Eye,
        "extensions" => L::FileType,
        "dual" => L::Columns2,
        "shelf" => L::Inbox,
        "refresh" => L::RotateCw,
        "undo" => L::Undo2,
        "redo" => L::Redo2,
        "selectall" => L::SquareCheck,
        "selectnone" => L::Square,
        "invertsel" => L::ArrowLeftRight,
        "selectsame" => L::Files,
        "compress" => L::Archive,
        "extract" => L::FolderOutput,
        "more" => L::Ellipsis,
        "filter" => L::ListFilter,
        "sort" => L::ArrowUpDown,
        "view" => L::LayoutGrid,
        "preview" => L::PanelRight,
        _ => L::Settings,
    }
}

pub(crate) fn section(p: &Palette, title: &str) -> AnyElement {
    // (the sub-page's own title says it already)
    if CURRENT_PART.with(|c| c.get()).is_some_and(|sub| heading_repeats(title, crate::i18n::t(nav::info(sub).shown_name()))) {
        return div().into_any_element();
    }
    typography::LABEL.apply(div()).pt_5().pb(space::XS).text_color(p.text).child(title.to_string()).into_any_element()
}

fn link_row(p: &Palette, id: &'static str, icon: L, title: &str, desc: Option<&str>, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    shell(p)
        .id(id)
        .hover(|s| s.bg(p.pressed))
        .on_click(move |_, window, cx| run(window, cx))
        .child(card_body(
            p,
            icon,
            title.to_string().into(),
            desc.map(|d| d.to_string().into()),
            Some(Icon::new(L::SquareArrowOutUpRight).size(icon::SM).text_color(p.text_secondary).into_any_element()),
        ))
        .into_any_element()
}

// ---------------------------------------------------------------- page

/// `lens_owner`: this page owns the window's settings lens (see `FolderView::lens_owner`); only then is the selected entry glass.
pub fn render(p: &Palette, window: &mut Window, cx: &mut App, lens_owner: bool, scroll: &ScrollHandle) -> AnyElement {
    use rf_ui::input::InputState;
    let at = ui(cx).at;
    let page = at.sub.and_then(old_page_of);
    PAGE_SCROLL.with(|h| *h.borrow_mut() = Some(scroll.clone()));
    if page == Some(Page::Addons) {
        // (the store's theme search is an input, which needs the window)
        crate::addons_page::ensure_search(window, cx);
    }
    let s = cx.global::<Settings>().clone();
    let search = match ui(cx).search.clone() {
        Some(e) => e,
        None => {
            let e = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ayarlarda ara")));
            // typing redraws the page (the box is not part of a view of its own)
            cx.observe(&e, |_, cx| cx.refresh_windows()).detach();
            // Enter in the box, or a click into it, shows the results of what is in it again (issue 3166: after a result was picked
            // the box kept its text and the page, and only deleting the text and typing it again brought the results back)
            cx.subscribe(&e, |_, ev: &rf_ui::input::InputEvent, cx| {
                if shows_results_again(ev) {
                    show_results(cx);
                    cx.refresh_windows();
                }
            })
            .detach();
            ui(cx).search = Some(e.clone());
            e
        }
    };
    let query = search.read(cx).value().trim().to_string();
    // In a narrow pane the list of pages is a strip of icons (each with its name as a tip), so that the settings keep a readable
    // width; the title and the search box are the full list's.
    let strip = nav_is_strip(ui(cx).pane_w);
    // (scrolls: the 13 entries need more than the 420 px the window may be as low as)
    let mut nav = v_flex().id("settings-nav").w(px(if strip { NAV_STRIP_W } else { NAV_W })).flex_shrink_0().h_full().overflow_y_scroll().px_3().pt_5().gap_0p5();
    if !strip {
        nav = nav.child(typography::TITLE.apply(div()).px(space::SM).pb(space::MD).child(t!("Ayarlar"))).child(
            crate::text_menu::search(&search, p).mb_2(),
        );
    }
    // Over glass the selected entry is a lens the engine draws behind the scene (slot 1): no fill and no accent bar, a probe that
    // reports the row's place on every paint instead. The page is only built for the active tab; the workspace names the one pane that
    // owns the lens and takes the lens out when no pane does.
    let lens = lens_owner && crate::glass::shown(crate::look::window::hwnd_of(window));
    // (a category with no sub-page ready yet is not listed: the pages are moved into their places one by one)
    for (i, (cat, icon, label)) in nav::CATS.iter().copied().filter(|c| !nav::subs(c.0).is_empty()).enumerate() {
        let on = cat == at.cat;
        nav = nav.child(
            h_flex()
                .id(("set-nav", i))
                .h(px(36.))
                .when(!strip, |d| d.px_3())
                .when(strip, |d| {
                    d.justify_center().tooltip(move |_, cx| rf_ui::tooltip::label(crate::i18n::t(label), cx))
                })
                .gap_3()
                .items_center()
                .relative()
                .rounded(if lens { crate::glass::row_radius(36.) } else { theme::RADIUS_SM })
                .text_sm()
                .when(on && !lens, |d| d.bg(p.selection).child(theme::selection_pill(p)))
                .when(on && lens && crate::glass::lens_phase(crate::look::window::hwnd_of(window), crate::glass::SLOT_SETTINGS) != crate::glass::LensPhase::Rest, |d| {
                    d.child(crate::glass::lens_stand_in(p.dark, 36.))
                })
                .when(on && lens, |d| d.child(crate::glass::lens_probe(crate::glass::SLOT_SETTINGS, crate::glass::key_of(&i))))
                .when(!on, |d| d.hover(|s| s.bg(p.hover)))
                .child(Icon::new(icon).size(icon::MD).text_color(if on { p.accent } else { p.text_secondary }))
                .when(!strip, |d| {
                    // (the pill never shrinks; a long page name gives way, with "…": the Russian pill was cut, a Discord report)
                    d.child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(crate::i18n::t(label))),
                    )
                })
                .on_click({
                    let search = search.clone();
                    move |_, window, cx| {
                        open_place(Place::cat(cat), cx);
                        ui(cx).result_for = None;
                        // (a page picked by hand ends the search)
                        search.update(cx, |s, cx| s.set_value("", window, cx));
                        window.refresh();
                    }
                }),
        );
    }
    // (Ferry's page on screen shows this PC to everyone while it is: `ferry::page_seen`)
    {
        let u = ui(cx);
        u.result_for = result_for_now(&query, u.result_for.as_deref());
        u.query_now = query.clone();
    }
    let page_shown = shows_page(&query, ui(cx).result_for.as_deref());
    if page_shown && page == Some(Page::Ferry) {
        crate::ferry::page_seen(window.window_handle(), cx);
    }
    let cat_name = nav::CATS.iter().find(|c| c.0 == at.cat).map(|c| crate::i18n::t(c.2)).unwrap_or_default();
    let mut path: Option<AnyElement> = None;
    let (title, body): (String, Vec<AnyElement>) = if page_shown {
        match at.sub {
            // a category: the cards of its sub-pages
            None => {
                let mut cards: Vec<AnyElement> = nav::subs(at.cat).into_iter().enumerate().map(|(i, info)| sub_card(p, i, info)).collect();
                // "How rustyfiles runs" stands above General's sub-pages: the choice people ask about most (`run_mode`)
                if at.cat == nav::Cat::General {
                    cards.insert(0, run_mode_card(p, &s));
                    cards.insert(1, launch_window_card(p, &s));
                    cards.insert(2, reuse_window_card(p, &s));
                }
                (cat_name.to_string(), cards)
            }
            Some(sub) => {
                let info = nav::info(sub);
                // the path on top, when the category has a list to go back to
                if nav::up(at).is_some() {
                    path = Some(path_row(p, at.cat, cat_name));
                }
                let name = crate::i18n::t(info.shown_name());
                let title = if experimental_sub(sub) { format!("{name} ({})", t!("deneysel")) } else { name.to_string() };
                let mut body = build_sub(sub, p, &s, cx);
                body.extend(related_rows(p, sub));
                // every sub-page carries its own reset (issue 2143); a page with nothing of its own (tags, organizer,
                // speed) still gets it, and the confirmation says there is nothing to do
                body.push(reset_card(p, sub));
                (title, body)
            }
        }
    } else {
        let found = matching(collect(p, &s, cx), &query);
        let mut rows: Vec<AnyElement> = Vec::new();
        if found.is_empty() {
            rows.push(div().py_4().text_sm().text_color(p.text_secondary).child(t!("Eşleşen ayar yok")).into_any_element());
        }
        for (i, f) in found.into_iter().enumerate() {
            let (sub, key, target, query_now) = (f.sub, f.expander, f.title.clone(), query.clone());
            let page_label = path_text(sub);
            rows.push(
                shell(p)
                    .id(("set-found", i))
                    .cursor_pointer()
                    .hover(|s| s.bg(p.pressed))
                    .on_click(move |_, window, cx| {
                        open_place(Place::sub(sub), cx);
                        if let Some(k) = key {
                            ui(cx).open.insert(k);
                        }
                        // the page opens scrolled to the setting, which is marked for a moment (issue 126)
                        mark_found(target.clone(), window, cx);
                        ui(cx).result_for = Some(query_now.clone());
                        window.refresh();
                    })
                    .child(
                        h_flex()
                            .min_h(px(52.))
                            .px_4()
                            .py_2()
                            .gap_4()
                            .items_center()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(div().min_w_0().whitespace_normal().text_sm().child(f.title))
                                    .children(f.desc.map(|d| div().min_w_0().whitespace_normal().text_xs().text_color(p.text_secondary).child(d))),
                            )
                            .child(div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(page_label))
                            .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)),
                    )
                    .into_any_element(),
            );
        }
        (t!("Arama sonuçları").to_string(), rows)
    };
    h_flex()
        .size_full()
        .relative()
        // (the pane's own width, measured at paint: when it crosses the limit the pane is drawn again with the other form of the list)
        .child(
            canvas(
                move |bounds, _, cx| {
                    let w = f32::from(bounds.size.width);
                    let u = ui(cx);
                    if (u.pane_w - w).abs() > 0.5 {
                        let was = nav_is_strip(u.pane_w);
                        u.pane_w = w;
                        if nav_is_strip(w) != was {
                            // (after this paint: a window that is being drawn does not take a request to be drawn again)
                            cx.defer(|cx| cx.refresh_windows());
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .child(nav)
        .child(
            // the page scrolls with a scrollbar over its right edge (issue 86: on Windows 10 nothing showed there was more below)
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    {
                        let scroll_seen = scroll.clone();
                        div().id("settings-page").size_full().overflow_y_scroll().track_scroll(scroll).child(
                            v_flex()
                                .relative()
                                .w_full()
                                .max_w(px(980.))
                                .px_6()
                                .pt_5()
                                .pb_8()
                                .gap_2()
                                // Close any open dropdown popup if the page scrolls (wheel, scrollbar drag, or keyboard),
                                // even when the trigger scrolled completely out of view.
                                .child(
                                    canvas(
                                        move |_, window, cx| {
                                            let y = f32::from(scroll_seen.offset().y);
                                            let moved = SETTINGS_SCROLL_Y.with(|c| {
                                                let prev = c.get();
                                                c.set(Some(y));
                                                prev.is_some_and(|p| (p - y).abs() > 1.0)
                                            });
                                            if moved {
                                                crate::select_box::close_open_for(window.window_handle(), cx);
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                                )
                                .children(path)
                                .child(typography::TITLE.apply(div()).pb(space::SM).child(title))
                                .children(body),
                        )
                    },
                )
                .child(
                    // Always drawn while the page is longer than the window (issue 3175: "show a scroll bar at the right side"): the
                    // lists show theirs only while scrolling, as Windows does, but a settings page that is only a wheel turn away
                    // from more settings should show that there is more
                    Scrollbar::vertical("settings-scrollbar", scroll, ScrollbarMode::Always),
                ),
        )
        .into_any_element()
}

/// Marks a setting's row for a moment and scrolls the page to it at its first paint (a search result or a related setting was
/// picked: issue 126).
pub(crate) fn mark_found(title: String, window: &mut Window, cx: &mut App) {
    // (counted for good, not from the last pick: the animation of a finished pick must not be taken for the next one's)
    let generation = FIND_PICKS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    FIND.with(|f| *f.borrow_mut() = Some(FindTarget { title, scrolled: false, generation }));
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(find_mark_for(crate::settings::animations())).await;
            let _ = cx.update(|window, _| {
                // (only this pick's own end: a later pick has its timer)
                FIND.with(|f| {
                    let mut f = f.borrow_mut();
                    if f.as_ref().is_some_and(|t| t.generation == generation) {
                        *f = None;
                    }
                });
                window.refresh();
            });
        })
        .detach();
}

/// "İlgili ayarlar" at the end of a sub-page (`settings_related`): each a row with the setting's title and where it is; a click
/// opens that sub-page with the row marked.
fn related_rows(p: &Palette, sub: Sub) -> Vec<AnyElement> {
    // (a link to a page this system leaves out would open an empty page: the Dock's on Linux)
    let links: Vec<_> = crate::settings_related::related(sub).iter().copied().filter(|&(to, _)| nav::on_this_system(to)).collect();
    if links.is_empty() {
        return Vec::new();
    }
    let mut out = vec![section(p, t!("İlgili ayarlar"))];
    for (i, &(to, title)) in links.iter().enumerate() {
        let shown = crate::i18n::t(title);
        out.push(
            shell(p)
                .id(("settings-related", i))
                .cursor_pointer()
                .hover(|s| s.bg(p.pressed))
                .on_click(move |_, window, cx| {
                    open_place(Place::sub(to), cx);
                    mark_found(shown.to_string(), window, cx);
                    window.refresh();
                })
                .child(
                    h_flex()
                        .min_h(px(48.))
                        .px_4()
                        .py_2()
                        .gap_4()
                        .items_center()
                        .child(Icon::new(nav::info(to).icon).size(icon::MD).text_color(p.text_secondary))
                        .child(div().flex_1().min_w_0().text_sm().child(shown))
                        .child(div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(path_text(to)))
                        .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)),
                )
                .into_any_element(),
        );
    }
    out
}

/// "Reset this page to default" (issue 2143): one card at the end of a sub-page, and the "reset all" on the backup page.
/// The confirmation names what resets and what stays; the reset itself goes through `settings::update`, so the file, the
/// dock process, DirectLook and the icon caches follow the usual path and everything the option allows applies at once.
fn reset_card(p: &Palette, sub: Sub) -> AnyElement {
    card(
        p,
        L::RotateCcw,
        t!("Bu sayfayı varsayılanlara döndür"),
        Some(t!("Bu sayfadaki ayarlar ilk kurulduğundaki değerlerine döner; diğer sayfaların ayarları ve dil aynen kalır. Etiketleriniz, sık kullanılanlarınız ve açık sekmeleriniz de kalır.")),
        button("reset-page", p, t!("Sıfırla…"), move |window, cx| confirm_reset(sub, window, cx)),
    )
}

/// The reset-all card (issue 2143), on the backup page next to export and import.
fn reset_all_card(p: &Palette) -> AnyElement {
    card(
        p,
        L::RotateCcw,
        t!("Tüm ayarları varsayılanlara döndür"),
        Some(t!("Bütün ayarlar ilk kurulduğundaki değerlerine döner. Diliniz, etiketleriniz, sık kullanılanlarınız ve açık sekmeleriniz kalır; tekrar açılışta aynı sekmelerle açılır.")),
        button("reset-all", p, t!("Tümünü sıfırla…"), move |window, cx| confirm_reset_all(window, cx)),
    )
}

fn confirm_reset(sub: Sub, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let s = cx.global::<Settings>().clone();
    let changed = crate::settings_reset::changed_on(&s, sub);
    let count = changed.len();
    let name = crate::i18n::t(nav::info(sub).shown_name()).to_string();
    let message = if count == 0 {
        format!(
            "{}\n\n{}",
            t!("Bu sayfada varsayılanından farklı bir ayar yok; yapılacak bir şey yok."),
            t!("Dönüş dilinize, etiketlerinize, sık kullanılanlarınıza ve sekmelerinize dokunmaz.")
        )
    } else {
        format!(
            "{}\n\n{}",
            format!(
                "{} {name} {}.",
                t!("Şunlar varsayılanlarına dönecek:"),
                count
            ),
            t!("Diğer sayfaların ayarları, diliniz, etiketleriniz, sık kullanılanlarınız ve sekmeleriniz aynen kalır. Birkaç ayar ancak yeniden başlatılınca etkili olur; rustyfiles bunu sorar.")
        )
    };
    crate::prompt::show(
        t!("Bu sayfayı sıfırla"),
        Some(message),
        None,
        vec![
            Button::new(t!("Sıfırla"), if count == 0 { Kind::Normal } else { Kind::Danger }, move |_, window, cx| {
                if count > 0 {
                    crate::settings::update(cx, |s| crate::settings_reset::reset_fields(s, sub));
                }
                window.refresh();
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

fn confirm_reset_all(window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let s = cx.global::<Settings>().clone();
    let count = crate::settings_reset::changed_all(&s).len();
    let message = if count == 0 {
        format!(
            "{}\n\n{}",
            t!("Varsayılanından farklı bir ayar yok; yapılacak bir şey yok."),
            t!("Dönüş dilinize, etiketlerinize, sık kullanılanlarınıza ve sekmelerinize dokunmaz.")
        )
    } else {
        format!(
            "{}\n\n{}",
            format!("{} {}.", t!("Bütün ayarlar varsayılanlarına dönecek:"), count),
            t!("Diliniz, etiketleriniz, sık kullanılanlarınız ve sekmeleriniz kalır. Birkaç ayar ancak yeniden başlatılınca etkili olur; rustyfiles bunu sorar.")
        )
    };
    crate::prompt::show(
        t!("Tüm ayarları sıfırla"),
        Some(message),
        None,
        vec![
            Button::new(t!("Tümünü sıfırla"), if count == 0 { Kind::Normal } else { Kind::Danger }, move |_, window, cx| {
                if count > 0 {
                    crate::settings::update(cx, |s| crate::settings_reset::reset_all_fields(s));
                }
                window.refresh();
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// "Dosyalar › Arşivler": where a sub-page is, for a search result.
fn path_text(sub: Sub) -> String {
    let info = nav::info(sub);
    let cat = nav::CATS.iter().find(|c| c.0 == info.cat).map(|c| crate::i18n::t(c.2)).unwrap_or_default();
    if nav::subs(info.cat).len() > 1 { format!("{cat} › {}", crate::i18n::t(info.shown_name())) } else { cat.to_string() }
}

/// The path above a sub-page's title: its category's name, a click away from the category's cards.
fn path_row(p: &Palette, cat: Cat, cat_name: &str) -> AnyElement {
    h_flex()
        .id("settings-path")
        .gap_1()
        .items_center()
        .text_sm()
        .text_color(p.text_secondary)
        .cursor_pointer()
        .hover(|s| s.text_color(p.text))
        .on_click(move |_, window, cx| {
            open_place(Place::cat(cat), cx);
            window.refresh();
        })
        .child(Icon::new(L::ChevronLeft).size(icon::SM))
        .child(cat_name.to_string())
        .into_any_element()
}

/// A sub-page's card in its category: icon, name, one line on what is in it; a click opens it.
fn sub_card(p: &Palette, i: usize, info: &'static nav::SubInfo) -> AnyElement {
    let sub = info.sub;
    let name = crate::i18n::t(info.shown_name());
    let title = if experimental_sub(sub) { format!("{name} ({})", t!("deneysel")) } else { name.to_string() };
    shell(p)
        .id(("settings-sub", i))
        .cursor_pointer()
        .hover(|s| s.bg(p.pressed))
        .on_click(move |_, window, cx| {
            open_place(Place::sub(sub), cx);
            window.refresh();
        })
        .child(card_body(
            p,
            info.icon,
            title.into(),
            Some(crate::i18n::t(info.blurb).into()),
            Some(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary).into_any_element()),
        ))
        .into_any_element()
}

/// Quick search: on/off, its shortcut (recorded like the keyboard shortcuts), web engine,
/// bookmarks.
fn quick_search_cards(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let capture = crate::quick_search::CAPTURE_ACTION;
    let waiting = crate::keymap_editor::capturing(cx).as_deref() == Some(capture);
    let shown: SharedString = if waiting { t!("Tuşlara basın…").into() } else { crate::keymap_editor::pretty(&s.quick_search_keys).into() };
    let keys_desc = match crate::quick_search::problem() {
        Some(rf_win::hotkey::HotkeyError::Taken) if s.quick_search => t!("Bu kısayolu başka bir uygulama kullanıyor (ChatGPT, Gemini, PowerToys…): başka bir kısayol seçin"),
        Some(rf_win::hotkey::HotkeyError::Invalid) if s.quick_search => t!("Bu kısayol kullanılamıyor: Ctrl, Alt, Shift ya da Win ile bir tuş seçin"),
        _ => t!("Değiştirmek için tıklayıp yeni tuşlara basın"),
    };
    let warn = s.quick_search && crate::quick_search::problem().is_some();
    let file_limit = s.quick_search_file_limit();
    let mut file_limits = vec![crate::quick_search::DEFAULT_FILE_RESULT_LIMIT, 15, 30, crate::quick_search::MAX_FILE_RESULT_LIMIT];
    // Show a value chosen in settings.toml even when it is not one of the presets.
    if !file_limits.contains(&file_limit) {
        file_limits.push(file_limit);
        file_limits.sort_unstable();
    }
    // The USB stop hotkey's card pair, right after the quick search's: same recording pill, its own capture action.
    let usb_capture = crate::usb_hotkey::CAPTURE_ACTION;
    let usb_waiting = crate::keymap_editor::capturing(cx).as_deref() == Some(usb_capture);
    let usb_shown: SharedString = if usb_waiting {
        t!("Tuşlara basın…").into()
    } else if s.usb_stop_hotkey_keys.trim().is_empty() {
        t!("Kısayol seçin").into()
    } else {
        crate::keymap_editor::pretty(&s.usb_stop_hotkey_keys).into()
    };
    let usb_keys_desc = match crate::usb_hotkey::problem() {
        Some(rf_win::hotkey::HotkeyError::Taken) if s.usb_stop_hotkey => t!("Bu kısayolu başka bir uygulama kullanıyor (ChatGPT, Gemini, PowerToys…): başka bir kısayol seçin"),
        Some(rf_win::hotkey::HotkeyError::Invalid) if s.usb_stop_hotkey => t!("Bu kısayol kullanılamıyor: Ctrl, Alt, Shift ya da Win ile bir tuş seçin"),
        _ => t!("Değiştirmek için tıklayıp yeni tuşlara basın"),
    };
    let usb_warn = s.usb_stop_hotkey && crate::usb_hotkey::problem().is_some();
    let usb_pill = div()
        .id("usb-keys")
        .px_3()
        .py_1()
        .rounded(px(4.))
        .border_1()
        .border_color(if usb_warn { p.danger } else { p.border })
        .text_sm()
        .cursor_pointer()
        .text_color(if usb_waiting { p.accent } else { p.text })
        .hover(|d| d.bg(p.pressed))
        .when(usb_waiting, |d| d.bg(p.selection))
        .child(usb_shown)
        .on_click(move |_, window, cx| {
            crate::keymap_editor::start(usb_capture.to_string(), cx);
            window.refresh();
        })
        .into_any_element();
    let pill = div()
        .id("qs-keys")
        .px_3()
        .py_1()
        .rounded(px(4.))
        .border_1()
        .border_color(if warn { p.danger } else { p.border })
        .text_sm()
        .cursor_pointer()
        .text_color(if waiting { p.accent } else { p.text })
        .hover(|d| d.bg(p.pressed))
        .when(waiting, |d| d.bg(p.selection))
        .child(shown)
        .on_click(move |_, window, cx| {
            crate::keymap_editor::start(capture.to_string(), cx);
            window.refresh();
        })
        .into_any_element();
    let moved = s.quick_search_bar_moved.is_some();
    let bar_place = div()
        .id("qs-bar-place")
        .px_3()
        .py_1()
        .rounded(px(4.))
        .border_1()
        .border_color(p.border)
        .text_sm()
        .text_color(if moved { p.text } else { p.text_tertiary })
        .when(moved, |d| {
            d.cursor_pointer().hover(|d| d.bg(p.pressed)).on_click(|_, window, cx| {
                crate::settings::update(cx, |s| s.quick_search_bar_moved = None);
                window.refresh();
            })
        })
        .child(t!("Sıfırla"))
        .into_any_element();
    let mut cards = vec![
        card(
            p,
            L::Search,
            "HyperSearch",
            Some(if s.run_in_background {
                t!("Her yerden kısayolla: uygulamalar, dosyalar, klasörler, yer imleri ve web")
            } else {
                t!("Her yerden kısayolla: uygulamalar, dosyalar, klasörler, yer imleri ve web. Pencere kapalıyken de çalışması için Gelişmiş'te arka planda çalışmayı açın")
            }),
            sw("quick-search", p, s.quick_search, |s, v| s.quick_search = v),
        ),
        // (named: the page has two shortcut rows, and both read "Shortcut"; a reader took the second for a duplicate of the first)
        card(p, L::Keyboard, t!("HyperSearch kısayolu"), Some(keys_desc), pill),
        card(
            p,
            L::FolderSearch,
            t!("Dosya ve klasör sonuç sınırı"),
            None,
            dropdown(
                "qs-file-limit",
                p,
                file_limit,
                file_limits.into_iter().map(|n| (n, n.to_string())).collect(),
                |s, v| s.quick_search_file_limit = v,
            ),
        ),
        card(
            p,
            L::Globe,
            t!("Web araması"),
            None,
            dropdown(
                "web-search",
                p,
                s.web_search,
                vec![
                    (crate::settings::WebSearch::Google, "Google".into()),
                    (crate::settings::WebSearch::Bing, "Bing".into()),
                    (crate::settings::WebSearch::DuckDuckGo, "DuckDuckGo".into()),
                    (crate::settings::WebSearch::Brave, "Brave Search".into()),
                    (crate::settings::WebSearch::Yandex, "Yandex".into()),
                ],
                |s, v| s.web_search = v,
            ),
        ),
        card(
            p,
            L::Bookmark,
            t!("Chrome ve Edge yer imlerini de ara"),
            Some(t!("Yer imleri bu bilgisayarda okunur, hiçbir yere gönderilmez")),
            sw("qs-bookmarks", p, s.quick_search_bookmarks, |s, v| s.quick_search_bookmarks = v),
        ),
        card(
            p,
            L::Clock,
            t!("Boşken son kullanılanları göster"),
            Some(t!("Kapalıyken HyperSearch bir şey yazılana kadar boş açılır")),
            sw("qs-recent", p, s.quick_search_recent, |s, v| s.quick_search_recent = v),
        ),
        card(
            p,
            L::Sparkles,
            t!("Çubuk görünümü"),
            Some(t!("HyperSearch, ekranın üst kısmında açılan, yuvarlak köşeli dar bir çubuk olur")),
            sw("qs-bar", p, s.quick_search_bar, |s, v| s.quick_search_bar = v),
        ),
    ];
    if s.quick_search_bar {
        cards.push(card(p, L::Move, t!("Çubuğun yeri"), Some(t!("Çubuğu simgesinden sürükleyin; simgeye çift tıklamak onu kendi yerine döndürür")), bar_place));
    }
    cards.extend([
        card(
            p,
            L::Usb,
            t!("USB sürücüsünü zorla durdur / yeniden bağla"),
            Some(t!("Kısayol ilk çıkarılabilir USB sürücüsünü zorla durdurur; durdurulmuş bir sürücü varsa onu yeniden bağlar. Zorla durdurma yönetici yardımcısını ister")),
            sw("usb-stop-hotkey", p, s.usb_stop_hotkey, |s, v| s.usb_stop_hotkey = v),
        ),
        card(p, L::Keyboard, t!("USB sürücüsünü durdurma kısayolu"), Some(usb_keys_desc), usb_pill),
    ]);
    cards
}

/// The shell switch off: Explorer is the shell again from the next sign-in.
fn shell_off(guard: &std::path::Path) {
    if let Err(e) = rf_win::shell_switch::set(guard, false) {
        log::warn!("shell switch off: {e}");
    }
    // the user's own bare-desktop colour back in the registry (see rf-win's `desktop_colour`)
    if let Some(dir) = crate::settings::app_dir() {
        std::thread::spawn(move || rf_win::desktop_colour::give_back(&dir));
    }
}

/// Warning appended to the shell-mode confirmation when `ShellAppRuntime.exe` is missing (Windows 10).
fn shell_prompt_body(has_runtime: bool) -> String {
    let mut body = t!("Bir sonraki oturum açışında Explorer başlamaz; masaüstü, görev çubuğu ve Başlat rustyfiles'tan gelir. Deneysel: bazı Windows parçaları (bildirimler, bazı uygulamaların açılışı) eksik kalabilir. Geri dönmek için bu anahtarı kapatıp oturumu yeniden açın; oturum açarken Shift basılı tutmak da o seferlik Explorer'ı açar.").to_string();
    // (said on its own: people expected Explorer to close at once and did not know a sign-out is what makes the switch)
    body.push_str("\n\n");
    body.push_str(t!("Şimdi bir şey değişmez: Explorer siz oturumu kapatana kadar çalışmaya devam eder. Geçmek için oturumu kapatıp yeniden açın ya da bilgisayarı yeniden başlatın."));
    if !has_runtime {
        body.push_str("\n\n");
        body.push_str(t!("Uyarı: Bu Windows sürümünde ShellAppRuntime.exe yok (ör. Windows 10). Explorer olmadan Windows Ayarları, Store / UWP uygulamaları ve bazı Aç / Kaydet pencereleri çalışmaz ya da donabilir; \"Explorer'ın yerine, Dock'la\" modunu kullanmanız önerilir."));
    }
    body
}

/// The shell switch on, asked once more first (it changes what Windows starts at the next sign-in); `then` runs after a "yes".
fn ask_shell_on(guard: std::path::PathBuf, window: &mut Window, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    #[cfg(windows)]
    let handle = window.window_handle();
    let rx = crate::prompt::pick_rich(
        t!("rustyfiles Windows kabuğu olsun mu?"),
        shell_prompt_body(rf_win::shell_switch::has_shell_app_runtime()),
        None,
        vec![(t!("Evet, aç").into(), crate::prompt::Kind::Primary), (t!("İptal").into(), crate::prompt::Kind::Normal)],
        window,
        cx,
    );
    cx.spawn(async move |cx| {
        if rx.await == Ok(0) {
            let set = rf_win::shell_switch::set(&guard, true);
            if let Err(e) = &set {
                log::warn!("shell switch on: {e}");
            }
            cx.update(|cx| {
                // the Dock is the shell then: its switch goes on with this one (issue 1085)
                crate::dock_page::switch_on_for_shell(cx);
                then(cx);
                cx.refresh_windows()
            });
            // The switch only takes effect at the next sign-in and Explorer keeps running until then: the sign-out is offered here
            // instead of being left for people to guess (they waited for Explorer to close).
            #[cfg(windows)]
            if set.is_ok() && rf_win::shell_switch::explorer_is_shell() {
                let ask = cx.update_window(handle, |_, window, cx| {
                    crate::prompt::pick_rich(
                        t!("Oturumu şimdi kapatalım mı?"),
                        t!("rustyfiles, oturumu kapatıp yeniden açtığınızda Windows kabuğu olur. Önce açık işlerinizi kaydedin.").to_string(),
                        None,
                        vec![(t!("Oturumu kapat").into(), crate::prompt::Kind::Primary), (t!("Sonra").into(), crate::prompt::Kind::Normal)],
                        window,
                        cx,
                    )
                });
                if let Ok(rx) = ask
                    && rx.await == Ok(0)
                {
                    cx.background_executor()
                        .spawn(async {
                            if let Err(e) = rf_win::dock::power::perform(rf_win::dock::power::Action::SignOut) {
                                log::warn!("shell switch: sign out: {e:#}");
                            }
                        })
                        .detach();
                }
            }
        }
    })
    .detach();
}

/// Where a folder opened from outside goes (`launch_in_new_window`), under "How rustyfiles runs" at the top of General. It was a switch
/// in the Tabs part ("Open folders from other programs in a new window") that people asking on Discord and GitHub could not find.
fn launch_window_card(p: &Palette, s: &Settings) -> AnyElement {
    card(
        p,
        L::AppWindow,
        t!("Başka yerden açılan klasörler"),
        Some(t!("Win+E, masaüstü, Explorer'ın yerine açılan klasörler ve diğer programlar: açık pencerede yeni bir sekmede ya da kendi penceresinde açılır.")),
        dropdown(
            "launch-newwin",
            p,
            s.launch_in_new_window,
            vec![(false, t!("Yeni sekmede").to_string()), (true, t!("Yeni pencerede").to_string())],
            |s, v| s.launch_in_new_window = v,
        ),
    )
}

/// Starting rustyfiles again with no folder (`reuse_window_on_launch`): the open window comes to the front instead of getting a Home tab.
fn reuse_window_card(p: &Palette, s: &Settings) -> AnyElement {
    card(
        p,
        L::AppWindow,
        t!("rustyfiles'ı yeniden başlatmak açık pencereyi öne getirsin"),
        Some(t!("Başlat menüsünden, bir kısayoldan ya da rustyfiles.exe ile klasör vermeden yeniden açınca, açık pencere (küçültülmüşse geri yüklenerek) öne gelir ve yeni sekme eklenmez. Yeni pencere Ctrl+N ile ya da menüden açılır.")),
        sw("reuse-window", p, s.reuse_window_on_launch, |s, v| s.reuse_window_on_launch = v),
    )
}

/// The name of a mode of [`run_mode_card`].
fn run_mode_name(m: crate::run_mode::Mode) -> &'static str {
    use crate::run_mode::Mode;
    match m {
        Mode::Beside => t!("Explorer'ın yanında"),
        Mode::Instead => t!("Explorer'ın yerine"),
        Mode::WithDock => t!("Explorer'ın yerine, Dock'la"),
        Mode::Shell => t!("Windows kabuğu (deneysel)"),
    }
}

/// "How rustyfiles runs" (`run_mode`): the four set-ups people use as one choice at the top of General. Picking one sets the
/// switches below together; they stay for fine control, and the card says "Custom" when they make no mode.
fn run_mode_card(p: &Palette, s: &Settings) -> AnyElement {
    use crate::run_mode::{Facts, Mode};
    let guard = std::env::current_exe().ok().and_then(|e| rf_win::shell_switch::guard_next_to(&e)).filter(|_| !rf_win::package::is_packaged());
    let facts: Facts = crate::run_mode::facts(
        s,
        crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed),
        rf_win::dialogs::starts_with_windows(),
        guard.as_ref().map(|g| rf_win::shell_switch::is_on(g)),
    );
    let now = crate::run_mode::mode_of(&facts);
    let desc = match now {
        Some(Mode::Beside) => t!("rustyfiles bir uygulama gibi açılır; klasörler, Win+E ve Windows'un görev çubuğu Explorer'da kalır."),
        Some(Mode::Instead) => t!("Klasörler ve Win+E rustyfiles'ta açılır; Windows'un görev çubuğu ve masaüstü kalır. rustyfiles Windows'la başlar ve arka planda bekler."),
        Some(Mode::WithDock) => t!("Klasörler ve Win+E rustyfiles'ta açılır; Windows'un görev çubuğu yerine rustyfiles'ın Dock'u, Başlat'ı ve masaüstü gelir. Explorer arkada çalışmaya devam eder."),
        Some(Mode::Shell) => t!("Oturum açınca Explorer hiç başlamaz; masaüstü, Dock, Başlat ve klasörler rustyfiles'tan gelir."),
        None => t!("Anahtarlarınız (Başlangıç ve Dock ve kabuk sayfalarında) bu modlardan birine uymuyor. Bir mod seçmek onları birlikte değiştirir."),
    };
    // one box per mode, side by side (wrapping on a narrow window); "Custom" is a box of its own, shown only while the switches make
    // no mode: it says where the window stands and is not something to pick
    let pp = *p;
    let tile = move |id: &'static str, icon: L, name: &'static str, line: &'static str, selected: bool| {
        div()
            .id(id)
            .px_3()
            .py_2p5()
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(if selected { pp.accent } else { pp.border })
            .when(selected, |d| d.bg(pp.accent.opacity(0.14)))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(Icon::new(icon).size(px(15.)).align_first_line().text_color(if selected { pp.accent } else { pp.text }))
                            .child(div().flex_1().min_w_0().text_sm().child(name)),
                    )
                    .child(div().text_xs().text_color(pp.text_secondary).child(line)),
            )
    };
    let mut tiles: Vec<AnyElement> = Vec::new();
    for m in Mode::ALL.into_iter().filter(|m| *m != Mode::Shell || guard.is_some()) {
        let (id, icon, line) = match m {
            Mode::Beside => ("run-mode-beside", L::AppWindow, t!("Yalnızca uygulama")),
            Mode::Instead => ("run-mode-instead", L::FolderOpen, t!("Klasörler ve Win+E rustyfiles'ta")),
            Mode::WithDock => ("run-mode-dock", L::PanelBottom, t!("Ayrıca Dock, Başlat ve masaüstü")),
            Mode::Shell => ("run-mode-shell", L::Monitor, t!("Explorer hiç başlamaz")),
        };
        let selected = now == Some(m);
        let guard = guard.clone();
        tiles.push(
            tile(id, icon, run_mode_name(m), line, selected)
                .when(!selected, |d| d.cursor_pointer().hover(move |st| st.bg(pp.accent.opacity(0.06))))
                .on_click(move |_, window, cx| {
                    if !selected {
                        choose_run_mode(m, facts, guard.clone(), window, cx);
                    }
                })
                .into_any_element(),
        );
    }
    if now.is_none() {
        tiles.push(tile("run-mode-custom", L::SlidersHorizontal, t!("Özel"), t!("Anahtarlar bir moda uymuyor"), true).into_any_element());
    }
    shell(p)
        .child(card_body(p, L::AppWindow, t!("rustyfiles nasıl çalışsın").into(), Some(desc.into()), None))
        // (equal columns, so the boxes line up: two of them a row for the four modes, three when "Custom" is a fifth)
        .child(div().grid().grid_cols(if tiles.len() > 4 { 3 } else { 2 }).gap_2().px_4().pb_4().children(tiles))
        .into_any_element()
}

/// Sets what a mode of [`run_mode_card`] changes: the plain settings at once, what lives in Windows' registry off this thread, the
/// shell switch through its own question.
fn choose_run_mode(to: crate::run_mode::Mode, now: crate::run_mode::Facts, guard: Option<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
    let running_as_shell = rf_win::shellhost::mode::detect() == rf_win::shellhost::ShellMode::Shell;
    let plan = crate::run_mode::plan(to, &now, running_as_shell);
    let apply = move |cx: &mut App| {
        settings::update(cx, |s| crate::run_mode::apply_settings(s, &plan));
        let (fm, start) = (plan.default_fm, plan.start_with_windows);
        if let (true, Ok(exe)) = (fm.is_some() || start.is_some(), std::env::current_exe().map(|e| rf_win::package::launch_path(&e))) {
            std::thread::spawn(move || {
                if let Some(on) = fm {
                    let classes = rf_win::default_fm::CLASSES;
                    let r = if on { rf_win::default_fm::enable(&exe.display().to_string(), classes) } else { rf_win::default_fm::disable(classes) };
                    if let Err(e) = r {
                        log::warn!("run mode, default file manager: {e:#}");
                    }
                    crate::DEFAULT_FM.store(rf_win::default_fm::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(on) = start
                    && let Err(e) = rf_win::dialogs::set_start_with_windows(&exe, on)
                {
                    log::warn!("run mode, start with Windows: {e}");
                }
            });
        }
        cx.refresh_windows();
    };
    match (plan.shell, guard) {
        (Some(true), Some(g)) => ask_shell_on(g, window, cx, apply),
        (Some(false), Some(g)) => {
            shell_off(&g);
            apply(cx);
        }
        _ => apply(cx),
    }
    if plan.dock_kept_for_now {
        crate::prompt::notice(
            t!("rustyfiles nasıl çalışsın"),
            t!("Bir sonraki oturum açışında Explorer geri gelir. O zamana kadar Dock açık kalır, çünkü şu an Explorer çalışmıyor ve Dock olmadan görev çubuğu olmazdı; sonra Dock ve kabuk sayfasından kapatabilirsiniz.").to_string(),
            window,
            cx,
        );
    }
}

fn general(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    #[cfg(not(target_os = "linux"))]
    let date_help = t!("Uygulama: yakın zamanlar \"5 dakika önce\", eskileri Windows'un biçiminde; Sistem: her zaman Windows'un tarih ve saat biçimi; Evrensel: 2026-11-05 13:45");
    // (on Linux "System" is the date and time format of the user's locale: rf_linux::datefmt)
    #[cfg(target_os = "linux")]
    let date_help = t!("Uygulama: yakın zamanlar \"5 dakika önce\", eskileri sistemin biçiminde; Sistem: her zaman sistemin tarih ve saat biçimi; Evrensel: 2026-11-05 13:45");
    let lang_help = s.language.resolve().is_rtl().then(|| {
        t!("Sağdan sola yerleşim yeni: bazı yerler henüz soldan sağa okunabilir.")
    });
    let mut v = vec![
        card(
            p,
            L::Languages,
            t!("Dil"),
            lang_help,
            dropdown(
                "lang",
                p,
                s.language,
                std::iter::once((Lang::System, t!("Sistem ayarını kullan").to_string()))
                    .chain(Lang::all().into_iter().map(|l| {
                        let label = if l.is_rtl() {
                            format!("{} (beta)", l.native_name())
                        } else {
                            l.native_name().to_string()
                        };
                        (l, label)
                    }))
                    .collect(),
                |s, v| s.language = v,
            ),
        ),
        card(
            p,
            L::CalendarClock,
            t!("Tarih biçimi"),
            Some(date_help),
            dropdown(
                "datefmt",
                p,
                s.date_format,
                vec![
                    (DatePref::Application, t!("Uygulama").into()),
                    (DatePref::System, t!("Sistem").into()),
                    (DatePref::Universal, t!("Evrensel").into()),
                ],
                |s, v| s.date_format = v,
            ),
        ),
    ];
    let startup_dd = dropdown(
        "startup",
        p,
        s.startup,
        vec![
            (StartupPref::Continue, t!("Kaldığınız yerden devam edin").into()),
            (StartupPref::NewTab, t!("Yeni sekme aç").into()),
            (StartupPref::Pages, t!("Belirli sayfaları aç").into()),
        ],
        |s, v| s.startup = v,
    );
    let pages = s.startup_pages.clone();
    let pp = *p;
    part_at(v.len(), Sub::GeneralStartup);
    v.push(expander(
        "startup",
        p,
        L::Power,
        t!("Başlangıç ayarları"),
        None,
        Some(startup_dd),
        move || {
            let mut rows: Vec<AnyElement> = pages
                .iter()
                .enumerate()
                .map(|(i, page)| {
                    let shown = if page.is_empty() { t!("Ana Sayfa").to_string() } else { page.clone() };
                    sub(
                        &pp,
                        &shown,
                        None,
                        button(("sp-del", i), &pp, t!("Kaldır"), move |_, cx| settings::update(cx, |s| {
                            if i < s.startup_pages.len() {
                                s.startup_pages.remove(i);
                            }
                        })),
                    )
                })
                .collect();
            rows.push(sub(
                &pp,
                t!("Belirli sayfalar"),
                Some(t!("\"Belirli sayfaları aç\" seçiliyken açılır.")),
                button("sp-use", &pp, t!("Şu an açık sekmeleri kullan"), |_, cx| {
                    settings::update(cx, |s| {
                        s.startup_pages = s.session_tabs.clone();
                        s.startup = StartupPref::Pages;
                    })
                }),
            ));
            rows
        },
        cx,
    ));
    // the suggestions (suggest.rs): Quick setup on Home, the tips' strip
    v.push(card(
        p,
        L::Wand,
        t!("Hızlı kurulum"),
        Some(t!("Ana Sayfa'nın başında, rustyfiles'tan en iyi şekilde yararlanmak için önerilenler")),
        button("quick-setup", p, t!("Ana Sayfa'da göster"), |_, cx| settings::update(cx, |s| s.quick_setup_closed = false)),
    ));
    v.push(card(
        p,
        L::Sparkles,
        t!("Öneriler"),
        Some(t!("İşe yarayacağı anda pencerenin altında tek satırlık bir öneri: her biri bir kez, günde en fazla bir tane")),
        sw("tips", p, !s.tips_off, |s, v| s.tips_off = !v),
    ));
    part_at(v.len(), Sub::Tabs);
    v.push(card(
        p,
        L::Plus,
        t!("Yeni sekme şunu açar"),
        Some(t!("Ctrl+T, + düğmesi ve sekme menüsü. Sekmeyi çoğalt (Ctrl+Shift+K) her zaman aynı klasörü açar.")),
        dropdown(
            "new-tab-opens",
            p,
            s.new_tab_opens,
            vec![
                (crate::settings::NewTabOpens::Home, t!("Ana sayfa").to_string()),
                (crate::settings::NewTabOpens::Current, t!("Açık olan klasör").to_string()),
                (crate::settings::NewTabOpens::Folder, t!("Seçtiğim klasör").to_string()),
            ],
            |s, v| s.new_tab_opens = v,
        ),
    ));
    // the folder of "Seçtiğim klasör" (D532 on GitHub Discussions)
    if s.new_tab_opens == crate::settings::NewTabOpens::Folder {
        let shown = if s.new_tab_folder.is_empty() { t!("Henüz seçilmedi: yeni sekmeler Ana sayfayı açar").to_string() } else { s.new_tab_folder.clone() };
        v.push(card(
            p,
            L::FolderOpen,
            t!("Yeni sekmenin klasörü"),
            Some(&shown),
            button("new-tab-folder", p, t!("Klasör seç…"), |_, cx| {
                // (on the shell thread, never inside the click: see the index's "Klasör ekle…")
                let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
                let title = t!("Yeni sekmenin klasörü").to_string();
                rf_win::sta::run(move |owner| {
                    let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
                });
                cx.spawn(async move |cx| {
                    let Ok(Some(dir)) = rx.await else { return };
                    let d = dir.to_string_lossy().to_string();
                    cx.update(|cx| settings::update(cx, |s| s.new_tab_folder = d));
                })
                .detach();
            }),
        ));
    }
    v.push(card(
        p,
        L::X,
        t!("Son sekme kapatılınca"),
        Some(t!("Ctrl+W ya da sekmenin X düğmesi, pencerede tek sekme kalmışken")),
        dropdown(
            "last-tab-close",
            p,
            s.last_tab_close,
            vec![(crate::settings::LastTabClose::Window, t!("Pencereyi kapat").to_string()), (crate::settings::LastTabClose::Home, t!("Ana sayfaya dön").to_string())],
            |s, v| s.last_tab_close = v,
        ),
    ));
    v.push(card(p, L::SquarePlus, t!("Yeni sekmede açılan klasöre her zaman geç"), Some(t!("Bu ayar listeden veya kenar çubuğundan yeni sekmede açılan klasörler içindir. Ctrl+T veya artı düğmesi veya sekme menüsüyle açılan sekme her zaman öne gelir.")), sw("focus-tab", p, s.focus_new_tab, |s, v| s.focus_new_tab = v)));
    v.push(card(
        p,
        L::ArrowRight,
        t!("Yeni sekmeler geçerli sekmenin yanında açılsın"),
        Some(t!("Yeni sekmede açılan klasör, Ctrl+T ve artı düğmesi: sekme en sona değil, öndeki sekmenin hemen ardına eklenir")),
        sw("tabs-beside", p, s.new_tabs_beside, |s, v| s.new_tabs_beside = v),
    ));
    part_at(v.len(), Sub::ContextMenu);
    v.push(card(
        p,
        L::PanelLeftOpen,
        t!("Benzer komutlar satırın yanında düğme olarak"),
        Some(t!("Sağ tık menüsünde yönetici olarak çalıştırma, yeni sekmede açma, sola döndürme ve diğer panele taşıma, ana komutun satırının solunda küçük bir düğmedir. Kapalıyken her biri ayrı bir satırdır.")),
        sw("menu-side", p, s.menu_side_buttons, |s, v| s.menu_side_buttons = v),
    ));
    v.push(card(
        p,
        L::ListPlus,
        t!("Sağ tık menüsünde her zaman tüm komutlar"),
        Some(t!("Kapalıyken seyrek kullanılan komutlar (Çoğalt, Kullanan programlar, Kalıcı olarak sil, Kısayol oluştur, takma ad, disk kullanımı…) menüde gösterilmez; Shift+sağ tık hepsini gösterir.")),
        sw("menu-all", p, s.menu_show_all, |s, v| s.menu_show_all = v),
    ));
    part_at(v.len(), Sub::Tabs);
    v.push(card(
        p,
        L::X,
        t!("Sekmelerde kapatma düğmesi"),
        Some(t!("Kapalıyken yer sekmenin adına kalır; sekme orta tıkla ya da Ctrl+W ile kapanır")),
        sw("tab-close-btn", p, s.tab_close_buttons, |s, v| s.tab_close_buttons = v),
    ));
    v.push(card(
        p,
        L::X,
        t!("Sekmeye çift tıklayınca kapat"),
        Some(t!("Kapalıyken çift tık sekmeyi yalnızca öne getirir. Sabitlenmiş sekmeler kapanmaz.")),
        sw("tab-dblclick-close", p, s.double_click_closes_tab, |s, v| s.double_click_closes_tab = v),
    ));
    v.push(card(
        p,
        L::ArrowUpToLine,
        t!("Pencere büyükken sekmeler ekranın üst kenarına kadar"),
        Some(t!("İmleci ekranın en üstüne atıp sekmeye tıklayabilirsiniz. Kapalıyken sekmelerin üstündeki şerit pencereyi tutup çekmek için kalır.")),
        sw("tabs-reach-top", p, s.tabs_reach_top, |s, v| s.tabs_reach_top = v),
    ));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("Yeni sekmede adres çubuğuna yaz"),
        Some(t!("Ctrl+T ve + düğmesi: bir yolu hemen yazabilir ya da yapıştırabilirsiniz")),
        sw("new-tab-address", p, s.new_tab_address, |s, v| s.new_tab_address = v),
    ));
    v.push(card(
        p,
        L::Keyboard,
        t!("Ctrl+1–9 ile sekmeler arasında geç"),
        Some(t!("Ctrl+1–8 ilgili sekmeye geçer; Ctrl+9 son ya da 9. sekmeye geçer.")),
        sw("ctrl-number-tabs", p, s.ctrl_number_tabs, |s, v| s.ctrl_number_tabs = v),
    ));
    if s.ctrl_number_tabs {
        v.push(card(
            p,
            L::ArrowRight,
            t!("Ctrl+9 son sekmeye geçsin"),
            Some(t!("Kapalıyken Ctrl+9, 9. sekmeye geçer.")),
            sw("ctrl-9-last-tab", p, s.ctrl_9_last_tab, |s, v| s.ctrl_9_last_tab = v),
        ));
    }
    v.push(card(
        p,
        L::Settings,
        t!("Ayarlar ve Geri Dönüşüm Kutusu yeni sekmede açılsın"),
        Some(t!("Açık klasör yerinde kalır. Giriş sayfasından ya da bu iki sayfadan birinden açılınca aynı sekmede açılırlar.")),
        sw("pages-new-tab", p, s.pages_in_new_tab, |s, v| s.pages_in_new_tab = v),
    ));
    v.push(card(
        p,
        L::Save,
        t!("Kayıtlı oturumlar bu pencerede açılsın"),
        Some(t!("Sekme menüsünden açılan oturum, yeni pencere yerine bu penceredeki sekmelerin yerini alır (kapanan sekmeler Ctrl+Shift+T ile geri gelir).")),
        sw("session-here", p, s.sessions_in_this_window, |s, v| s.sessions_in_this_window = v),
    ));
    v.push(card(
        p,
        L::ArrowRight,
        t!("Klasör zaten bir sekmede açıksa yenisini açmak yerine o sekmeye geç"),
        None,
        sw("reuse-tab", p, s.reuse_existing_tab, |s, v| s.reuse_existing_tab = v),
    ));

    part_at(v.len(), Sub::TwinPane);
    v.push(section(p, t!("Çift bölme")));
    v.push(card(p, L::Columns2, t!("Yeni sekmeleri çift bölmeyle aç"), None, sw("dual-new", p, s.dual_pane_new_tabs, |s, v| s.dual_pane_new_tabs = v)));
    {
        use crate::settings::DualPaneClose as C;
        v.push(card(
            p,
            L::PanelRightClose,
            t!("Çift bölme kapanınca kapanan bölme"),
            None,
            dropdown(
                "dual-close",
                p,
                s.dual_pane_close,
                vec![(C::Right, t!("Sağdaki").to_string()), (C::Left, t!("Soldaki").to_string()), (C::Inactive, t!("Kullanılmayan").to_string())],
                |s, v| s.dual_pane_close = v,
            ),
        ));
    }
    if s.dual_pane_new_tabs {
        v.push(card(
            p,
            L::Square,
            t!("\"Klasörde göster\" istekleri tek bölmede açılsın"),
            Some(t!("Başka bir program (örneğin tarayıcının indirilenleri) bir dosyayı klasöründe göstermek istediğinde sekme tek bölmeyle açılır, seçili dosya kolayca görünür")),
            sw("reveal-single", p, s.reveal_single_pane, |s, v| s.reveal_single_pane = v),
        ));
    }
    v.push(card(
        p,
        L::FolderOpen,
        t!("Çift bölmede her bölmenin yolu"),
        Some(t!("Her bölmenin üstünde kendi klasörünün yolu durur; adres çubuğu yalnızca etkin bölmeninkini gösterir")),
        sw("dual-paths", p, s.dual_pane_paths, |s, v| s.dual_pane_paths = v),
    ));
    v.push(card(
        p,
        L::ArrowLeft,
        t!("Çift bölmede her bölmenin Geri ve Yukarı düğmeleri"),
        Some(t!("Her bölmenin üstündeki şeritte yalnızca o bölmeyi yöneten küçük Geri ve Yukarı düğmeleri durur; bölme yolları kapalı olsa da şerit görünür.")),
        sw("pane-nav-buttons", p, s.pane_nav_buttons, |s, v| s.pane_nav_buttons = v),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmede sekmede iki bölmenin klasörü"),
        Some(t!("Çift bölmeli sekme başlığında her iki bölmenin klasörünü gösterir (sol bölme önce); etkin bölmenin kısmı vurgulanır")),
        sw("dual-tab-titles", p, s.dual_pane_tab_titles, |s, v| s.dual_pane_tab_titles = v),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmeli sekmenin üzerine gelince öbür bölmenin klasörü"),
        Some(t!("İşaretçi çift bölmeli bir sekmenin üzerindeyken, başlıkta görünmeyen bölmenin klasörü sekmenin altında açılan bir kartta yazar")),
        sw("dual-tab-card", p, s.dual_pane_tab_card, |s, v| s.dual_pane_tab_card = v),
    ));
    v.push(card(
        p,
        L::SquareSplitHorizontal,
        t!("Çift bölme yönü"),
        None,
        dropdown(
            "dual-dir",
            p,
            s.dual_pane_vertical,
            vec![(true, t!("Yan yana").into()), (false, t!("Alt alta").into())],
            |s, v| s.dual_pane_vertical = v,
        ),
    ));

    part_at(v.len(), Sub::ContextMenu);
    v.push(section(p, t!("Sağ tık menüsü")));
    let m = s.menu.clone();
    let pp = *p;
    v.push(expander(
        "ctx",
        p,
        L::SquareMenu,
        t!("Bağlam menüsü seçenekleri"),
        Some(t!("Menüde hangi komutların görüneceği")),
        None,
        move || {
            type Set = fn(&mut Settings, bool);
            let rows: [(&str, bool, Set); 20] = [
                (t!("Yeni sekmede aç"), m.open_in_new_tab, |s, v| s.menu.open_in_new_tab = v),
                (t!("Yeni sekmede arka planda aç"), m.open_in_background_tab, |s, v| s.menu.open_in_background_tab = v),
                (t!("Yeni pencerede aç"), m.open_in_new_window, |s, v| s.menu.open_in_new_window = v),
                (t!("Öğe yolunu kopyala"), m.copy_path, |s, v| s.menu.copy_path = v),
                (t!("Kısayol oluştur"), m.create_shortcut, |s, v| s.menu.create_shortcut = v),
                (t!("Kenar çubuğuna sabitle"), m.pin, |s, v| s.menu.pin = v),
                (t!("Sıkıştır / Çıkar"), m.compress, |s, v| s.menu.compress = v),
                (t!("Dönüştür"), m.convert, |s, v| s.menu.convert = v),
                (t!("Etiketler"), m.tags, |s, v| s.menu.tags = v),
                (t!("Seç"), m.select, |s, v| s.menu.select = v),
                (t!("Rafa ekle"), m.shelf, |s, v| s.menu.shelf = v),
                (t!("Terminalde aç"), m.terminal, |s, v| s.menu.terminal = v),
                (t!("Gönder"), m.send_to, |s, v| s.menu.send_to = v),
                (t!("Yazdır"), m.print, |s, v| s.menu.print = v),
                (t!("Klasöre taşı"), m.move_to, |s, v| s.menu.move_to = v),
                (t!("Git alt menüsü (depo başlat, klonla)"), m.git_menu, |s, v| s.menu.git_menu = v),
                (t!("Aç"), m.open, |s, v| s.menu.open = v),
                (t!("Özellikler"), m.properties, |s, v| s.menu.properties = v),
                (t!("Yenile"), m.refresh, |s, v| s.menu.refresh = v),
                (t!("Gizli öğeleri göster"), m.show_hidden, |s, v| s.menu.show_hidden = v),
            ];
            rows.into_iter()
                .enumerate()
                .map(|(i, (label, on, set))| {
                    // (Create shortcut is one of the seldom-used commands, which come with Shift+F10 (Shift+right-click is Windows' classic menu, issue 833): said here, where its switch is, since
                    // a Discord report took the switch for broken)
                    let hint = (label == t!("Kısayol oluştur")).then(|| t!("Shift+sağ tık ya da Shift+F10 ile gelir, ya da \"Sağ tık menüsünde her zaman tüm komutlar\" açıkken"));
                    sub(&pp, label, hint, switch(("ctx-sw", i), &pp, on, move |_, cx| settings::update(cx, |s| set(s, !on))))
                })
                .collect()
        },
        cx,
    ));
    v.push(card(
        p,
        L::Replace,
        t!("Dönüştürme halkası"),
        Some(t!("Bir dosyaya orta tıklayınca ya da dosyaları sürüklerken geldikleri klasörde bir an durunca biçimler imlecin çevresinde açılır. Bir biçimde uzun durunca dönüştürme ayarları açılır.")),
        sw("convert-ring", p, s.menu.convert_ring, |s, v| s.menu.convert_ring = v),
    ));
    v.push(card(
        p,
        L::Ellipsis,
        t!("Kabuk uzantılarını alt menüye taşı"),
        Some(t!("Kapalıyken diğer uygulamaların öğeleri menünün sonunda listelenir.")),
        sw("shell-sub", p, s.menu.shell_submenu, |s, v| s.menu.shell_submenu = v),
    ));
    // the icon buttons' row as ordinary rows (2026-12-14)
    v.push(card(
        p,
        L::Rows3,
        t!("Simge düğmeleri yerine satırlar"),
        Some(t!("Menünün üstündeki simge düğmeleri (kes, kopyala, yapıştır, yeniden adlandır, sil…) gösterilmez; bu komutlar menünün başında adları ve kısayollarıyla satır olarak listelenir.")),
        sw("quick-rows", p, s.menu.quick_as_rows, |s, v| s.menu.quick_as_rows = v),
    ));
    // Windows' pictures in the menus without the rest of the Explorer look (issue 407); in that look they are there already
    if !s.windows_file_explorer_theme {
        v.push(card(
            p,
            L::Image,
            t!("Menülerde Windows simgeleri"),
            Some(t!("Sağ tık menülerinde Windows Dosya Gezgini'nin simgeleri, görünümün geri kalanı değişmeden")),
            sw("menu-win-icons", p, s.menu_windows_icons, |s, v| s.menu_windows_icons = v),
        ));
    }
    v.push(card(
        p,
        L::ListFilter,
        t!("Aynı komut iki menüde de varsa klasik olanı göster"),
        Some(t!("Bazı uygulamalar (NanaZip gibi) komutlarını hem Windows 11'in yeni menüsüne hem klasik menüye ekler; menüde yalnızca biri gösterilir. Kapalıyken yeni menüdeki, açıkken klasik menüdeki kalır.")),
        sw("classic-cmds", p, s.menu.prefer_classic_commands, |s, v| s.menu.prefer_classic_commands = v),
    ));
    v.push(card(
        p,
        L::Layers,
        t!("Programların komutları"),
        Some(t!("Windows 11'in yeni menüsündekiler, klasik menüdekiler ya da ikisi birden.")),
        dropdown(
            "program-cmds",
            p,
            s.menu.program_commands,
            vec![
                (ProgramCommands::Both, t!("İkisi de").to_string()),
                (ProgramCommands::NewMenu, t!("Yalnızca yeni menü").to_string()),
                (ProgramCommands::Classic, t!("Yalnızca klasik menü").to_string()),
            ],
            |s, v| s.menu.program_commands = v,
        ),
    ));
    v.push(hidden_commands_card(p, s));
    v.push(card(
        p,
        L::Menu,
        t!("Her zaman klasik Windows menüsü"),
        Some(t!("Sağ tık, rustyfiles'ın menüsü yerine Windows'un klasik menüsünü açar")),
        sw("always-classic", p, s.menu.always_classic, |s, v| s.menu.always_classic = v),
    ));
    // (Shift+right-click opened the classic menu until issue 833; kept as a choice, off)
    v.push(card(
        p,
        L::Menu,
        t!("Shift+sağ tık Windows'un klasik menüsünü açsın"),
        Some(t!("Kapalıyken Shift+sağ tık rustyfiles'ın menüsünü bütün komutlarıyla açar.")),
        sw("shift-classic", p, s.menu.shift_classic, |s, v| s.menu.shift_classic = v),
    ));
    v.push(card(
        p,
        L::Clock,
        t!("Son kullanılanlarda rustyfiles menüsü"),
        Some(t!("Giriş sayfasındaki son kullanılan öğelere sağ tıklayınca Windows'un menüsü yerine rustyfiles'ın menüsü açılır")),
        sw("home-recent-menu", p, s.menu.home_recent_own_menu, |s, v| s.menu.home_recent_own_menu = v),
    ));
    v.push(card(
        p,
        L::Zap,
        t!("Menüyü önceden hazırla"),
        Some(t!("İşaretçi bir öğenin üzerinde durunca menüsü arka planda hazırlanır; sağ tık onu hemen açar. Windows'un kabuk uzantıları sağ tıklanmayan öğeler için de çalışır.")),
        sw("prepare-menu", p, s.menu.prepare_on_hover, |s, v| s.menu.prepare_on_hover = v),
    ));

    part_at(v.len(), Sub::Scrolling);
    v.push(section(p, t!("Kaydırma")));
    v.push(card(p, L::ChevronsUpDown, t!("Akıcı kaydırma"), None, sw("smooth", p, s.smooth_scroll, |s, v| s.smooth_scroll = v)));
    // HyperMouse: the pointer's motion blur and shake to find, both drawn by the `--cursor-blur` helper (cursor_blur)
    part_at(v.len(), Sub::HyperMouse);
    v.push(cursor_blur_card(p, s, cx));
    v.push(card(
        p,
        L::ScanEye,
        t!("Sallayınca imleci büyüt"),
        Some(t!("Mac'teki gibi: fareyi hızlıca sağa sola sallayınca imleç büyür, kaybolduğunda kolayca bulunur; durunca eski boyutuna döner.")),
        sw("cursor-shake", p, s.cursor_shake, |s, v| s.cursor_shake = v),
    ));
    part_at(v.len(), Sub::Shortcuts);
    v.push(card(
        p,
        L::ClipboardPaste,
        t!("Win+V ile rustyfiles pano geçmişini aç"),
        Some(t!("rustyfiles çalışırken kopyaladıklarınızı yalnızca bellekte tutar. Kapatınca geçmiş silinir. rustyfiles kabuğunda Windows tuşunun Başlat’ı açması gerekir.")),
        sw("clipboard-history", p, s.shell_clip_panel, |s, v| s.shell_clip_panel = v),
    ));
    v.push(card(
        p,
        L::Keyboard,
        t!("Win+. ile rustyfiles emoji panelini aç"),
        Some(t!("rustyfiles çalışırken Dosya Gezgini ile birlikte de kullanabilirsiniz. Pano geçmişini açmaz.")),
        sw("emoji-panel", p, s.emoji_panel, |s, v| s.emoji_panel = v),
    ));
    v.push(card(
        p,
        L::Keyboard,
        t!("Tab ile sekmeler, kenar çubuğu ve paneller arasında dolaş"),
        Some(t!("Tab ve Shift+Tab sırayla sekme çubuğuna (Sol/Sağ sekme seçer, Enter getirir), kenar çubuğuna (klasör ağacı ya da yerler; oklar gezinir, Enter açar), sol ve sağ panele geçer. Odaklanan yer bir çerçeveyle gösterilir.")),
        sw("tab-focus-cycle", p, s.tab_focus_cycle, |s, v| s.tab_focus_cycle = v),
    ));
    v.extend(crate::snip::settings_cards(p, s));
    // the season's decorations (seasonal.rs): the switch is always here; what it says follows the season an update turned on
    part_at(v.len(), Sub::GeneralSeasonal);
    v.push(card(
        p,
        L::Snowflake,
        t!("Yılbaşı süsleri"),
        Some(if crate::seasonal::season_now().is_some() {
            t!("10 Aralık ile 7 Ocak arasında Dock'un adalarının üstünde kar, arama kutularında buz olur. Hareket etmez, ek bir yük getirmez.")
        } else {
            t!("Şu an süslerin dönemi değil; bir sonraki dönem bir güncellemeyle gelir.")
        }),
        sw("seasonal-decor", p, s.seasonal_decor, |s, v| s.seasonal_decor = v),
    ));
    // the Dock on its own (issues 2525, 2667): the snow on the taskbar can go while the windows keep their frost
    v.push(card(
        p,
        L::PanelBottom,
        t!("No decorations on the Dock"),
        Some(t!("The Dock and its Start menu stay without snow and frost, while the file manager's windows and HyperSearch keep the decorations.")),
        sw("seasonal-decor-no-dock", p, s.seasonal_decor_no_dock, |s, v| s.seasonal_decor_no_dock = v),
    ));
    // snow falling over the desktop (seasonal.rs): its own switch, off by default, because it moves and asks for frames
    v.push(seasonal_snow_card(p, s, cx));
    v
}

/// One falling-snow slider: which setting, its slider id (0..=4 HyperGlass, 5 and 6 the Dock's, 7..=9 the pointer
/// blur's), its range and step. The slider's positions are the steps between the ends.
#[derive(Clone, Copy)]
enum SnowKnob {
    Amount,
    Size,
    Speed,
    Sway,
}

impl SnowKnob {
    const ALL: [SnowKnob; 4] = [SnowKnob::Amount, SnowKnob::Size, SnowKnob::Speed, SnowKnob::Sway];

    fn id(self) -> usize {
        10 + self as usize
    }

    fn range(self) -> (u16, u16, u16) {
        use crate::settings::SnowConfig;
        match self {
            SnowKnob::Amount => (SnowConfig::AMOUNT.0, SnowConfig::AMOUNT.1, 10),
            SnowKnob::Size => (SnowConfig::SIZE.0, SnowConfig::SIZE.1, 5),
            SnowKnob::Speed => (SnowConfig::SPEED.0, SnowConfig::SPEED.1, 5),
            SnowKnob::Sway => (SnowConfig::SWAY.0, SnowConfig::SWAY.1, 5),
        }
    }

    fn get(self, s: &Settings) -> u16 {
        let snow = s.snow();
        match self {
            SnowKnob::Amount => snow.amount,
            SnowKnob::Size => snow.size,
            SnowKnob::Speed => snow.speed,
            SnowKnob::Sway => snow.sway,
        }
    }

    fn set(self, s: &mut Settings, v: u16) {
        match self {
            SnowKnob::Amount => s.seasonal_snow_amount = v,
            SnowKnob::Size => s.seasonal_snow_size = v,
            SnowKnob::Speed => s.seasonal_snow_speed = v,
            SnowKnob::Sway => s.seasonal_snow_sway = v,
        }
    }

    fn title(self) -> &'static str {
        match self {
            SnowKnob::Amount => t!("Kar tanesi sayısı"),
            SnowKnob::Size => t!("Kar tanesi boyutu"),
            SnowKnob::Speed => t!("Düşme hızı"),
            SnowKnob::Sway => t!("Yana salınım"),
        }
    }

    fn desc(self) -> &'static str {
        match self {
            SnowKnob::Amount => t!("1920x1080 bir masaüstündeki kar tanesi sayısı. Daha büyük masaüstlerine alanına göre daha fazlası düşer, ama hiçbir zaman 320'den çok değil."),
            SnowKnob::Size => t!("Kar tanelerinin büyüklüğü, olağan karın yüzdesi olarak."),
            SnowKnob::Speed => t!("Karın ne kadar hızlı yağdığı, olağan karın yüzdesi olarak."),
            SnowKnob::Sway => t!("Kar tanelerinin düşerken ne kadar yana savrulduğu. Sıfırda dümdüz düşerler."),
        }
    }

    fn shown(self, v: u16) -> String {
        match self {
            SnowKnob::Amount => v.to_string(),
            _ => crate::i18n::pct(f32::from(v)),
        }
    }
}

/// "Snow falling on the desktop": the switch, and its four sliders under it, shown whether the switch is on or not, so
/// the snow can be set up before it is turned on. A step applies at once (`update_live`): the desktop reads the file
/// again once the steps settle, as the pointer blur's sliders do.
fn seasonal_snow_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let toggle = sw("seasonal-desktop-snow", p, s.seasonal_desktop_snow, |s, v| s.seasonal_desktop_snow = v);
    let mut rows: Vec<AnyElement> = Vec::new();
    for knob in SnowKnob::ALL {
        let (lo, hi, step) = knob.range();
        let value = knob.get(s);
        let spec = SliderSpec {
            id: knob.id(),
            max: ((hi - lo) / step) as u8,
            big: 5,
            get: std::rc::Rc::new(move |cx| ((knob.get(cx.global::<Settings>()) - lo) / step) as u8),
            apply: std::rc::Rc::new(move |pos, cx| {
                let v = (lo + u16::from(pos) * step).min(hi);
                if knob.get(cx.global::<Settings>()) != v {
                    settings::update_live(cx, move |s| knob.set(s, v));
                }
            }),
            release: Some(std::rc::Rc::new(|cx| settings::update(cx, |_| {}))),
        };
        let control = h_flex()
            .gap_3()
            .items_center()
            .child(slider_for(spec, p, ((value - lo) / step) as u8, hg_focus(cx, knob.id()), slider_dragged(cx, knob.id())))
            .child(div().w(px(40.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(knob.shown(value)))
            .into_any_element();
        rows.push(sub(p, knob.title(), Some(knob.desc()), control));
    }
    shell(p)
        .child(card_body(
            p,
            L::Snowflake,
            t!("Masaüstüne kar yağsın").into(),
            Some(t!("Mevsim sürdükçe duvar kâğıdının üzerine, simgelerin arkasına kar yağar. Tam ekran bir program masaüstünü kapladığında durur ve Animasyonlar ayarına uyar.").into()),
            Some(toggle),
        ))
        .child(div().h(px(1.)).bg(p.divider))
        .child(v_flex().py_1().children(rows))
        .into_any_element()
}

/// Background tint presets (Files' "Background color").
const TINTS: [(&str, u32); 15] = [
    ("Altın sarısı", 0xC19C00),
    ("Turuncu", 0xCA5010),
    ("Tuğla kırmızısı", 0xA4262C),
    ("Kırmızı", 0xD13438),
    ("Gül", 0xE3008C),
    ("Mor", 0x881798),
    ("İris", 0x8764B8),
    ("Mavi", 0x0078D4),
    ("Deniz", 0x038387),
    ("Nane", 0x00B294),
    ("Yeşil", 0x107C10),
    ("Kamuflaj", 0x486860),
    ("Fırtına", 0x4C4A48),
    ("Mavi gri", 0x515C6B),
    ("Gri", 0x7A7574),
];

/// The background material card. While Glass is in use (chosen, or forced for this run) a note under it says what the material
/// costs; if the engine gave up on a window, another note says why that window is on Mica.
/// The letter of a drive's root ("V:" or "V:\"), in capitals; `None` for any other path.
pub(crate) fn drive_letter(path: &std::path::Path) -> Option<char> {
    let s = path.to_string_lossy();
    let rest = s.strip_suffix(['\\', '/']).unwrap_or(&s);
    let mut c = rest.chars();
    match (c.next(), c.next(), c.next()) {
        (Some(l), Some(':'), None) if l.is_ascii_alphabetic() => Some(l.to_ascii_uppercase()),
        _ => None,
    }
}

/// Hides a drive from the lists of places, or shows it again: the setting's letters, each once, in order.
pub(crate) fn set_drive_hidden(s: &mut Settings, letter: char, hide: bool) {
    let mut mask = rf_win::drives::mask_of_letters(&s.hidden_drives);
    if let Some(bit) = rf_win::drives::letter_bit(letter) {
        if hide { mask |= bit } else { mask &= !bit }
    }
    s.hidden_drives = rf_win::drives::letters_of_mask(mask).into_iter().map(String::from).collect();
}

/// Which drives are listed: a button per drive letter that is there now (and per letter the setting names, there or not), pressed
/// in while the drive is hidden.
fn hidden_drives_card(p: &Palette, s: &Settings) -> AnyElement {
    let hidden = rf_win::drives::mask_of_letters(&s.hidden_drives);
    let by_explorer = rf_win::drives::policy_hidden();
    let present = rf_win::drives::drive_mask();
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end();
    for (i, letter) in rf_win::drives::letters_of_mask(present | hidden).into_iter().enumerate() {
        let bit = rf_win::drives::letter_bit(letter).unwrap_or(0);
        let (off, forced) = (hidden & bit != 0, by_explorer & bit != 0);
        row = row.child(
            h_flex()
                .id(("drive-hide", i))
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(if off { p.accent } else { p.border })
                .bg(p.hover)
                .text_sm()
                .when(off || forced, |d| d.text_color(p.text_secondary))
                .cursor_pointer()
                .hover(|d| d.bg(p.pressed))
                .child(Icon::new(if off || forced { L::EyeOff } else { L::Eye }).size(icon::SM))
                .child(format!("{letter}:"))
                .on_click(move |_, _, cx| settings::update(cx, move |s| set_drive_hidden(s, letter, !off))),
        );
    }
    card(
        p,
        L::HardDrive,
        t!("Gizlenen sürücüler"),
        Some(t!("Gizlediğiniz sürücü kenar çubuğunda, Ana Sayfa'da ve adres çubuğunun sürücü listesinde görünmez; adresini yazarak yine açabilirsiniz. Explorer'ın gizlediği sürücüler burada da gizlidir.")),
        row.into_any_element(),
    )
}

/// Programs' commands left out of the right-click menu one by one: a button per command seen in a menu since rustyfiles started (and
/// per command hidden, seen or not), pressed in while it is hidden; a click hides or shows it.
/// The More menu's commands, each a button that leaves it out of the menu or brings it back (issue 406: a command switched off on the
/// bar falls into More, as it always did; this is for the ones not wanted anywhere). Exit has its own switch above.
fn more_hidden_row(p: &Palette, bar_hidden: &[String]) -> AnyElement {
    const MORE: [(&str, &str); 8] = [
        ("undo", "Geri al"),
        ("redo", "Yinele"),
        ("selectall", "Tümünü seç"),
        ("selectnone", "Hiçbirini seçme"),
        ("invertsel", "Seçimi tersine çevir"),
        ("selectsame", "Aynı türdekileri seç"),
        ("props", "Özellikler"),
        ("settings", "Ayarlar"),
    ];
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end();
    for (i, (key, label)) in MORE.into_iter().enumerate() {
        // the chips are drawn by hand, so the card builders never note them: note each command for the search (issue 3448)
        note_setting(crate::i18n::t(label), None);
        let name = format!("{}{key}", crate::ctx_menu::MORE_HIDE_PREFIX);
        let off = bar_hidden.iter().any(|h| *h == name);
        row = row.child(
            h_flex()
                .id(("more-hide", i))
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(if off { p.accent } else { p.border })
                .bg(p.hover)
                .text_sm()
                .when(off, |d| d.text_color(p.text_secondary))
                .cursor_pointer()
                .hover(|d| d.bg(p.pressed))
                .child(Icon::new(if off { L::EyeOff } else { L::Eye }).size(icon::SM))
                .child(crate::i18n::t(label).to_string())
                .on_click(move |_, _, cx| {
                    let name = name.clone();
                    settings::update(cx, move |s| {
                        if off {
                            s.toolbar_hidden.retain(|h| *h != name);
                        } else if !s.toolbar_hidden.contains(&name) {
                            s.toolbar_hidden.push(name);
                        }
                    })
                }),
        );
    }
    sub(p, t!("Diğer menüsünden gizlenenler"), Some(t!("Bir komuta tıklayınca Diğer menüsünde gösterilmez; yeniden tıklayınca yine gösterilir. Çubuktan kaldırılan komutlar Diğer'e düşer.")), row.into_any_element())
}

fn hidden_commands_card(p: &Palette, s: &Settings) -> AnyElement {
    use crate::ctx_menu::CommandOrigin;
    let mut all: Vec<(String, String, Option<CommandOrigin>)> = crate::ctx_menu::seen_commands().into_iter().map(|(k, shown, o)| (k, shown, Some(o))).collect();
    for h in &s.menu.hidden_commands {
        if !all.iter().any(|(k, _, _)| k == h) {
            all.push((h.clone(), h.clone(), None));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end();
    if all.is_empty() {
        row = row.child(div().text_sm().text_color(p.text_tertiary).child(t!("Henüz bir menü açılmadı")));
    }
    for (i, (key, shown, origin)) in all.into_iter().enumerate() {
        let off = s.menu.hidden_commands.contains(&key);
        let tip: SharedString = match origin {
            Some(CommandOrigin::NewMenu) => t!("Windows 11'in yeni menüsünden").into(),
            Some(CommandOrigin::Classic) => t!("Klasik menüden").into(),
            None => t!("Gizli").into(),
        };
        row = row.child(
            h_flex()
                .id(("cmd-hide", i))
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(if off { p.accent } else { p.border })
                .bg(p.hover)
                .text_sm()
                .when(off, |d| d.text_color(p.text_secondary))
                .cursor_pointer()
                .hover(|d| d.bg(p.pressed))
                .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
                .child(Icon::new(if off { L::EyeOff } else { L::Eye }).size(icon::SM))
                .child(div().max_w(px(260.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(shown))
                .on_click(move |_, _, cx| {
                    let key = key.clone();
                    settings::update(cx, move |s| {
                        if off {
                            s.menu.hidden_commands.retain(|h| *h != key);
                        } else if !s.menu.hidden_commands.contains(&key) {
                            s.menu.hidden_commands.push(key);
                        }
                    })
                }),
        );
    }
    card(
        p,
        L::EyeOff,
        t!("Gizlenen komutlar"),
        Some(t!("Bir komuta tıklayınca sağ tık menüsünde gösterilmez; yeniden tıklayınca yine gösterilir. Burada rustyfiles açıldığından beri menülerde görülen komutlar ve gizlenenler var.")),
        row.into_any_element(),
    )
}

/// The cloud and WSL places hidden from the sidebar one by one (its menu: "Hide this place"): a click shows one again.
fn hidden_places_card(p: &Palette, s: &Settings) -> AnyElement {
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end();
    for (i, path) in s.hidden_places.iter().enumerate() {
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
        let key = path.clone();
        row = row.child(
            h_flex()
                .id(("place-hide", i))
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(p.accent)
                .bg(p.hover)
                .text_sm()
                .text_color(p.text_secondary)
                .cursor_pointer()
                .hover(|d| d.bg(p.pressed))
                .child(Icon::new(L::EyeOff).size(icon::SM))
                .child(name)
                .on_click(move |_, _, cx| {
                    let key = key.clone();
                    settings::update(cx, move |s| s.hidden_places.retain(|h| *h != key))
                }),
        );
    }
    card(
        p,
        L::Cloud,
        t!("Kenar çubuğunda gizlenen konumlar"),
        Some(t!("Kenar çubuğunda tek tek gizlediğiniz konumlar. Birine tıklayınca yeniden görünür.")),
        row.into_any_element(),
    )
}

/// The colours offered for the accent (Fluent's own set): blue, purple, magenta, red, orange, yellow, green, teal, grey.
pub(crate) const ACCENT_CHOICES: [u32; 9] = [0x0078D4, 0x8764B8, 0xE3008C, 0xE81123, 0xF7630C, 0xFFB900, 0x107C10, 0x00B7C3, 0x69797E];

/// What the accent setting holds after the user wrote a colour of their own: the colour as it is kept, or what to tell them.
pub(crate) fn accent_answer(text: &str) -> Result<String, String> {
    rf_win::accent::parse_hex(text).map(rf_win::accent::to_hex).ok_or_else(|| t!("Rengi #RRGGBB biçiminde yazın, örneğin #F7630C.").to_string())
}

/// The accent colour: Windows' own, one of a few, or any colour written as #RRGGBB.
fn accent_card(p: &Palette, s: &Settings) -> AnyElement {
    let current = rf_win::accent::parse_hex(&s.accent_color);
    let chip = |id: &'static str, label: &'static str, on: bool, p: &Palette| {
        div()
            .id(id)
            .h(px(28.))
            .px_3()
            .flex()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(if on { p.accent } else { p.border })
            .bg(p.hover)
            .text_sm()
            .cursor_pointer()
            .hover(|d| d.bg(p.pressed))
            .child(label)
    };
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end().child(chip("accent-windows", t!("Windows'un rengi"), current.is_none(), p).on_click(|_, _, cx| settings::update(cx, |s| s.accent_color.clear())));
    // the swatches as one block: on a narrow window they go down a line together, not one by one (Discord, 2026-12-01: "the accent
    // colour row wraps too much")
    let mut swatches = h_flex().flex_shrink_0().gap_2().items_center();
    for (i, c) in ACCENT_CHOICES.into_iter().enumerate() {
        let on = current == Some(c);
        swatches = swatches.child(
            div()
                .id(("accent-choice", i))
                .size(px(24.))
                .rounded_full()
                .bg(gpui::rgb(c))
                .border_2()
                .border_color(if on { p.text } else { gpui::transparent_black() })
                .cursor_pointer()
                .on_click(move |_, _, cx| settings::update(cx, move |s| s.accent_color = rf_win::accent::to_hex(c))),
        );
    }
    row = row.child(swatches);
    let custom = current.is_some_and(|c| !ACCENT_CHOICES.contains(&c));
    let shown = s.accent_color.clone();
    row = row.child(chip("accent-own", t!("Kendi rengim…"), custom, p).on_click(move |_, window, cx| {
        crate::prompt::show(
            t!("Vurgu rengi"),
            Some(t!("Rengi #RRGGBB biçiminde yazın, örneğin #F7630C.").to_string()),
            Some((shown.clone(), "#F7630C".to_string())),
            vec![
                crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, |text, _, cx| {
                    let color = accent_answer(&text.unwrap_or_default())?;
                    settings::update(cx, move |s| s.accent_color = color);
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }));
    card(
        p,
        L::Palette,
        t!("Vurgu rengi"),
        Some(t!("Düğmelerin, seçimin ve vurguların rengi: Windows'unki, hazır renklerden biri ya da kendi yazdığınız renk.")),
        row.into_any_element(),
    )
}

/// "HyperGlass (GPU only)": the product name, and that it is drawn by the graphics card only.
fn glass_choice_label() -> String {
    format!("HyperGlass ({})", t!("yalnızca GPU"))
}

fn backdrop_card(p: &Palette, s: &Settings) -> AnyElement {
    // On a Windows without materials (before Windows 11 22H2, issue 24) the windows are "Solid" whatever was chosen, and that is the
    // one choice shown: a list of four materials that all look the same would be a lie.
    let choices = if crate::settings::materials_available() {
        vec![
            (BackdropPref::Mica, "Mica".into()),
            (BackdropPref::MicaAlt, "Mica Alt".into()),
            (BackdropPref::Acrylic, t!("Akrilik").into()),
            (BackdropPref::Solid, t!("Düz").into()),
            // a product name: only the "(GPU only)" is translated
            (BackdropPref::Glass, glass_choice_label()),
        ]
    } else {
        // Windows 10: Acrylic and HyperGlass for the main window only (issue 78); Mica left the window see-through there
        vec![
            (BackdropPref::Solid, t!("Düz").into()),
            (BackdropPref::Acrylic, t!("Akrilik").into()),
            (BackdropPref::Glass, glass_choice_label()),
        ]
    };
    // (HyperGlass stays the shown choice while the graphics card is missing and Acrylic stands in for it; choosing it again tries the
    // glass once more, see `rf_settings::glass_gpu`)
    let shown = if s.backdrop == BackdropPref::Glass { BackdropPref::Glass } else { s.backdrop_in_use() };
    let control = dropdown("backdrop", p, shown, choices, |s, v| {
        if v == BackdropPref::Glass {
            crate::settings::set_glass_no_device(false);
        }
        s.backdrop = v
    });
    let mut notes: Vec<String> = Vec::new();
    if s.backdrop == BackdropPref::Glass {
        match crate::settings::glass_gpu_block() {
            Some(true) => notes.push(t!("HyperGlass yalnızca ekran kartıyla çizilir. Arayüz işlemciyle çizilirken (Gelişmiş › Performans › Çizim yöntemi) yerine Akrilik kullanılır.").to_string()),
            Some(false) => notes.push(t!("Bu bilgisayarın ekran kartı HyperGlass'ı çizemiyor (Direct3D 11 gerekir); yerine Akrilik kullanılıyor. HyperGlass'ı yeniden seçmek bir kez daha dener.").to_string()),
            None => {}
        }
    }
    if !crate::settings::materials_available() && s.backdrop_in_use() != BackdropPref::Solid {
        notes.push(t!("Bu Windows sürümünde malzeme yalnızca ana pencereye uygulanır; menüler ve açılır pencereler düz kalır.").to_string());
    }
    if s.backdrop_in_use() == BackdropPref::Glass || crate::glass::forced() {
        notes.push(t!("Pencerenin arkasındaki görüntüyü gerçek cam gibi büker ve buzlar. Ekranı canlı izleyip her değişiklikte yeniden çizdiği için Mica'dan daha fazla ekran kartı ve pil kullanır.").to_string());
        // Only where the windows really are hidden from screenshots: with a capture session (Windows 11 24H2 and the border-free capture
        // permission) they are not, and the line would be untrue. Before the engine has chosen (no window has glass yet) the mode is
        // Off and the line is left out; the page is drawn again once the glass is on the window.
        if rf_win::glass::capture_mode() == rf_win::glass::CaptureMode::Affinity {
            notes.push(t!("Bu Windows sürümünde ya da ekran görüntüsü kenarlığı izni kapalıyken rustyfiles pencereleri ekran görüntülerinde, kayıtlarda ve ekran paylaşımında görünmez.").to_string());
        }
        if let Some(why) = crate::glass::failure() {
            notes.push(t!("Cam başlatılamadı: {reason}. Akrilik kullanılıyor.").replace("{reason}", &why));
        }
    }
    shell(p)
        // (the line about Mica is left out where Windows has no Mica to choose)
        .child(card_body(
            p,
            L::Layers,
            t!("Arka plan malzemesi").into(),
            crate::settings::materials_available().then(|| t!("Mica masaüstü renginden ton alır; Mica Alt daha renklidir.").into()),
            Some(control),
        ))
        .children(notes.into_iter().map(|n| div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_secondary).child(n)))
        // with Solid: ClearType text (opaque windows; Mica under it otherwise, so that a switch back is instant)
        .when(s.backdrop_in_use() == BackdropPref::Solid, |d| {
            d.child(sub(
                p,
                t!("ClearType yazı"),
                Some(t!("Pencereler ve düz menüler opak olur, yazılar Windows'un ClearType yumuşatmasıyla çizilir. Yeniden açılan pencerelerde geçerli olur.")),
                sw("solid-cleartype", p, s.solid_cleartype, |s, v| s.solid_cleartype = v),
            ))
        })
        .into_any_element()
}

// ---------------------------------------------------------------- HyperGlass settings

/// The five HyperGlass values, in the order of the card. The number is also the slider's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hg {
    Frost,
    Tint,
    Refraction,
    Saturation,
    Surface,
}

impl Hg {
    const ALL: [Hg; 5] = [Hg::Frost, Hg::Tint, Hg::Refraction, Hg::Saturation, Hg::Surface];

    fn get(self, s: &Settings) -> u8 {
        match self {
            Hg::Frost => s.hg_frost,
            Hg::Tint => s.hg_tint,
            Hg::Refraction => s.hg_refraction,
            Hg::Saturation => s.hg_saturation,
            Hg::Surface => s.hg_surface,
        }
        .min(100)
    }

    fn set(self, s: &mut Settings, v: u8) {
        let v = v.min(100);
        match self {
            Hg::Frost => s.hg_frost = v,
            Hg::Tint => s.hg_tint = v,
            Hg::Refraction => s.hg_refraction = v,
            Hg::Saturation => s.hg_saturation = v,
            Hg::Surface => s.hg_surface = v,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Hg::Frost => t!("Bulanıklık"),
            Hg::Tint => t!("Ton"),
            Hg::Refraction => t!("Kenar kırılması"),
            Hg::Saturation => t!("Renk doygunluğu"),
            Hg::Surface => t!("Yüzey örtüsü"),
        }
    }

    fn desc(self) -> &'static str {
        match self {
            Hg::Frost => t!("Camın arkasındaki görüntünün ne kadar bulanık olacağı. En solda cam berraktır."),
            Hg::Tint => t!("Temanın tonunun görüntünün üstündeki payı. Koyu temada görüntüyü biraz da karartır."),
            Hg::Refraction => t!("Camın kenarlarının arkasındaki görüntüyü ne kadar büktüğü."),
            Hg::Saturation => t!("Camdan görünen renklerin canlılığı."),
            Hg::Surface => t!("Uygulamanın kendi yüzeylerinin camın üstündeki örtüsü. En solda örtü yoktur; yazılar zor okunabilir."),
        }
    }
}

/// Width of a slider's track and the thumb's size, in logical px.
const SLIDER_W: f32 = 220.;
const THUMB: f32 = 18.;

/// The value (0..=100) under the pointer: `left` and `width` are the slider's box, the thumb's centre travels from half a thumb
/// inside the left edge to half a thumb inside the right one. `thumb` is the thumb's width AT REST (the classic round one, or the
/// liquid capsule): a thumb that grows while it is held keeps its centre, so the mapping does not change under the pointer.
#[cfg(test)]
fn slider_value_at(x: f32, left: f32, width: f32, thumb: f32) -> u8 {
    slider_position_at(x, left, width, thumb, 100)
}

/// [`slider_value_at`] for a slider over the positions 0..=`max`.
fn slider_position_at(x: f32, left: f32, width: f32, thumb: f32, max: u8) -> u8 {
    let run = (width - thumb).max(1.0);
    (((x - left - thumb / 2.0) / run).clamp(0.0, 1.0) * f32::from(max)).round() as u8
}

/// The slider being dragged right now (its id), `usize::MAX` for none. Together with `cx.has_active_drag()` it says whether to draw
/// the thumb as the held glass lens: the press state of the element is cleared by GPUI when a drag starts.
static HG_DRAG: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// The slider the pointer went down on and has not been let go from (its id), `usize::MAX` for none. A mouse-up anywhere else on the page
/// reaches every slider as a mouse-up-out; only the one that was pressed has a gesture to end.
static SLIDER_HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// What a key does to a slider that has the focus: the new value, or `None` for a key the slider does not take. Arrows move by 1,
/// Shift or Page Up / Down by 10, Home and End jump to the ends.
#[cfg(test)]
fn slider_key(value: u8, key: &str, shift: bool) -> Option<u8> {
    slider_key_in(value, key, shift, 100, 10)
}

/// [`slider_key`] for a slider over the positions 0..=`max` whose big step (Shift, Page Up / Down) is `big`.
fn slider_key_in(value: u8, key: &str, shift: bool, max: u8, big: u8) -> Option<u8> {
    let step = if shift { big } else { 1 };
    let v = value.min(max);
    Some(match key {
        "left" | "down" => v.saturating_sub(step),
        "right" | "up" => v.saturating_add(step).min(max),
        "pagedown" => v.saturating_sub(big),
        "pageup" => v.saturating_add(big).min(max),
        "home" => 0,
        "end" => max,
        _ => return None,
    })
}

/// What a slider drags: which of the five.
#[derive(Clone)]
struct SliderDrag(usize);

struct SliderGhost;
impl Render for SliderGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A slider for one HyperGlass value: a thin track filled up to a round thumb. A click puts the thumb there, a drag moves it, the arrow
/// keys move it while it has the focus. Every step is applied and drawn at once and written to the file once the steps settle.
fn slider(which: Hg, p: &Palette, value: u8, focus: FocusHandle, dragging: bool) -> AnyElement {
    let spec = SliderSpec {
        id: which as usize,
        max: 100,
        big: 10,
        get: std::rc::Rc::new(move |cx| which.get(cx.global::<Settings>())),
        apply: std::rc::Rc::new(move |v, cx| {
            if which.get(cx.global::<Settings>()) != v {
                settings::update_live(cx, |s| which.set(s, v));
            }
        }),
        release: None,
    };
    slider_for(spec, p, value, focus, dragging)
}

/// What a slider is bound to: the positions 0..=`max` it offers, how to read the current one and what to do for each step. The
/// HyperGlass sliders are positions 0..=100; the Dock page's size slider (`dock::size_slider`) is positions 0..=20.
#[derive(Clone)]
pub(crate) struct SliderSpec {
    /// Tells the sliders apart (focus, drag, the lens): the HyperGlass ones are 0..=4.
    pub id: usize,
    pub max: u8,
    /// The step of Shift and of Page Up / Down.
    pub big: u8,
    /// The position the setting has now (read at a key press).
    pub get: std::rc::Rc<dyn Fn(&App) -> u8>,
    /// A step of a click, a drag or a key: the new position.
    pub apply: SliderStep,
    /// The pointer was let go: nothing more is coming for now. (Not called for keys: see the key handler.)
    pub release: Option<SliderEnd>,
}

/// What a slider does for a step (the new position) and at the end of a gesture.
pub(crate) type SliderStep = std::rc::Rc<dyn Fn(u8, &mut App)>;
pub(crate) type SliderEnd = std::rc::Rc<dyn Fn(&mut App)>;

/// The slider of a [`SliderSpec`], with its box and thumb as the HyperGlass sliders have them.
pub(crate) fn slider_for(spec: SliderSpec, p: &Palette, value: u8, focus: FocusHandle, dragging: bool) -> AnyElement {
    let id = spec.id;
    let max = spec.max.max(1);
    let value = value.min(max);
    let frac = f32::from(value) / f32::from(max);
    let liquid = p.liquid;
    // the width the pointer mapping leaves the thumb at rest (a thumb that grows while held keeps its centre)
    let thumb_w = if liquid { crate::liquid::SL_REST_W } else { THUMB };
    // (only the liquid thumb needs to know that the pointer is down on the slider; the classic slider stays as it was)
    let group: Option<SharedString> = liquid.then(|| format!("hg-slider-{id}").into());
    let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
    let (apply_down, apply_drag, apply_key) = (spec.apply.clone(), spec.apply.clone(), spec.apply.clone());
    let (b_down, f_down) = (bounds.clone(), focus.clone());
    let (b_drag, b_probe) = (bounds.clone(), bounds.clone());
    let root = div()
        .id(("hg-slider", id))
        .when_some(group.clone(), |d, g| d.group(g))
        .relative()
        .w(px(SLIDER_W))
        .h(px(24.))
        .flex_shrink_0()
        .cursor_pointer()
        .rounded(px(12.))
        .border_1()
        .border_color(transparent_black())
        .track_focus(&focus)
        .focus(|s| s.border_color(p.accent))
        // (the probe records where the slider is; the mouse events do not carry the element's box)
        .child(canvas(move |b, _, _| b_probe.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full());
    let root = if let Some(group) = group {
        // a 4 px track and a capsule thumb that turns into a glass lens while it is held (no clip anywhere: it overhangs the box)
        let (track, lane) = crate::liquid::slider_parts(id, group, p, SLIDER_W - 2.0 * crate::liquid::SL_BORDER, frac, dragging);
        root.child(track).child(lane)
    } else {
        root.child(
            // the track, filled up to the thumb
            div()
                .absolute()
                .left(px(THUMB / 2.0))
                .right(px(THUMB / 2.0))
                .top(px(10.))
                .h(px(4.))
                .rounded_full()
                .bg(p.pressed)
                .child(div().h_full().rounded_full().bg(p.accent).w(relative(frac))),
        )
        .child(
            // The thumb's lane is the slider's inner width less one thumb, and the thumb sits at a share of it. Measured from the
            // box the children are placed in (not from SLIDER_W), so it agrees with the track and with the pointer mapping whatever
            // the border takes: the root's 1 px focus border made a thumb placed by SLIDER_W stick out by 2 px at the far right.
            div().absolute().top(px(3.)).left_0().right(px(THUMB)).h(px(THUMB)).child(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(frac))
                    .size(px(THUMB))
                    .rounded_full()
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(div().m(px(4.)).size(px(8.)).rounded_full().bg(p.accent)),
            ),
        )
    };
    let root = root
        .on_mouse_down(MouseButton::Left, move |e, window, cx| {
            window.focus(&f_down, cx);
            SLIDER_HELD.store(id, std::sync::atomic::Ordering::Relaxed);
            let b = b_down.get();
            apply_down(slider_position_at(f32::from(e.position.x), f32::from(b.left()), f32::from(b.size.width), thumb_w, max), cx);
            cx.stop_propagation();
        })
        .on_drag(SliderDrag(id), |_, _, _, cx| cx.new(|_| SliderGhost))
        .on_drag_move(move |e: &DragMoveEvent<SliderDrag>, window, cx| {
            if e.drag(cx).0 == id {
                if liquid && HG_DRAG.swap(id, std::sync::atomic::Ordering::Relaxed) != id {
                    // the thumb turns into the held lens at the first step of the drag, even when the value did not change
                    window.refresh();
                }
                // the same box as a click uses (the probe's), so a click and a drag agree on the value under the pointer
                let b = b_drag.get();
                apply_drag(slider_position_at(f32::from(e.event.position.x), f32::from(b.left()), f32::from(b.size.width), thumb_w, max), cx);
            }
        })
        // (captured, so the arrows reach the slider before the file list's own shortcuts do)
        .capture_key_down({
            let get = spec.get.clone();
            let big = spec.big;
            move |ev: &KeyDownEvent, _, cx| {
                let now = get(cx);
                if let Some(v) = slider_key_in(now, ev.keystroke.key.as_str(), ev.keystroke.modifiers.shift, max, big) {
                    apply_key(v, cx);
                    // (no release here: a held key is a run of key presses, and a slider whose end does costly work (the dock's band
                    // and icons) would do it for each one. Whoever listens settles by itself once the steps stop.)
                    cx.stop_propagation();
                }
            }
        });
    let release = spec.release.clone();
    if !liquid && release.is_none() {
        return root.into_any_element();
    }
    // the thumb goes back to rest when the pointer is let go, on the slider or off it; a slider with something to do at the end of a drag
    // does it then
    let (release_in, release_out) = (release.clone(), release);
    root.on_mouse_up(MouseButton::Left, move |_, window, cx| {
        HG_DRAG.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        window.refresh();
        if let Some(r) = &release_in
            && SLIDER_HELD.swap(usize::MAX, std::sync::atomic::Ordering::Relaxed) == id
        {
            r(cx);
        }
    })
    .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
        HG_DRAG.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        window.refresh();
        if let Some(r) = &release_out
            && SLIDER_HELD.swap(usize::MAX, std::sync::atomic::Ordering::Relaxed) == id
        {
            r(cx);
        }
    })
    .into_any_element()
}

/// A non-interactive visual-only slider (same track & thumb as [`slider_for`], dimmed and frozen so it cannot be dragged or focused).
pub(crate) fn slider_frozen(p: &Palette, value: u8, max: u8) -> AnyElement {
    let frac = if max == 0 { 0.0 } else { (value.min(max) as f32) / (max as f32) };
    div()
        .relative()
        .w(px(SLIDER_W))
        .h(px(24.))
        .flex_shrink_0()
        .opacity(0.42)
        .child(
            div()
                .absolute()
                .left(px(THUMB / 2.0))
                .right(px(THUMB / 2.0))
                .top(px(10.))
                .h(px(4.))
                .rounded_full()
                .bg(p.pressed)
                .child(div().h_full().rounded_full().bg(p.text_secondary).w(relative(frac))),
        )
        .child(
            div().absolute().top(px(3.)).left_0().right(px(THUMB)).h(px(THUMB)).child(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(frac))
                    .size(px(THUMB))
                    .rounded_full()
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(div().m(px(4.)).size(px(8.)).rounded_full().bg(p.text_secondary)),
            ),
        )
        .into_any_element()
}

/// Whether the slider `id` is the one being dragged right now (for the lens thumb). A flag left by a drag that ended without its mouse-up
/// is cleared here.
pub(crate) fn slider_dragged(cx: &App, id: usize) -> bool {
    if !cx.has_active_drag() {
        HG_DRAG.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        return false;
    }
    HG_DRAG.load(std::sync::atomic::Ordering::Relaxed) == id
}

/// The focus handle of slider `i`, made at the first call.
pub(crate) fn hg_focus(cx: &mut App, i: usize) -> FocusHandle {
    while ui(cx).hg_focus.len() <= i {
        let h = cx.focus_handle();
        ui(cx).hg_focus.push(h);
    }
    ui(cx).hg_focus[i].clone()
}

/// The HyperGlass card: five sliders for the look of the glass, each with its value, and a button back to the shipped look. Shown
/// under the backdrop card while the backdrop is Glass.
fn hyperglass_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let reset = button("hg-reset", p, t!("Varsayılana dön"), |_, cx| settings::update(cx, |s| s.reset_hyperglass()));
    let mut rows: Vec<AnyElement> = Vec::new();
    if !cx.has_active_drag() {
        // No drag is on: whatever slider the flag still names lost its mouse-up (the page went away with the button down), and must not
        // show as held when some other drag starts.
        HG_DRAG.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
    }
    for which in Hg::ALL {
        let value = which.get(s);
        // dragged right now: the drag is on and it is this slider's (a flag left over from a drag that ended does not count)
        let dragging = cx.has_active_drag() && HG_DRAG.load(std::sync::atomic::Ordering::Relaxed) == which as usize;
        let control = h_flex()
            .gap_3()
            .items_center()
            .child(slider(which, p, value, hg_focus(cx, which as usize), dragging))
            .child(div().w(px(32.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(value.to_string()))
            .into_any_element();
        rows.push(sub(p, which.title(), Some(which.desc()), control));
    }
    rows.push(sub(
        p, t!("Ekranı kaplayan pencerelerde kenar kırılmasını kapat"), None,
        sw("hg-flat-maximized", p, s.hg_flat_maximized, |s, v| s.hg_flat_maximized = v),
    ));
    // not a look but a cost: the glass of a window that is not in front stops following the screen (off by default)
    rows.push(sub(
        p,
        t!("Odakta değilken camı dondur"),
        Some(t!("Öndeki pencere değilse ve imleç üstünde durmuyorsa camın son görüntüsü kalır; arkada ne değişirse değişsin hiçbir şey yakalanmaz ya da çizilmez. Pencere öne gelince cam yeniden akar.")),
        sw("hg-freeze", p, s.hg_freeze_behind, |s, v| s.hg_freeze_behind = v),
    ));
    shell(p)
        .child(card_body(p, L::Sparkles, t!("HyperGlass ayarları").into(), Some(t!("Cam görünümünü ayarlayın. Değişiklikler açık tüm pencerelerde hemen görünür.").into()), Some(reset)))
        .child(div().h(px(1.)).bg(p.divider))
        .child(v_flex().py_1().children(rows))
        .into_any_element()
}

/// The pointer motion blur's sliders: which setting, its slider id (0..=4 are HyperGlass, 5 and 6 the Dock's), its range.
#[derive(Clone, Copy)]
enum BlurKnob {
    Opacity,
    Length,
    Speed,
}

impl BlurKnob {
    const ALL: [BlurKnob; 3] = [BlurKnob::Opacity, BlurKnob::Length, BlurKnob::Speed];

    fn id(self) -> usize {
        7 + self as usize
    }

    /// The lowest and highest value; the slider's positions are the steps of 1 between them.
    fn range(self) -> (u8, u8) {
        match self {
            BlurKnob::Opacity => (5, 100),
            BlurKnob::Length => (rf_win::cursor_blur::MIN_LENGTH, rf_win::cursor_blur::MAX_LENGTH),
            BlurKnob::Speed => (5, 100),
        }
    }

    fn get(self, s: &Settings) -> u8 {
        let (lo, hi) = self.range();
        match self {
            BlurKnob::Opacity => s.cursor_blur_opacity,
            BlurKnob::Length => s.cursor_blur_length,
            BlurKnob::Speed => s.cursor_blur_speed,
        }
        .clamp(lo, hi)
    }

    fn set(self, s: &mut Settings, v: u8) {
        match self {
            BlurKnob::Opacity => s.cursor_blur_opacity = v,
            BlurKnob::Length => s.cursor_blur_length = v,
            BlurKnob::Speed => s.cursor_blur_speed = v,
        }
    }

    fn title(self) -> &'static str {
        match self {
            BlurKnob::Opacity => t!("Opaklık"),
            BlurKnob::Length => t!("İz uzunluğu"),
            BlurKnob::Speed => t!("Başlangıç hızı"),
        }
    }

    fn desc(self) -> &'static str {
        match self {
            BlurKnob::Opacity => t!("İmlece en yakın kopyanın ne kadar belirgin olacağı."),
            BlurKnob::Length => t!("İzin imlecin yolunu kaç milisaniye geriden izleyeceği. Uzun iz daha çok bulanık görünür."),
            BlurKnob::Speed => t!("İzin hangi hızdan sonra başlayacağı, saniyede santimetre. Yavaş harekette iz olmaz."),
        }
    }

    fn shown(self, v: u8) -> String {
        match self {
            BlurKnob::Opacity => crate::i18n::pct(f32::from(v)),
            BlurKnob::Length => format!("{v} ms"),
            BlurKnob::Speed => v.to_string(),
        }
    }
}

/// "Pointer motion blur": the switch, and while it is on its three sliders (see cursor_blur). With the Dock off this process owns the
/// helper and steps apply at once (the helper gets them on its input and uses them from the next frame). With the Dock on its process
/// owns the helper and hears of a step when the file is written, 400 ms after the slider rests or when it is let go (`update_live`,
/// then `dock::control::Keys` makes the dock read the file again).
fn cursor_blur_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let title = t!("İmleç hareket bulanıklığı");
    let desc = t!("Fare hızlı hareket ederken imlecin arkasında, kendi resminin soluklaşan kopyalarından bir iz. Bütün ekranlarda ve her programda. Tam ekran oyunlarda ve sunumlarda çizilmez.");
    let toggle = sw("cursor-blur", p, s.cursor_blur, |s, v| s.cursor_blur = v);
    if !s.cursor_blur {
        // the sliders and the hide row below only draw while the switch is on: note them for the search all the same, so
        // "trail length" finds its row before the feature is ever turned on (issue 3448)
        if collecting() {
            for knob in BlurKnob::ALL {
                note_setting(knob.title(), Some(knob.desc()));
            }
            note_setting(t!("Hızlıyken gerçek imleci gizle"), Some(t!("Fare çok hızlı giderken imleç gizlenir, yalnızca bulanıklık görünür; yavaşlayınca ya da durunca hemen geri gelir.")));
        }
        return card(p, L::MousePointer, title, Some(desc), toggle);
    }
    let mut rows: Vec<AnyElement> = Vec::new();
    for knob in BlurKnob::ALL {
        let (lo, hi) = knob.range();
        let value = knob.get(s);
        let spec = SliderSpec {
            id: knob.id(),
            max: hi - lo,
            big: 10,
            get: std::rc::Rc::new(move |cx| knob.get(cx.global::<Settings>()) - lo),
            apply: std::rc::Rc::new(move |pos, cx| {
                let v = (lo + pos).min(hi);
                if knob.get(cx.global::<Settings>()) != v {
                    settings::update_live(cx, move |s| knob.set(s, v));
                }
            }),
            release: Some(std::rc::Rc::new(|cx| settings::update(cx, |_| {}))),
        };
        let control = h_flex()
            .gap_3()
            .items_center()
            .child(slider_for(spec, p, value - lo, hg_focus(cx, knob.id()), slider_dragged(cx, knob.id())))
            .child(div().w(px(40.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(knob.shown(value)))
            .into_any_element();
        rows.push(sub(p, knob.title(), Some(knob.desc()), control));
    }
    rows.push(sub(
        p,
        t!("Hızlıyken gerçek imleci gizle"),
        Some(t!("Fare çok hızlı giderken imleç gizlenir, yalnızca bulanıklık görünür; yavaşlayınca ya da durunca hemen geri gelir.")),
        sw("cursor-blur-hide", p, s.cursor_blur_hide, |s, v| s.cursor_blur_hide = v),
    ));
    shell(p)
        .child(card_body(p, L::MousePointer, title.into(), Some(desc.into()), Some(toggle)))
        .child(div().h(px(1.)).bg(p.divider))
        .child(v_flex().py_1().children(rows))
        .into_any_element()
}

fn appearance(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let mut v: Vec<(AppearanceGroup, AnyElement)> = vec![
        (ag(AppearanceGroup::Theme), card(
            p,
            L::SunMoon,
            t!("Tema"),
            None,
            dropdown(
                "theme",
                p,
                s.theme,
                vec![(ThemePref::System, t!("Sistem ayarını kullan").into()), (ThemePref::Light, crate::i18n::tx("Açık", "Light").into()), (ThemePref::Dark, t!("Koyu").into()), (ThemePref::Black, t!("Siyah (OLED)").into())],
                |s, v| s.theme = v,
            ),
        )),
        (ag(AppearanceGroup::Theme), card(
            p,
            L::Image,
            t!("İkon teması").into(),
            Some(t!("Dosya ve klasör simgeleri. Sistem simgelerini kullanır; Freedesktop paketlerini listeden seçin ya da klasörü açın. Paketin varyasyonları varsa ayrıca seçilebilir.").into()),
            v_flex()
                .gap_2()
                .items_start()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(icon_pack_dropdown(p))
                        .child(icon_button("icon-theme-folder", p, L::FolderOpen, t!("Gözat"), open_icon_themes_folder)),
                )
                .children(icon_variant_dropdown(p))
                .into_any_element(),
        )),
        (ag(AppearanceGroup::Theme), backdrop_card(p, s)),
        (ag(AppearanceGroup::Theme), card(
            p,
            L::Layers,
            t!("Açılır menü malzemesi"),
            Some(t!("Bağlam menülerinin ve açılır listelerin arka planını belirler. Renkler seçili temayı izler.")),
            dropdown(
                "menu-material",
                p,
                s.menu_material,
                vec![
                    (settings::MenuMaterial::Automatic, t!("Otomatik").into()),
                    (settings::MenuMaterial::Mica, "Mica".into()),
                    (settings::MenuMaterial::MicaAlt, "Mica Alt".into()),
                    (settings::MenuMaterial::Acrylic, t!("Akrilik").into()),
                    (settings::MenuMaterial::Solid, t!("Düz").into()),
                    (settings::MenuMaterial::Glass, "HyperGlass".into()),
                ],
                |s, v| s.menu_material = v,
            ),
        )),
        (ag(AppearanceGroup::Theme), accent_card(p, s)),
        (ag(AppearanceGroup::Tabs), card(
            p,
            L::AppWindow,
            t!("Sekmeler adları kadar geniş"),
            Some(t!("Kapalıyken bütün sekmeler eşit genişlikte. Açıkken her sekme adına göre genişler, en az 72 ve en çok 220 piksel.")),
            sw("tabs-fit", p, s.tabs_fit_names, |s, v| s.tabs_fit_names = v),
        )),
        (ag(AppearanceGroup::Tabs), card(
            p,
            L::FolderOpen,
            t!("Sekmede klasörün yolu"),
            Some(t!("Sekme, klasörün adı yerine tam yolunu küçük yazıyla gösterir; sığmayan yolun başı kesilir, sonu görünür.")),
            sw("tab-path", p, s.tab_shows_path, |s, v| s.tab_shows_path = v),
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::Bookmark,
            t!("Yer imleri çubuğu"),
            Some(t!("Adres çubuğunun altında, tarayıcılardaki gibi; tarayıcıların yer imi dosyalarını (HTML) içe ve dışa aktarır")),
            sw("bookmarks-bar", p, s.bookmarks_bar, |s, v| s.bookmarks_bar = v),
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::Bookmark,
            t!("Sürüklenen yer imine yer açılsın"),
            Some(t!("Sürüklenen yer imi yeni yerini hemen alır, diğerleri kayar (tarayıcı sekmeleri gibi)")),
            sw("bookmarks-live", p, s.bookmarks_live_drag, |s, v| s.bookmarks_live_drag = v),
        )),
        (ag(AppearanceGroup::Tabs), card(
            p,
            L::SquareTerminal,
            t!("Sekmelerde terminal düğmesi"),
            Some(t!("Her klasör sekmesinde, o klasörde bir terminal açan düğme.")),
            sw("tab-terminal", p, s.tab_terminal_button, |s, v| s.tab_terminal_button = v),
        )),
        (ag(AppearanceGroup::Tabs), card(
            p,
            L::PanelLeft,
            t!("Dikey sekmeler"),
            Some(t!("Sekmeler, tarayıcılardaki dikey sekmeler gibi pencerenin solunda bir sütunda durur; üstte bir şeritte değil.")),
            sw("vertical-tabs", p, s.vertical_tabs, |s, v| s.vertical_tabs = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Activity,
            t!("Animasyonlar"),
            Some(t!("Sekme açılırken ve kapanırken kısa geçişler. Hiçbir işi geciktirmez.")),
            dropdown(
                "animations",
                p,
                s.animations,
                vec![
                    (AnimPref::System, t!("Windows ayarına uy").into()),
                    (AnimPref::On, t!("Açık").into()),
                    (AnimPref::Off, t!("Kapalı").into()),
                ],
                |s, v| s.animations = v,
            ),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Layers,
            t!("Klasör geçiş animasyonları"),
            Some(t!("Klasörler ve sekmeler arasında geçerken WinUI benzeri kısa kayma ve belirme animasyonu. Hiçbir işi geciktirmez.")),
            dropdown(
                "folder-animations",
                p,
                s.folder_animations,
                vec![
                    (FolderAnimPref::Off, t!("Kapalı").into()),
                    (FolderAnimPref::Auto, t!("Otomatik (WinUI)").into()),
                    (FolderAnimPref::BottomToTop, t!("Alttan üste").into()),
                    (FolderAnimPref::TopToBottom, t!("Üstten alta").into()),
                    (FolderAnimPref::RightToLeft, t!("Sağdan sola").into()),
                    (FolderAnimPref::LeftToRight, t!("Soldan sağa").into()),
                ],
                |s, v| s.folder_animations = v,
            ),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Folder,
            t!("Windows Dosya Gezgini görünümü"),
            None,
            sw("windows-file-explorer-theme", p, s.windows_file_explorer_theme, |s, v| s.windows_file_explorer_theme = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Ruler,
            t!("Dosya Gezgini'nin ölçüleri"),
            Some(t!("Windows Dosya Gezgini görünümünde onun ölçüleri: listede ve kenar çubuğunda 12 piksel Segoe UI (açık temada siyah), Ayrıntılar satırları 28, kenar çubuğu satırları 32 piksel")),
            sw("explorer-metrics", p, s.explorer_metrics, |s, v| s.explorer_metrics = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Menu,
            t!("Kompakt menüler"),
            Some(t!("Windows Dosya Gezgini görünümünde menüler Windows'un kendi menüsü boyutunda olur: daha sık satırlar ve 12 piksel yazı")),
            sw("compact-menus", p, s.compact_menus, |s, v| s.compact_menus = v),
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::PanelTop,
            t!("Komut çubuğu yalnızca listenin üstünde"),
            Some(t!("Windows Dosya Gezgini görünümünde komut çubuğu kenar çubuğunun üstüne uzanmaz, bu görünüm kapalıyken olduğu gibi yalnızca listenin üstünde durur")),
            sw("commandbar-over-list", p, s.commandbar_over_list, |s, v| s.commandbar_over_list = v),
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::House,
            t!("Komut çubuğu Ana Sayfa'da da dursun"),
            Some(t!("Ana Sayfa açıkken komut çubuğu gizlenmez, düğmeleri soluk kalır: çift bölmede bölmeler arasında geçince listeler yerinden oynamaz")),
            // (the Windows look has its own value, on by default: see `commandbar_on_home_explorer_look`, issue 1734)
            if s.windows_file_explorer_theme {
                sw("commandbar-on-home", p, s.commandbar_on_home_explorer_look, |s, v| s.commandbar_on_home_explorer_look = v)
            } else {
                sw("commandbar-on-home", p, s.commandbar_on_home, |s, v| s.commandbar_on_home = v)
            },
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::PanelTop,
            t!("Komut çubuğunun yüksekliği"),
            None,
            dropdown(
                "command-bar-height",
                p,
                s.command_bar_height,
                vec![
                    (0u8, t!("Görünümün kendi yüksekliği").to_string()),
                    (48, "48 px".to_string()),
                    (44, "44 px".to_string()),
                    (36, "36 px".to_string()),
                ],
                |s, v| s.command_bar_height = v,
            ),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Minimize2,
            t!("Kompakt pencere"),
            Some(t!("Sekmeler, adres çubuğu ve komut çubuğu daha ince olur, içerik pencerenin sağına ve altına kadar uzanır. Simgeler ve yazılar aynı boyda kalır.")),
            sw("compact-window", p, s.compact_window, |s, v| s.compact_window = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Rows3,
            t!("Sıkışık öğeler"),
            Some(t!("Explorer'ın sıkışık görünümü gibi: ayrıntılar görünümünde satırlar incelir, ızgarada öğeler birbirine ve adlar simgelerine yaklaşır. Her klasörde geçerlidir.")),
            sw("compact-items", p, s.compact_items, |s, v| s.compact_items = v),
        )),
        (ag(AppearanceGroup::Sidebar), card(
            p,
            L::PanelLeft,
            t!("Kenar çubuğunda yazı boyutu"),
            Some(t!("Yalnızca kenar çubuğundaki yazıların boyutu; pencerenin geri kalanı değişmez")),
            dropdown(
                "sidebar-text-size",
                p,
                u32::from(s.sidebar_text_percent),
                vec![
                    (0, t!("Pencereyle aynı").into()),
                    (87, t!("Çok küçük").into()),
                    (93, t!("Küçük").into()),
                    (100, t!("Normal").into()),
                    (112, t!("Büyük").into()),
                    (125, t!("Çok büyük").into()),
                ],
                |s, v| s.sidebar_text_percent = v as u16,
            ),
        )),
        (ag(AppearanceGroup::Sidebar), card(
            p,
            L::Rows3,
            t!("Kenar çubuğu satırları"),
            Some(t!("Satırlar inceldikçe kaydırmadan daha çok yer görünür")),
            // Keep the density flags mutually exclusive when choosing a row size.
            dropdown(
                "sidebar-compact",
                p,
                if s.sidebar_extra_compact { 3u8 } else if s.sidebar_compact { 2 } else if s.sidebar_medium { 1 } else { 0 },
                vec![(0u8, t!("Normal").to_string()), (1, t!("Orta yoğunlukta").to_string()), (2, t!("Sıkışık").to_string()), (3, t!("Çok sıkışık").to_string())],
                |s, v| {
                    s.sidebar_extra_compact = v == 3;
                    s.sidebar_compact = v == 2;
                    s.sidebar_medium = v == 1;
                },
            ),
        )),
        (ag(AppearanceGroup::Sidebar), card(
            p,
            L::PanelLeft,
            t!("Kenar çubuğu simge şeridi"),
            Some(t!("Açıkken kenar çubuğu dar bir simge şeridine dönüşür ve üstüne gelince açılır. Kenarını sürükleyerek de değiştirebilirsiniz.")),
            sw("sidebar-rail", p, s.sidebar_rail, |s, v| s.sidebar_rail = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Rows2,
            t!("Dönüşümlü satır renkleri"),
            Some(t!("Ayrıntılar, Liste ve Sütunlar görünümlerinde satırların biri açık biri koyu olur, yan yana satırlar daha kolay ayırt edilir.")),
            sw("alternating-rows", p, s.alternating_rows, |s, v| s.alternating_rows = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::CalendarClock,
            t!("Son değişiklikler ısı haritası"),
            Some(t!("Her öğenin kutusu ne kadar yakın zamanda değiştirildiğine göre hafifçe renklenir: en yeniler kırmızı, sonra turuncu, sarı, yeşil ve mavi; beş yıl ve daha eski olanlar mor. Sırala ve gruplandır menüsünden de açılıp kapatılır.")),
            sw("heatmap", p, s.heatmap, |s, v| s.heatmap = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Columns3,
            t!("Isı haritası stili"),
            Some(t!("Tüm satır: öğenin kutusu renklenir. Yaş sütunu: Ayrıntılar görünümünde yaş, renkli bir kutuyla ayrı bir sütunda gösterilir ve satırlar sade kalır; diğer görünümlerde satır renklenmeye devam eder.")),
            dropdown(
                "heatmap-style",
                p,
                s.heatmap_style,
                vec![(crate::settings::HeatStyle::Row, t!("Tüm satır").into()), (crate::settings::HeatStyle::Column, t!("Yaş sütunu").into())],
                |s, v| s.heatmap_style = v,
            ),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::LayoutGrid,
            t!("Izgarada ad satırları"),
            Some(t!("Uzun adlar simgenin altında en çok bu kadar satıra yayılır")),
            dropdown("tile-name-lines", p, s.tile_name_lines.clamp(2, 4), vec![(2u8, "2".to_string()), (3, "3".to_string()), (4, "4".to_string())], |s, v| s.tile_name_lines = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::HardDrive,
            t!("Izgarada adın altında boyut"),
            Some(t!("Her öğenin altında boyutu yazar; klasörlerinki, boyutu biliniyorsa")),
            sw("tile-size-line", p, s.tile_size_line, |s, v| s.tile_size_line = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Play,
            t!("Videolarda oynat işareti"),
            Some(t!("Izgarada videoların küçük resminin üstünde, resimlerden ayırt edilsin diye")),
            // (two switches as one choice: none, in the middle, small in a corner; discussion 928)
            dropdown(
                "video-badge",
                p,
                if !s.video_badge { 0u8 } else if s.video_badge_corner { 2 } else { 1 },
                vec![(1u8, t!("Ortada").to_string()), (2, t!("Köşede, küçük").to_string()), (0, t!("Yok").to_string())],
                |s, v| {
                    s.video_badge = v != 0;
                    s.video_badge_corner = v == 2;
                },
            ),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::AppWindow,
            t!("Küçük resimlerde uygulamanın simgesi"),
            Some(t!("Izgarada küçük resmin köşesinde, dosyayı açan uygulamanın küçük simgesi")),
            sw("thumb-app-badge", p, s.thumb_app_badge, |s, v| s.thumb_app_badge = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Image,
            t!("Uygulama simgesi"),
            Some(t!("Başlat menüsündeki, masaüstündeki ve görev çubuğuna sabitlenmiş rustyfiles kısayollarının simgesi. Güncellemelerden sonra da kalır.")),
            h_flex()
                .gap_2()
                .child(button("app-icon-pick", p, t!("Seç…"), |window, cx| crate::app_icon::pick(window, cx)))
                .when(s.app_icon.is_some(), |d| d.child(button("app-icon-default", p, t!("Varsayılan"), |_, cx| crate::app_icon::set(None, cx))))
                .into_any_element(),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::PanelRight,
            t!("Kaydırma çubuğunu göster"),
            Some(t!("Ayrıntılar ve Izgara listelerinin sağında; sürükleyin ya da bir yere tıklayıp oraya atlayın.")),
            sw("scrollbar", p, s.show_scrollbar, |s, v| s.show_scrollbar = v),
        )),
    ];
    if s.vertical_tabs {
        v.push((ag(AppearanceGroup::Tabs), card(
            p,
            L::PanelLeftClose,
            t!("Daraltılmış sekme sütunu"),
            Some(t!("Soldaki sekme sütunu ince bir simge şeridi olur; üstündeki düğmeyle yeniden açılır.")),
            sw("vertical-tabs-collapsed", p, s.vertical_tabs_collapsed, |s, v| s.vertical_tabs_collapsed = v),
        )));
    }
    if s.show_scrollbar {
        // (right under the scrollbar's own card)
        v.push((ag(AppearanceGroup::Window), card(
            p,
            L::PanelRight,
            t!("Kaydırma çubuğu hep görünsün"),
            Some(t!("Kapalıyken yalnızca kaydırırken görünür (Windows'ta kaydırma çubuklarını her zaman göster açıksa yine hep görünür).")),
            sw("scrollbar-always", p, s.scrollbar_always, |s, v| s.scrollbar_always = v),
        )));
    }
    // HyperGlass look, right under the backdrop card (index 3) while Glass is the material
    if s.backdrop_in_use() == BackdropPref::Glass || crate::glass::forced() {
        v.insert(3, (ag(AppearanceGroup::Theme), hyperglass_card(p, s, cx)));
    }
    // tint swatches
    let tint = s.tint;
    let pp = *p;
    let swatch_now: AnyElement = match tint {
        Some(c) => div().size(px(20.)).rounded(px(4.)).bg(rgb(c)).border_1().border_color(p.border).into_any_element(),
        None => div().text_sm().text_color(p.text_secondary).child(t!("Varsayılan")).into_any_element(),
    };
    v.push((ag(AppearanceGroup::Theme), expander(
        "tint",
        p,
        L::Paintbrush,
        t!("Arka plan rengi"),
        None,
        Some(swatch_now),
        move || {
            let tile = |id: usize, label: String, color: Option<u32>, selected: bool| {
                v_flex()
                    .id(("tint", id))
                    .w(px(96.))
                    .gap_1()
                    .items_center()
                    .p_1()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(if selected { pp.accent } else { transparent_black() })
                    .hover(|s| s.bg(pp.pressed))
                    .child(
                        div()
                            .w_full()
                            .h(px(44.))
                            .rounded(theme::RADIUS_SM)
                            .border_1()
                            .border_color(pp.border)
                            .when_some(color, |d, c| d.bg(hsla_alpha(c, 0.55)))
                            .when(color.is_none(), |d| d.bg(pp.content_bg)),
                    )
                    .child(div().text_xs().text_color(pp.text_secondary).child(label))
                    .on_click(move |_, _, cx| settings::update(cx, |s| s.tint = color))
            };
            let mut grid = div().px_4().py_3().flex().flex_wrap().gap_2();
            grid = grid.child(tile(0, t!("Varsayılan").to_string(), None, tint.is_none()));
            for (i, (name, c)) in TINTS.iter().enumerate() {
                grid = grid.child(tile(i + 1, crate::i18n::t(name).to_string(), Some(*c), tint == Some(*c)));
            }
            vec![grid.into_any_element()]
        },
        cx,
    )));
    // background image
    let img = s.background_image.clone();
    let opacity = s.background_opacity;
    let pp = *p;
    let img_desc = img.as_ref().map(|i| i.display().to_string());
    v.push((ag(AppearanceGroup::Theme), expander(
        "bgimg",
        p,
        L::Image,
        t!("Arka plan resmi"),
        Some(img_desc.as_deref().unwrap_or(t!("Yok"))),
        Some(button("bg-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Arka plan resmi"), PickTarget::BackgroundImage))),
        move || {
            vec![
                sub(
                    &pp,
                    t!("Görünürlük"),
                    None,
                    dropdown(
                        "bg-opacity",
                        &pp,
                        (opacity * 100.).round() as u32,
                        vec![(10, "%10".into()), (20, "%20".into()), (35, "%35".into()), (50, "%50".into())],
                        |s, v| s.background_opacity = v as f32 / 100.,
                    ),
                ),
                sub(&pp, t!("Resmi kaldır"), None, button("bg-clear", &pp, t!("Kaldır"), |_, cx| settings::update(cx, |s| s.background_image = None))),
            ]
        },
        cx,
    )));
    // the theme folder: colours and icons of the user's own (issues 93 and 94)
    let themes = crate::themes::list();
    let cur_theme = s.theme_folder.clone();
    let none = t!("Yok").to_string();
    let shown_theme = if cur_theme.is_empty() { none.clone() } else { cur_theme.clone() };
    v.push((ag(AppearanceGroup::Theme), card(
        p,
        L::Palette,
        t!("Tema klasörü"),
        Some(t!("Ayar klasöründeki themes içinden bir klasör: theme.toml renkleri, icons klasörü simgeleri değiştirir. Biçimi GitHub'da docs/themes.md'de.")),
        select_box("theme-folder", p, shown_theme, move |_| {
            std::iter::once(String::new())
                .chain(themes.iter().cloned())
                .map(|name| {
                    let label = if name.is_empty() { none.clone() } else { name.clone() };
                    Choice::new(label, name == cur_theme, move |_, cx| {
                        let n = name.clone();
                        crate::theme_bundle::select(n, cx)
                    })
                })
                .collect()
        }),
    )));
    v.push((ag(AppearanceGroup::Theme), link_row(p, "open-themes", L::FolderOpen, t!("Tema klasörlerini aç"), None, |_, _| {
        if let Some(d) = crate::themes::dir() {
            let _ = std::fs::create_dir_all(&d);
            std::thread::spawn(move || {
                let _ = rf_win::shell::open(&d);
            });
        }
    })));
    // font (issue 45: any font installed on this PC, like macOS SettingsAppearance)
    let current_font = s.font.clone().unwrap_or_default();
    let font_label = if current_font.is_empty() { t!("Varsayılan").to_string() } else { current_font.clone() };
    v.push((ag(AppearanceGroup::Text), card(
        p,
        L::Type,
        t!("Yazı tipi"),
        None,
        select_box("font", p, font_label, move |cx| {
            interface_fonts(font_choices(cx))
                .map(|f| {
                    let sel = f == current_font;
                    let built_in = f == crate::ui_font::INAL_SANS;
                    let family = SharedString::from(f);
                    let label = if built_in { t!("Inal Sans (önerilen)").into() } else if family.is_empty() { t!("Varsayılan").into() } else { family.clone() };
                    let choice = Choice::new(label, sel, move |_, cx| {
                        let name = if family.is_empty() { None } else { Some(family.to_string()) };
                        settings::update(cx, |s| s.font = name)
                    });
                    if built_in { choice.featured(crate::ui_font::INAL_SANS) } else { choice }
                })
                .collect()
        }),
    )));
    // the text size (issue 89): smaller for a low-resolution screen, larger to read more easily
    v.push((ag(AppearanceGroup::Text), card(
        p,
        L::CaseSensitive,
        t!("Yazı boyutu"),
        Some(t!("Dosya yöneticisinin pencerelerindeki yazıların boyutu")),
        dropdown(
            "text-size",
            p,
            u32::from(s.text_percent),
            // (four steps since issue 89: "a font size in between small and normal". What was Small is Extra small, at the same
            // size, so nobody's text changes; the new step is 13 px where Normal is 14.)
            // (a fifth since issue 1105: "an extra-large font size")
            vec![(87, t!("Çok küçük").into()), (93, t!("Küçük").into()), (100, t!("Normal").into()), (112, t!("Büyük").into()), (125, t!("Çok büyük").into())],
            |s, v| s.text_percent = v as u16,
        ),
    )));
    v.push((ag(AppearanceGroup::Window), card(p, L::PanelBottom, t!("Durum çubuğunu göster"), None, sw("statusbar", p, s.show_statusbar, |s, v| s.show_statusbar = v))));
    v.push((ag(AppearanceGroup::Window), card(
        p,
        L::Clock,
        t!("Durum çubuğunda toplam medya süresi"),
        Some(t!("Video veya ses dosyaları seçildiğinde durum çubuğunda toplam süreyi gösterir")),
        sw("statusbar-media-duration", p, s.statusbar_media_duration, |s, v| s.statusbar_media_duration = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(p, L::PanelRight, t!("Önizleme paneli"), Some("Alt+P"), sw("preview", p, s.preview_open, |s, v| s.preview_open = v))));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::PanelBottom,
        t!("Önizleme paneli yeri"),
        Some(t!("Sağda: dosya listesinin yanında. Altta: listenin altında, tüm genişlikte; yüksekliği üst kenarından sürükleyerek ayarlanır")),
        dropdown(
            "preview-position",
            p,
            s.preview_position,
            vec![(rf_core::previewpane::PreviewPos::Right, t!("Sağda").into()), (rf_core::previewpane::PreviewPos::Bottom, t!("Altta").into())],
            |s, v| s.preview_position = v,
        ),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Info,
        t!("Önizlemede dosya bilgileri"),
        Some(t!("Önizlemenin altında türü, boyutu, tarihleri ve konumu gösterir")),
        sw("preview-details", p, s.preview_details, |s, v| s.preview_details = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Play,
        t!("Auto-play videos in preview"),
        Some(t!("Automatically start playing video files when selected in the preview pane")),
        sw("preview-autoplay-video", p, s.preview_autoplay_video, |s, v| s.preview_autoplay_video = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::PanelRight,
        t!("Narrow window preview"),
        Some(t!("Preview pane behavior on narrow or vertical monitors: Close, Float over list, or Normal (always open)")),
        dropdown(
            "preview-narrow-mode",
            p,
            s.preview_narrow_mode,
            vec![
                (crate::settings::NarrowPreviewMode::Hide, t!("Kapat").into()),
                (crate::settings::NarrowPreviewMode::Float, t!("Float").into()),
                (crate::settings::NarrowPreviewMode::Normal, t!("Normal (always open)").into()),
            ],
            |s, v| s.preview_narrow_mode = v,
        ),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FolderSearch,
        t!("Klasör boyutu yalnızca istenince"),
        Some(t!("Önizleme seçilen klasörün boyutunu kendiliğinden hesaplamaz; altındaki Boyutu hesapla düğmesine basılınca hesaplar")),
        sw("preview-folder-size", p, s.preview_folder_size_on_request, |s, v| s.preview_folder_size_on_request = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FileDiff,
        t!("Önizlemede iki dosyayı karşılaştır"),
        Some(t!("İki dosya seçiliyken (ya da bölünmüş sekmenin her panelinde birer dosya) önizleme farklarını göstermeyi önerir")),
        sw("preview-compare", p, s.preview_compare, |s, v| s.preview_compare = v),
    )));
    // the sidebar's rows and the tabs with Windows' own pictures, as the Explorer look has them (issue 1211); that look has them anyway
    if !s.windows_file_explorer_theme {
        v.push((ag(AppearanceGroup::Sidebar), card(
            p,
            L::Image,
            t!("Kenar çubuğunda ve sekmelerde Windows simgeleri"),
            Some(t!("Kenar çubuğunun satırlarında ve sekmelerde Windows Dosya Gezgini'nin simgeleri")),
            sw("sidebar-win-icons", p, s.sidebar_windows_icons, |s, v| s.sidebar_windows_icons = v),
        )));
    }
    let hidden = s.sidebar_hidden.clone();
    let libs = s.show_libraries;
    let user_folders = s.sidebar_user_folders;
    let recent = s.sidebar_recent;
    let groups_on = s.sidebar_groups_on;
    let space = s.sidebar_drive_space;
    let bars = s.sidebar_drive_bars;
    let free = s.sidebar_drive_free;
    let net_apart = s.sidebar_network_drives_apart;
    let recycle_place = s.sidebar_recycle_place;
    let (tree_on, tree_follow) = (s.sidebar_tree, s.sidebar_tree_follow);
    let pp = *p;
    v.push((ag(AppearanceGroup::Sidebar), expander(
        "sidebar",
        p,
        L::PanelLeft,
        t!("Kenar çubuğu bölümleri"),
        None,
        None,
        move || {
            let shown = |k: &str| !hidden.iter().any(|h| h == k);
            vec![
                sub(&pp, t!("Kullanıcı klasörleri"), Some(t!("Masaüstü, İndirilenler, Belgeler, Resimler, Müzik ve Videolar sabitlenenlerden ayrı, kendi bölümlerinde")), switch("sb-user-folders", &pp, user_folders, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_user_folders = !user_folders)
                })),
                sub(
                    &pp,
                    t!("Son klasörler"),
                    Some(t!("En son gidilen klasörler, sabitlenenlerin altında kendi bölümlerinde")),
                    dropdown(
                        "sb-recent",
                        &pp,
                        recent,
                        vec![(0, t!("Kapalı").to_string()), (5, "5".to_string()), (10, "10".to_string())],
                        |s, v| s.sidebar_recent = v,
                    ),
                ),
                sub(
                    &pp,
                    t!("Klasör geçmişi"),
                    Some(t!("Gidilen klasörler; kenar çubuğu, Ctrl+P, Ctrl+G ve komut paleti bunları gösterir")),
                    button("sb-recent-clear", &pp, t!("Temizle"), |_, cx| {
                        crate::folder_history::forget(None);
                        cx.refresh_windows();
                    }),
                ),
                sub(&pp, t!("Klasör grupları"), Some(t!("Sabitlenenlerin altında kendi adlarınızla klasör grupları ve bir Yeni grup düğmesi")), switch("sb-groups", &pp, groups_on, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_groups_on = !groups_on)
                })),
                sub(&pp, t!("Sürücüler"), None, switch("sb-drives", &pp, shown("drives"), {
                    let on = shown("drives");
                    move |_, cx| settings::update(cx, |s| show_section(s, "drives", !on))
                })),
                sub(&pp, t!("Sürücülerin doluluk çubuğu"), Some(t!("Her sürücünün adının altında ne kadarının dolu olduğunu gösteren ince çubuk")), switch("sb-drive-bars", &pp, bars, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_bars = !bars)
                })),
                sub(&pp, t!("Sürücülerin doluluğunu sayıyla göster"), Some(t!("Her sürücünün çubuğunun altında kullanılan ve toplam alan")), switch("sb-drive-space", &pp, space, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_space = !space)
                })),
                sub(&pp, t!("Boş alanı göster"), Some(t!("Sayılar kullanılan yerine boş alanı ve toplamı söyler")), switch("sb-drive-free", &pp, free, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_free = !free)
                })),
                sub(&pp, t!("Bulut ve Linux"), None, switch("sb-cloud", &pp, shown("cloud"), {
                    let on = shown("cloud");
                    move |_, cx| settings::update(cx, |s| show_section(s, "cloud", !on))
                })),
                sub(&pp, t!("Kütüphaneler"), Some(t!("Sabitlenenlerle aynı klasörleri gösterir")), switch("sb-libs", &pp, libs, move |_, cx| {
                    settings::update(cx, |s| s.show_libraries = !libs)
                })),
                sub(&pp, t!("Ağ sürücüleri Ağ bölümünde"), Some(t!("Eşlenmiş ağ sürücüleri Sürücüler yerine Ağ bölümünde listelenir")), switch("sb-net-drives", &pp, net_apart, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_network_drives_apart = !net_apart)
                })),
                sub(&pp, t!("Ağ"), None, switch("sb-net", &pp, shown("network"), {
                    let on = shown("network");
                    move |_, cx| settings::update(cx, |s| show_section(s, "network", !on))
                })),
                sub(&pp, t!("Etiketler"), None, switch("sb-tags", &pp, shown("tags"), {
                    let on = shown("tags");
                    move |_, cx| settings::update(cx, |s| show_section(s, "tags", !on))
                })),
                // (discussion 720)
                sub(&pp, t!("Geri Dönüşüm Kutusu"), None, switch("sb-recycle-shown", &pp, shown("recycle"), {
                    let on = shown("recycle");
                    move |_, cx| settings::update(cx, |s| show_section(s, "recycle", !on))
                })),
                sub(
                    &pp,
                    t!("Geri Dönüşüm Kutusu'nun yeri"),
                    Some(t!("En altta Ayarlar'ın üstünde, listede Etiketler'in altında (HyperDownload ile birlikte) ya da sabitlenmiş klasörlerin arasında")),
                    dropdown(
                        "sb-recycle-place",
                        &pp,
                        recycle_place,
                        vec![
                            (settings::SidebarRecyclePlace::Bottom, t!("En altta").to_string()),
                            (settings::SidebarRecyclePlace::List, t!("Listede").to_string()),
                            (settings::SidebarRecyclePlace::Pinned, t!("Sabitlenenlerde").to_string()),
                        ],
                        |s, v| s.sidebar_recycle_place = v,
                    ),
                ),
                // the folder tree (crate::sidebar_tree)
                sub(&pp, t!("Klasör ağacı"), Some(t!("Kenar çubuğunun altına, sürücüleri ve kullanıcı klasörünü açılıp kapanan bir ağaç olarak gösteren Klasörler bölümü ekler")), switch("sb-tree", &pp, tree_on, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree = !tree_on)
                })),
                sub(&pp, t!("Açık klasörü izle"), Some(t!("Gezindikçe ağaç, açık klasöre giden dalı açar, klasörü seçili gösterir ve görünür yere kaydırır")), switch("sb-tree-follow", &pp, tree_follow, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree_follow = !tree_follow)
                })),
            ]
        },
        cx,
    )));
    let (bar_hidden, bar_extra) = (s.toolbar_hidden.clone(), s.toolbar_extra.clone());
    let commands = s.toolbar_commands.clone();
    let explorer = s.windows_file_explorer_theme;
    let bar_order = crate::toolbar_layout::order(&s.toolbar_order, explorer);
    let bar_looks = s.toolbar_look.clone();
    let icon_size = s.toolbar_icon_size;
    let windows_icons = s.toolbar_windows_icons;
    // the switch and the buttons it shows stand together (issue 111)
    v.push((ag(AppearanceGroup::Toolbar), card(p, L::PanelTop, t!("Araç çubuğunu göster"), Some("Ctrl+Shift+B"), sw("toolbar", p, s.show_toolbar, |s, v| s.show_toolbar = v))));
    v.push((ag(AppearanceGroup::Toolbar), expander(
        "toolbar-buttons",
        p,
        L::PanelTop,
        t!("Araç çubuğu düğmeleri"),
        None,
        None,
        move || {
            use crate::toolbar_layout::{Look, SEP};
            // (key, id, label, off unless asked for)
            const BUTTONS: [(&str, &str, &str, bool); 32] = [
                ("new", "tb-new", "Yeni", false),
                ("newfolder", "tb-newfolder", "Yeni klasör", true),
                ("cut", "tb-cut", "Kes", false),
                ("copy", "tb-copy", "Kopyala", false),
                ("paste", "tb-paste", "Yapıştır", false),
                ("rename", "tb-rename", "Yeniden adlandır", false),
                ("share", "tb-share", "Paylaş", false),
                ("ferry", "tb-ferry", "Ferry ile gönder", true),
                ("delete", "tb-delete", "Sil", false),
                ("props", "tb-props", "Özellikler", false),
                ("edit", "tb-edit", "Metin düzenleyicide düzenle", true),
                ("terminal", "tb-terminal", "Terminalde aç", true),
                ("terminaladmin", "tb-terminaladmin", "Terminalde yönetici olarak aç", true),
                ("hidden", "tb-hidden", "Gizli öğeleri göster/gizle", true),
                ("extensions", "tb-extensions", "Dosya uzantıları", true),
                ("dual", "tb-dual", "Çift panel", true),
                ("shelf", "tb-shelf", "Raf", true),
                ("refresh", "tb-refresh", "Yenile", true),
                ("undo", "tb-undo", "Geri al", true),
                ("redo", "tb-redo", "Yinele", true),
                ("selectall", "tb-selectall", "Tümünü seç", true),
                ("selectnone", "tb-selectnone", "Hiçbirini seçme", true),
                ("invertsel", "tb-invertsel", "Seçimi tersine çevir", true),
                ("selectsame", "tb-selectsame", "Aynı türdekileri seç", true),
                ("compress", "tb-compress", "Sıkıştır", true),
                ("extract", "tb-extract", "Çıkar", true),
                ("more", "tb-more", "Diğer", false),
                ("filter", "tb-filter", "Filtrele", false),
                ("sort", "tb-sort", "Sırala ve gruplandır", false),
                ("view", "tb-view", "Görünüm", false),
                ("preview", "tb-preview", "Önizleme paneli", false),
                ("settings", "tb-settings", "Ayarlar", true),
            ];
            let button_of = |key: &str| BUTTONS.iter().find(|b| b.0 == key).copied();
            let shown_switch = |key: &'static str, id: &'static str, optional: bool| {
                let shown = if optional { bar_extra.iter().any(|k| k == key) } else { !bar_hidden.iter().any(|k| k == key) };
                switch(id, &pp, shown, move |_, cx| {
                    settings::update(cx, |s| {
                        let list = if optional { &mut s.toolbar_extra } else { &mut s.toolbar_hidden };
                        list.retain(|k| k != key);
                        // (the optional ones are listed when on, the others when off)
                        if shown != optional {
                            list.push(key.to_string());
                        }
                    })
                })
            };
            // a button's look: as it was, its picture, its word, or both (issue 374)
            let look_box = |key: &'static str| {
                let now = crate::toolbar_layout::look_of(&bar_looks, key);
                let name = |l: Look| -> &'static str {
                    match l {
                        Look::Auto => t!("Otomatik"),
                        Look::Icon => t!("Simge"),
                        Look::Text => t!("Yazı"),
                        Look::Both => t!("Simge ve yazı"),
                    }
                };
                crate::select_box::select_box_h(format!("tb-look-{key}"), &pp, name(now), 32., move |_| {
                    [Look::Auto, Look::Icon, Look::Text, Look::Both]
                        .into_iter()
                        .map(|l| {
                            Choice::new(name(l), l == now, move |_, cx| {
                                settings::update(cx, |s| s.toolbar_look = crate::toolbar_layout::with_look(&s.toolbar_look, key, l))
                            })
                        })
                        .collect()
                })
            };
            let set_order = move |o: Vec<String>, cx: &mut App| settings::update(cx, move |s| s.toolbar_order = o);
            // up and down for the entry at `i` of the left group (issue 373: "move it to another position")
            let arrows = |i: usize| {
                let (up, down) = (bar_order.clone(), bar_order.clone());
                h_flex()
                    .gap_1()
                    .child(icon_button(("tb-up", i), &pp, L::ChevronUp, t!("Yukarı taşı"), move |_, cx| set_order(crate::toolbar_layout::moved(&up, i, true), cx)))
                    .child(icon_button(("tb-down", i), &pp, L::ChevronDown, t!("Aşağı taşı"), move |_, cx| set_order(crate::toolbar_layout::moved(&down, i, false), cx)))
            };
            let mut rows: Vec<AnyElement> = Vec::new();
            // the pictures' size (issue 248)
            rows.push(sub(
                &pp,
                t!("Simge boyutu"),
                None,
                crate::select_box::select_box_h(
                    "tb-icon-size",
                    &pp,
                    match icon_size {
                        settings::ToolbarIconSize::Small => t!("Küçük"),
                        settings::ToolbarIconSize::Medium => t!("Orta boy"),
                        settings::ToolbarIconSize::Large => t!("Büyük"),
                    },
                    32.,
                    move |_| {
                        [(settings::ToolbarIconSize::Small, t!("Küçük")), (settings::ToolbarIconSize::Medium, t!("Orta boy")), (settings::ToolbarIconSize::Large, t!("Büyük"))]
                            .into_iter()
                            .map(|(v, l)| Choice::new(l, v == icon_size, move |_, cx| settings::update(cx, |s| s.toolbar_icon_size = v)))
                            .collect()
                    },
                ),
            ));
            // Windows' own pictures, as in the Explorer look (issue 382)
            if !explorer {
                rows.push(sub(
                    &pp,
                    t!("Windows simgeleri"),
                    Some(t!("Araç çubuğunda Windows Dosya Gezgini'nin simgeleri")),
                    switch("tb-win-icons", &pp, windows_icons, move |_, cx| settings::update(cx, |s| s.toolbar_windows_icons = !windows_icons)),
                ));
            }
            // the pictures in the accent colour (issue 413)
            let accent_icons = s.toolbar_accent_icons;
            rows.push(sub(
                &pp,
                t!("Simgeler vurgu renginde"),
                Some(t!("Araç çubuğunun simgeleri Windows'un vurgu renginde, Files'taki gibi")),
                switch("tb-accent-icons", &pp, accent_icons, move |_, cx| settings::update(cx, |s| s.toolbar_accent_icons = !accent_icons)),
            ));
            // the left group in its order, lines included
            for (i, name) in bar_order.iter().enumerate() {
                // where the right side begins: what is under it stands at the right of the bar (issue 405)
                if name == crate::toolbar_layout::GAP {
                    rows.push(sub(&pp, t!("Sağ taraf"), Some(t!("Altındaki düğmeler araç çubuğunun sağında durur")), arrows(i).into_any_element()));
                    continue;
                }
                if name == SEP {
                    let o = bar_order.clone();
                    let remove = button(("tb-sep-x", i), &pp, t!("Kaldır"), move |_, cx| set_order(crate::toolbar_layout::without(&o, i), cx));
                    rows.push(sub(&pp, t!("Ayırıcı"), None, h_flex().gap_2().items_center().child(arrows(i)).child(remove).into_any_element()));
                    continue;
                }
                let Some((key, id, label, optional)) = button_of(name) else { continue };
                let controls = h_flex().gap_2().items_center().child(look_box(key)).child(arrows(i)).child(shown_switch(key, id, optional));
                rows.push(sub_icon(&pp, toolbar_icon_of(key), crate::i18n::t(label), None, controls.into_any_element()));
            }
            // the right group: shown or not, the look of Sort and View, and its order (issue 405)
            let right = crate::toolbar_layout::right_order(&s.toolbar_right_order, explorer);
            for (i, key) in right.iter().enumerate() {
                let Some((key, id, label, optional)) = button_of(key) else { continue };
                let (up, down) = (right.clone(), right.clone());
                let set_right = |o: Vec<String>, cx: &mut App| settings::update(cx, move |s| s.toolbar_right_order = o);
                let arrows = h_flex()
                    .gap_1()
                    .child(icon_button(("tb-r-up", i), &pp, L::ChevronUp, t!("Yukarı taşı"), move |_, cx| set_right(crate::toolbar_layout::moved(&up, i, true), cx)))
                    .child(icon_button(("tb-r-down", i), &pp, L::ChevronDown, t!("Aşağı taşı"), move |_, cx| set_right(crate::toolbar_layout::moved(&down, i, false), cx)));
                let controls = h_flex().gap_2().items_center().when(matches!(key, "sort" | "view"), |d| d.child(look_box(key))).child(arrows).child(shown_switch(key, id, optional));
                rows.push(sub_icon(&pp, toolbar_icon_of(key), crate::i18n::t(label), None, controls.into_any_element()));
            }
            // (Settings, when it is not in either group, stands in the address row: its switch is under "Address bar buttons")
            // the More menu's Exit (issue 443)
            let exit_shown = !bar_hidden.iter().any(|k| k == crate::ctx_menu::MORE_EXIT);
            rows.push(sub(
                &pp,
                t!("Diğer menüsünde Çıkış"),
                Some(t!("Diğer'de başka bir şey kalmayınca düğmesi de gizlenir")),
                switch("tb-more-exit", &pp, exit_shown, move |_, cx| {
                    settings::update(cx, |s| {
                        s.toolbar_hidden.retain(|k| k != crate::ctx_menu::MORE_EXIT);
                        if exit_shown {
                            s.toolbar_hidden.push(crate::ctx_menu::MORE_EXIT.to_string());
                        }
                    })
                }),
            ));
            // the button that folds the groups, at the right of the bar while the list is in groups (issue 4637)
            let groups_shown = !bar_hidden.iter().any(|k| k == "groups");
            rows.push(sub_icon(
                &pp,
                L::ChevronsDownUp,
                t!("Tüm grupları daralt / genişlet"),
                Some(t!("Liste gruplara ayrılınca araç çubuğunun sağında görünür")),
                switch("tb-groups", &pp, groups_shown, move |_, cx| {
                    settings::update(cx, |s| {
                        s.toolbar_hidden.retain(|k| k != "groups");
                        if groups_shown {
                            s.toolbar_hidden.push("groups".to_string());
                        }
                    })
                }),
            ));
            rows.push(more_hidden_row(&pp, &bar_hidden));
            let with_line = bar_order.clone();
            rows.push(sub(
                &pp,
                t!("Ayırıcı"),
                None,
                h_flex()
                    .gap_2()
                    .child(button("tb-add-sep", &pp, t!("Ayırıcı ekle"), move |_, cx| set_order(crate::toolbar_layout::with_line(&with_line), cx)))
                    .child(button("tb-reset-order", &pp, t!("Varsayılan sıra"), |_, cx| settings::update(cx, |s| {
                        s.toolbar_order.clear();
                        s.toolbar_right_order.clear();
                    })))
                    .into_any_element(),
            ));
            rows.extend(commands.into_iter().enumerate().map(|(i, command)| {
                sub(&pp, command.name(), Some(&command.program), crate::quick_commands::controls(i, command.clone(), &pp).into_any_element())
            }));
            let add = crate::i18n::tx("Komut ekle", "Add command");
            rows.push(sub(
                &pp,
                crate::i18n::tx("Özel komutlar", "Custom commands"),
                None,
                button("add-quick-command", &pp, add, |window, cx| crate::quick_commands::edit(None, window, cx)),
            ));
            rows
        },
        cx,
    )));
    // the buttons beside the address bar (issue 438: the Settings button's switch was among the toolbar's, but it stands there)
    let in_toolbar = |key: &str| {
        crate::toolbar_layout::order(&s.toolbar_order, explorer).iter().any(|o| o == key)
            || crate::toolbar_layout::right_order(&s.toolbar_right_order, explorer).iter().any(|r| r == key)
    };
    if !in_toolbar("settings") {
        let settings_shown = s.toolbar_extra.iter().any(|k| k == "settings");
        let pp = p.clone();
        v.push((ag(AppearanceGroup::Toolbar), expander(
            "address-buttons",
            p,
            L::TextCursorInput,
            t!("Adres çubuğu düğmeleri"),
            None,
            None,
            move || {
                vec![sub(
                    &pp,
                    t!("Ayarlar"),
                    Some(t!("Adres çubuğunun sağında, Ayarlar'ı açan düğme")),
                    switch("tb-settings", &pp, settings_shown, move |_, cx| {
                        settings::update(cx, |s| {
                            s.toolbar_extra.retain(|k| k != "settings");
                            if !settings_shown {
                                s.toolbar_extra.push("settings".to_string());
                            }
                        })
                    }),
                )]
            },
            cx,
        )));
    }
    // the accent colour over parts of the window's top, each on its own switch (2026-12-14)
    let accent_parts = [s.accent_active_tab, s.accent_address_bar, s.accent_commandbar];
    v.push((ag(AppearanceGroup::Theme), expander(
        "accent-parts",
        p,
        L::Palette,
        t!("Vurgu rengi pencerenin üstünde"),
        Some(t!("Seçili sekme, adres çubuğu ve komut çubuğu vurgu renginin hafif bir tonunu alır, her biri kendi anahtarıyla.")),
        None,
        move || {
            const PARTS: [(&str, &str); 3] = [
                ("accent-active-tab", "Seçili sekme"),
                ("accent-address-bar", "Adres çubuğu"),
                ("accent-commandbar", "Komut çubuğu"),
            ];
            PARTS
                .iter()
                .enumerate()
                .map(|(i, &(id, label))| {
                    let on = accent_parts[i];
                    sub(&pp, crate::i18n::t(label), None, switch(id, &pp, on, move |_, cx| settings::update(cx, |s| {
                        let field = match i {
                            0 => &mut s.accent_active_tab,
                            1 => &mut s.accent_address_bar,
                            _ => &mut s.accent_commandbar,
                        };
                        *field = !on;
                    })))
                })
                .collect()
        },
        cx,
    )));
    let home_hidden = s.home_hidden.clone();
    let recent_arrivals = s.recent_arrivals;
    let split_drives = s.home_split_drives;
    let drives_list = s.home_drives_list;
    v.push((ag(AppearanceGroup::Home), expander(
        "home-sections",
        p,
        L::House,
        t!("Ana sayfa bölümleri"),
        None,
        None,
        move || {
            const SECTIONS: [(&str, &str, &str); 6] = [
                ("quick", "hm-quick", "Hızlı Erişim"),
                ("drives", "hm-drives", "Sürücüler"),
                ("devices", "hm-devices", "Cihazlar"),
                ("network", "hm-network", "Ağ konumları"),
                ("tags", "hm-tags", "Etiketler"),
                ("recent", "hm-recent", "Son kullanılanlar"),
            ];
            let mut rows: Vec<AnyElement> = SECTIONS
                .iter()
                .map(|&(key, id, label)| {
                    let on = !home_hidden.iter().any(|h| h == key);
                    sub(&pp, crate::i18n::t(label), None, switch(id, &pp, on, move |_, cx| settings::update(cx, |s| show_home_section(s, key, !on))))
                })
                .collect();
            // (issue 563)
            rows.push(sub(
                &pp,
                t!("Son kullanılanlarda indirilen ve kopyalanan dosyalar"),
                Some(t!("İndirilenler'e yeni gelen ve bu bilgisayara kopyalanan dosyalar, açılmasalar da listede görünür. Kapalıyken yalnızca açtığınız öğeler.")),
                switch("hm-recent-arrivals", &pp, recent_arrivals, move |_, cx| settings::update(cx, |s| s.recent_arrivals = !recent_arrivals)),
            ));
            // the drives in groups, as This PC has them, each group on its own switch
            rows.push(sub(&pp, crate::i18n::t("Sürücüleri gruplara ayır"), Some(crate::i18n::t("Yerel diskler, çıkarılabilir sürücüler (USB, disk) ve ağ sürücüleri ayrı başlıklar altında gösterilir, Bu bilgisayar'daki gibi.")), switch("hm-split-drives", &pp, split_drives, move |_, cx| settings::update(cx, |s| s.home_split_drives = !split_drives))));
            // the drives as This PC's Details view lists them, a row each (2026-12-14)
            rows.push(sub(&pp, crate::i18n::t("Sürücüleri liste olarak göster"), Some(crate::i18n::t("Sürücüler kart yerine satır satır gösterilir: ad, doluluk çubuğu, toplam boyut, boş alan ve dosya sistemi, Bu bilgisayar'ın Ayrıntılar görünümündeki gibi.")), switch("hm-drives-list", &pp, drives_list, move |_, cx| settings::update(cx, |s| s.home_drives_list = !drives_list))));
            if split_drives {
                for (key, id, label) in [("drives_local", "hm-drives-local", "Yerel diskler"), ("drives_removable", "hm-drives-removable", "Çıkarılabilir sürücüler"), ("drives_network", "hm-drives-network", "Ağ sürücüleri")] {
                    let on = !home_hidden.iter().any(|h| h == key);
                    rows.push(sub(&pp, crate::i18n::t(label), None, switch(id, &pp, on, move |_, cx| settings::update(cx, |s| show_home_section(s, key, !on)))));
                }
            }
            rows
        },
        cx,
    )));
    // under headings, each group's settings in the order they were added above
    let mut out = Vec::with_capacity(v.len() + AppearanceGroup::ALL.len());
    for group in AppearanceGroup::ALL {
        let (mine, rest): (Vec<_>, Vec<_>) = v.into_iter().partition(|(g, _)| *g == group);
        v = rest;
        if !mine.is_empty() {
            part_at(out.len(), group.sub());
            out.push(section(p, group.title()));
            out.extend(mine.into_iter().map(|(_, e)| e));
        }
    }
    out
}

/// The headings of the Appearance page, in the page's order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AppearanceGroup {
    Theme,
    Text,
    Window,
    Tabs,
    Toolbar,
    Sidebar,
    Files,
    Preview,
    Home,
}

/// A row of the Appearance page goes into `g`'s group: the search notes it on the group's sub-page from here on. (The group is
/// evaluated before the row's card in each `(group, card)` pair, so the card notes itself in the right place.)
fn ag(g: AppearanceGroup) -> AppearanceGroup {
    note_as(g.sub());
    g
}

impl AppearanceGroup {
    /// The sub-page a heading's settings are on now.
    fn sub(self) -> Sub {
        match self {
            Self::Theme | Self::Text => Sub::AppearanceTheme,
            Self::Window => Sub::AppearanceWindow,
            Self::Tabs => Sub::Tabs,
            Self::Toolbar => Sub::AppearanceBars,
            Self::Sidebar => Sub::AppearanceSidebar,
            Self::Files => Sub::FilesView,
            Self::Preview => Sub::FilesPreview,
            Self::Home => Sub::AppearanceHome,
        }
    }

    const ALL: [AppearanceGroup; 9] = [Self::Theme, Self::Text, Self::Window, Self::Tabs, Self::Toolbar, Self::Sidebar, Self::Files, Self::Preview, Self::Home];

    fn title(self) -> &'static str {
        match self {
            Self::Theme => t!("Tema"),
            Self::Text => t!("Yazı"),
            Self::Window => t!("Pencere"),
            Self::Tabs => t!("Sekmeler"),
            Self::Toolbar => t!("Araç çubuğu"),
            Self::Sidebar => t!("Kenar çubuğu"),
            Self::Files => t!("Dosya listesi"),
            Self::Preview => t!("Önizleme paneli"),
            Self::Home => t!("Ana sayfa"),
        }
    }
}

fn hsla_alpha(c: u32, a: f32) -> Hsla {
    let mut h: Hsla = rgb(c).into();
    h.a = a;
    h
}

/// Every font installed on the PC (alphabetical, without internal `.` or vertical `@` faces).
fn font_choices(cx: &App) -> Vec<String> {
    // the built-in Inal Sans is in the list too, beside the installed fonts
    crate::ui_font::register(cx);
    built_in_first(sort_font_names(crate::themes::personal_fonts(cx)))
}

/// Only the interface picker offers Inal Sans ahead of the system default.
fn interface_fonts(names: Vec<String>) -> impl Iterator<Item = String> {
    let mut names = names.into_iter().peekable();
    let recommended = names.next_if(|name| name == crate::ui_font::INAL_SANS);
    recommended.into_iter().chain(std::iter::once(String::new())).chain(names)
}

/// The built-in Inal Sans at the head of the list (the user, 2026-12-18), the installed fonts after it as they were.
fn built_in_first(mut names: Vec<String>) -> Vec<String> {
    if let Some(i) = names.iter().position(|n| n == crate::ui_font::INAL_SANS) {
        let own = names.remove(i);
        names.insert(0, own);
    }
    names
}

/// Filters out blank, internal (`.…`), and vertical (`@…`) font faces, then sorts alphabetically without duplicates.
fn sort_font_names(names: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = names
        .into_iter()
        .filter(|f| {
            let trimmed = f.trim();
            !trimmed.is_empty() && !trimmed.starts_with('.') && !trimmed.starts_with('@')
        })
        .collect();
    out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    out.dedup();
    out
}

fn layout(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    use rf_core::SortKey;
    let mut v = vec![
        card(
            p,
            L::FolderSync,
            t!("Düzen ve sıralamayı tüm klasörlerde eşitle"),
            Some(t!("Kapalıyken her klasör kendi görünümünü ve sıralamasını hatırlar.")),
            sw("sync-layout", p, s.sync_layout, |s, v| s.sync_layout = v),
        ),
        card(
            p,
            L::MousePointer,
            t!("Ctrl+tekerlek düzeni değiştirsin"),
            Some(t!("Açıkken Ctrl+tekerlek düzenler arasında gezer (Ayrıntılar, Liste, Kartlar, Izgara, Sütunlar), Ctrl+Shift+tekerlek o düzenin boyutunu değiştirir. Kapalıyken Explorer'daki gibi yakınlaştırır.")),
            sw("ctrl-wheel-layouts", p, s.ctrl_wheel_layouts, |s, v| s.ctrl_wheel_layouts = v),
        ),
        card(
            p,
            L::MousePointer,
            t!("Ctrl+tekerlek yalnızca kaydırsın"),
            Some(t!("Açıkken Ctrl basılıyken de tekerlek ve dokunmatik yüzey listeyi kaydırır; Ctrl+tıklamayla seçerken görünüm değişmez.")),
            sw("ctrl-wheel-scrolls", p, s.ctrl_wheel_scrolls, |s, v| s.ctrl_wheel_scrolls = v),
        ),
        card(
            p,
            L::MousePointer,
            t!("Dokunmatik yüzeyle sıkıştırınca boyut değişsin"),
            Some(t!("Açıkken iki parmakla sıkıştırmak veya açmak öğe boyutunu değiştirir (Ctrl+tekerlek gibi). Kapalıyken hareket yoksayılır.")),
            sw("pinch-zoom", p, s.pinch_zoom, |s, v| s.pinch_zoom = v),
        ),
        card(
            p,
            L::LayoutGrid,
            t!("Varsayılan düzen"),
            Some(t!("Uyarlanabilir: çoğunlukla resim/video olan klasörler ızgarada açılır.")),
            dropdown(
                "view",
                p,
                s.default_view,
                vec![
                    (DefaultView::Details, t!("Ayrıntılar").into()),
                    (DefaultView::Grid, t!("Izgara").into()),
                    (DefaultView::Columns, t!("Sütunlar").into()),
                    (DefaultView::List, t!("Liste").into()),
                    (DefaultView::Cards, t!("Kartlar").into()),
                    (DefaultView::Adaptive, t!("Uyarlanabilir").into()),
                ],
                |s, v| s.default_view = v,
            ),
        ),
        // (Discussion 730: Downloads small in one pane, a new archive opened big in the other)
        card(
            p,
            L::Rows3,
            t!("Varsayılan satır boyutu"),
            Some(t!("Kendi düzeni olmayan klasörler Ayrıntılar ve Liste'de bu boyutta açılır")),
            dropdown("default-row-size", p, s.default_row_size, size_steps(crate::folder_view::ROW_SIZES, 1), |s, v| s.default_row_size = v),
        ),
        card(
            p,
            L::LayoutGrid,
            t!("Varsayılan simge boyutu"),
            Some(t!("Kendi düzeni olmayan klasörler ızgarada bu boyutta açılır")),
            dropdown("default-grid-size", p, s.default_grid_size, size_steps(crate::folder_view::GRID_SIZES.map(|g| g.0), 2), |s, v| s.default_grid_size = v),
        ),
        section(p, t!("Sıralama ve gruplama")),
        card(
            p,
            L::ArrowUpDown,
            t!("Sırala"),
            None,
            dropdown(
                "sort",
                p,
                s.default_sort,
                vec![
                    (SortKey::Name, t!("Ad").into()),
                    (SortKey::Modified, t!("Değiştirme tarihi").into()),
                    (SortKey::Created, t!("Oluşturma tarihi").into()),
                    (SortKey::Type, t!("Tür").into()),
                    (SortKey::Size, t!("Boyut").into()),
                ],
                |s, v| s.default_sort = v,
            ),
        ),
        card(p, L::ArrowDownWideNarrow, t!("Azalan sırada"), None, sw("sort-desc", p, s.default_sort_desc, |s, v| s.default_sort_desc = v)),
        card(p, L::FolderUp, t!("Önce klasörler"), None, sw("dirs-first", p, s.folders_first, |s, v| s.folders_first = v)),
        card(
            p,
            L::ListTree,
            t!("Gruplandır"),
            None,
            dropdown(
                "group",
                p,
                group_ix(&s.default_group),
                vec![
                    (0, t!("Yok").into()),
                    (1, t!("Ad").into()),
                    (2, t!("Tür").into()),
                    (3, t!("Değiştirme tarihi").into()),
                    (4, t!("Boyut").into()),
                    (5, t!("Oluşturma tarihi").into()),
                    (6, t!("Yıl").into()),
                    (7, t!("Ay").into()),
                    (8, t!("Gün").into()),
                    (9, t!("Etiket").into()),
                ],
                |s, v| s.default_group = crate::folder_view::GroupBy::ALL[v.min(9)].1.into(),
            ),
        ),
        section(p, t!("Ayrıntılar görünümü")),
    ];
    let c = s.columns.clone();
    let pp = *p;
    v.push(expander(
        "columns",
        p,
        L::Columns3,
        t!("Sütunlar"),
        Some(t!("Ad sütunu her zaman görünür")),
        None,
        move || {
            type Set = fn(&mut Settings, bool);
            let rows: [(&str, bool, Set); 11] = [
                (t!("Değiştirme tarihi"), c.modified, |s, v| s.columns.modified = v),
                (t!("Oluşturma tarihi"), c.created, |s, v| s.columns.created = v),
                (t!("Tür"), c.kind, |s, v| s.columns.kind = v),
                (t!("Boyut"), c.size, |s, v| s.columns.size = v),
                (t!("Dosya etiketi"), c.tags, |s, v| s.columns.tags = v),
                (t!("Git durumu"), c.git, |s, v| s.columns.git = v),
                (t!("Eşitleme durumu"), c.sync, |s, v| s.columns.sync = v),
                (t!("Son commit mesajı"), c.git_message, |s, v| s.columns.git_message = v),
                (t!("Commit yazarı"), c.git_author, |s, v| s.columns.git_author = v),
                (t!("Commit tarihi"), c.git_date, |s, v| s.columns.git_date = v),
                (t!("Commit hash"), c.git_hash, |s, v| s.columns.git_hash = v),
            ];
            rows.into_iter()
                .enumerate()
                .map(|(i, (label, on, set))| sub(&pp, label, None, switch(("col-sw", i), &pp, on, move |_, cx| settings::update(cx, |s| set(s, !on)))))
                .collect()
        },
        cx,
    ));
    v
}

pub fn group_ix(g: &str) -> usize {
    crate::folder_view::GroupBy::ALL.iter().position(|(_, name)| *name == g).unwrap_or(0)
}

fn files(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let mut v = vec![section(p, t!("Görünüm"))];
    let (h, sys, dot) = (s.show_hidden, s.show_system_files, s.show_dot_files);
    let pp = *p;
    v.push(expander(
        "hidden",
        p,
        L::EyeOff,
        t!("Gizli öğeler"),
        None,
        None,
        move || {
            vec![
                sub(&pp, t!("Gizli öğeleri göster"), Some("Ctrl+H"), switch("h1", &pp, h, move |_, cx| settings::update(cx, |s| s.show_hidden = !h))),
                sub(
                    &pp,
                    t!("Korunan işletim sistemi dosyalarını göster"),
                    Some(t!("desktop.ini, thumbs.db gibi sistem dosyaları")),
                    switch("h2", &pp, sys, move |_, cx| settings::update(cx, |s| s.show_system_files = !sys)),
                ),
                sub(
                    &pp,
                    t!("Nokta ile başlayan dosyaları göster"),
                    Some(t!("Kapalıyken .git, .config gibi öğeler gizli sayılır")),
                    switch("h3", &pp, dot, move |_, cx| settings::update(cx, |s| s.show_dot_files = !dot)),
                ),
            ]
        },
        cx,
    ));
    v.push(card(p, L::FileType, t!("Dosya uzantılarını göster"), None, sw("ext", p, s.show_extensions, |s, v| s.show_extensions = v)));
    if s.show_extensions {
        v.push(card(
            p,
            L::Link,
            t!("Kısayol uzantılarını gizle"),
            Some(t!("Dosya uzantıları açıkken bile .lnk, .url, .pif ve .appref-ms uzantılarını gizler")),
            sw("hide-shortcut-ext", p, s.hide_shortcut_extensions, |s, v| s.hide_shortcut_extensions = v),
        ));
    }
    v.push(card(
        p,
        L::Link,
        t!("Kısayol oklarını gizle"),
        Some(t!("Kısayolların simgesinin köşesindeki küçük ok, klasörlerde ve masaüstünde çizilmez")),
        sw("hide-shortcut-arrows", p, s.hide_shortcut_arrows, |s, v| s.hide_shortcut_arrows = v),
    ));
    v.push(card(p, L::Image, t!("Küçük resimleri göster"), None, sw("thumbs", p, s.show_thumbnails, |s, v| s.show_thumbnails = v)));
    if s.show_thumbnails {
        v.push(card(p, L::List, t!("Liste düzeninde de küçük resim göster"), None, sw("thumbs-list", p, s.list_thumbnails, |s, v| s.list_thumbnails = v)));
    }
    let placeholder_choices = || {
        vec![
            (PlaceholderIconsPref::Off, t!("Kapalı").into()),
            (PlaceholderIconsPref::Folders, t!("Yalnızca klasörler").into()),
            (PlaceholderIconsPref::Files, t!("Yalnızca dosyalar").into()),
            (PlaceholderIconsPref::All, t!("Dosyalar ve klasörler").into()),
        ]
    };
    let preview_placeholder = s.windows_preview_icons;
    v.push(expander(
        "win-icons",
        p,
        L::Image,
        t!("Yüklenirken Windows simgeleri"),
        Some(t!("Bir öğenin kendi resmi gelene kadar ve önizleme bölmesinde, rustyfiles'ın simgeleri yerine Windows'un o türün simgesi gösterilir (klasörün, dosya türünün, kişiselleştirilmiş simgenin)")),
        Some(dropdown("win-icons", p, s.windows_placeholder_icons, placeholder_choices(), |s, v| s.windows_placeholder_icons = v)),
        move || {
            vec![sub(
                &pp,
                t!("Önizleme paneli"),
                Some(t!("Önizleme panelinde küçük resmi olmayan öğeler için Windows simgeleri")),
                dropdown(
                    "win-preview-icons",
                    &pp,
                    preview_placeholder,
                    vec![
                        (None, t!("Yukarıdakiyle aynı").into()),
                        (Some(PlaceholderIconsPref::Off), t!("Kapalı").into()),
                        (Some(PlaceholderIconsPref::Folders), t!("Yalnızca klasörler").into()),
                        (Some(PlaceholderIconsPref::Files), t!("Yalnızca dosyalar").into()),
                        (Some(PlaceholderIconsPref::All), t!("Dosyalar ve klasörler").into()),
                    ],
                    |s, v| s.windows_preview_icons = v,
                ),
            )]
        },
        cx,
    ));
    v.push(card(
        p,
        L::BadgeCheck,
        t!("Diğer programların simge işaretlerini göster"),
        Some(t!("Google Drive, OneDrive, TortoiseGit gibi programların Gezgin'de simgelerin köşesine koyduğu durum işaretleri.")),
        sw("overlays", p, s.show_overlays, |s, v| s.show_overlays = v),
    ));
    v.push(card(p, L::SquareCheck, t!("Seçerken onay kutularını göster"), None, sw("checkboxes", p, s.show_checkboxes, |s, v| s.show_checkboxes = v)));
    // (Total Commander's ".." row, off by default)
    v.push(card(
        p,
        L::FolderUp,
        t!("Listenin başında üst klasör (..) satırı"),
        Some(t!("Ayrıntılar ve Izgara görünümünde. Çift tıklamak ya da üzerindeyken Enter üst klasöre çıkar; seçilmez, sayılmaz, sürüklenmez.")),
        sw("parent-row", p, s.parent_row, |s, v| s.parent_row = v),
    ));

    part_at(v.len(), Sub::FilesBehaviour);
    v.push(section(p, t!("Davranışlar")));
    v.push(card(
        p,
        L::MousePointerClick,
        t!("Öğeleri tek tıklamayla aç"),
        None,
        dropdown(
            "single-click",
            p,
            s.single_click,
            vec![(ClickPref::Never, t!("Asla").into()), (ClickPref::Home, t!("Yalnızca ana sayfa").into()), (ClickPref::Folders, t!("Yalnızca klasörler").into()), (ClickPref::Always, t!("Her zaman").into())],
            |s, v| s.single_click = v,
        ),
    ));
    v.push(card(p, L::SquarePlus, t!("Klasörleri yeni sekmede aç"), None, sw("dir-newtab", p, s.open_folders_in_new_tab, |s, v| s.open_folders_in_new_tab = v)));
    v.push(card(
        p,
        L::ClipboardPaste,
        t!("Yapıştırılan resmin biçimi"),
        Some(t!("Panodaki resim dosya olarak yapıştırıldığında kaydedileceği biçim. PNG kayıpsız; JPG ve WebP daha küçük dosya verir.")),
        dropdown(
            "paste-image-format",
            p,
            s.paste_image_format,
            vec![(crate::settings::PasteImageFormat::Png, "PNG".into()), (crate::settings::PasteImageFormat::Jpeg, "JPG".into()), (crate::settings::PasteImageFormat::Webp, "WebP".into())],
            |s, v| s.paste_image_format = v,
        ),
    ));
    part_at(v.len(), Sub::FilesDelete);
    v.push(card(
        p,
        L::Trash,
        t!("Silmeden önce onay iste"),
        None,
        dropdown(
            "confirm-del",
            p,
            s.confirm_delete,
            vec![
                (DeletePref::Always, t!("Her zaman").into()),
                (DeletePref::PermanentOnly, t!("Yalnızca kalıcı silmede").into()),
                (DeletePref::Never, t!("Asla").into()),
            ],
            |s, v| s.confirm_delete = v,
        ),
    ));
    v.push(card(
        p,
        L::TrashOff,
        t!("Silinenleri Geri Dönüşüm Kutusu'na taşı"),
        Some(t!("Kapalıyken Delete de kalıcı olarak siler, Shift+Delete gibi")),
        sw("delete-to-bin", p, s.delete_to_bin, |s, v| s.delete_to_bin = v),
    ));
    v.push(card(p, L::TriangleAlert, t!("Uzantı değişince uyar"), None, sw("ext-warn", p, s.warn_extension_change, |s, v| s.warn_extension_change = v)));
    v.push(card(
        p,
        L::Wand,
        t!("Adlardaki geçersiz karakterleri düzelt"),
        Some(t!("Windows'un kabul etmediği karakterler Enter'da düzeltilir: iki nokta \" - \" olur; / \\ | tire, \" tek tırnak olur; * ? < > çıkarılır.")),
        sw("fix-names", p, s.fix_name_characters, |s, v| s.fix_name_characters = v),
    ));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("F2 birden çok öğeyi yerinde yeniden adlandırır"),
        Some(t!("Seçili öğelerin adları birlikte düzenlenir: kutuda yazılan ya da silinen hepsinde olur, sağ tık sıra numarası ve tarih ekler. Kapalıyken toplu yeniden adlandırma penceresi açılır.")),
        sw("multi-rename", p, s.rename_several_in_place, |s, v| s.rename_several_in_place = v),
    ));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("Yeni öğeyi hemen yeniden adlandır"),
        Some(t!("Yeni bir dosya ya da klasör oluşturulunca adı seçili olarak hemen düzenlemeye açılır. Kapalıyken yeni öğe yalnızca seçilir.")),
        sw("rename-new-item", p, s.rename_new_item, |s, v| s.rename_new_item = v),
    ));
    part_at(v.len(), Sub::FilesBehaviour);
    v.push(card(p, L::MousePointer, t!("Üzerine gelince seç"), None, sw("hover-sel", p, s.select_on_hover, |s, v| s.select_on_hover = v)));
    v.push(card(
        p,
        L::Info,
        t!("Üzerine gelince ayrıntıları göster"),
        Some(t!("İşaretçi bir öğenin üzerinde durunca boyutu, tarihleri ve resmin boyutlarını gösteren kutu")),
        sw("hover-details", p, s.item_hover_details, |s, v| s.item_hover_details = v),
    ));
    // (only with the box it measures for)
    if s.item_hover_details {
        v.push(card(
            p,
            L::MousePointer,
            t!("Üzerine gelince klasör boyutlarını hesapla"),
            Some(t!("Boyutu henüz bilinmiyorsa klasörün boyutunu üzerine gelince ayrıntı kutusunda otomatik olarak hesaplar")),
            sw("calc-size-hover", p, s.folder_size_on_hover, |s, v| s.folder_size_on_hover = v),
        ));
    }
    // what typing in a folder's list does: select (Explorer), filter (issue 106), or the search box (Discord, 2026-11-30)
    let typing = |s: &Settings| if s.type_to_search { 2 } else if s.type_to_filter && s.filter_arrow_navigation { 3 } else if s.type_to_filter { 1 } else { 0 };
    let typing_label = |n: u8| match n {
        1 => t!("Bu klasörü süzer"),
        2 => t!("Arama kutusuna yazar"),
        3 => t!("Bu klasörü süzer ve ok tuşlarıyla gezinir"),
        _ => t!("Adı o harflerle başlayan öğeyi seçer"),
    };
    let now = typing(s);
    v.push(card(
        p,
        L::ListFilter,
        t!("Klasörde yazmaya başlamak"),
        Some(t!("Arama kutusunda yazılanlar bu klasörü süzer, Enter alt klasörlerde de arar.")),
        crate::select_box::select_box("type-action", p, typing_label(now), move |cx| {
            let now = typing(cx.global::<Settings>());
            [0u8, 1, 3, 2]
                .into_iter()
                .map(|n| {
                    Choice::new(typing_label(n), n == now, move |_, cx| {
                        settings::update(cx, move |s| {
                            s.type_to_filter = n == 1 || n == 3;
                            s.type_to_search = n == 2;
                            s.filter_arrow_navigation = n == 3;
                        })
                    })
                })
                .collect()
        }),
    ));
    v.push(card(
        p,
        L::Keyboard,
        t!("Backspace ile üst klasöre git"),
        Some(t!("Kapalıyken Backspace dosya listesinde geçmişte geri gider. Açıkken filtre boşsa üst klasöre gider.")),
        sw("backspace-to-parent", p, s.backspace_to_parent, |s, v| s.backspace_to_parent = v),
    ));
    // (This PC opens Home, which lists the drives too; on by default since 1.3.1, the switch brings This PC back)
    v.push(card(
        p,
        L::House,
        t!("Bu bilgisayar yerine Ana Sayfayı aç"),
        Some(t!("Kenar çubuğundan, adres çubuğundan ya da bir sürücünün kökünden üst klasöre çıkınca Bu bilgisayar yerine sürücüleri de gösteren Ana Sayfa açılır. Geri düğmesi Bu bilgisayara dönmez.")),
        sw("this-pc-home", p, s.this_pc_opens_home, |s, v| s.this_pc_opens_home = v),
    ));
    // (Total Commander's function keys in the file list, off by default)
    v.push(card(
        p,
        L::Keyboard,
        t!("Total Commander tuşları (F5 kopyala, F6 taşı, F7 yeni klasör, Insert işaretle)"),
        Some(t!("Dosya listesinde F5 ve F6 seçimi diğer panele kopyalar ve taşır (tek panelde bir klasör sorarlar), F7 yeni klasör açar, Insert imleçteki öğeyi işaretleyip bir alta geçer. Yenileme Ctrl+R ile yapılır; paneller arasında Tab ya da komut paletiyle geçilir.")),
        sw("tc-keys", p, s.tc_keys, |s, v| s.tc_keys = v),
    ));
    // (F5, F6 and F8 ask first, as Total Commander does; off by default)
    v.push(card(
        p,
        L::ListChecks,
        t!("Total Commander tuşları önce sorsun (F5, F6, F8)"),
        Some(t!("F5 kopyalamadan, F6 taşımadan ve F8 silmeden önce öğelerin listesini gösteren bir soru açılır; kopyalama ve taşımada hedef klasör düzenlenebilir. Tamam (Enter) yapar, İptal (Esc) yapmaz. Total Commander tuşları açıkken çalışır.")),
        sw("tc-confirm-ops", p, s.tc_confirm_ops, |s, v| s.tc_confirm_ops = v),
    ));
    // (the arrows take the marks off as they move, as without the keys; off by default: the marks stay, as in Total Commander)
    v.push(card(
        p,
        L::ListChecks,
        t!("Total Commander tuşlarında oklar işaretleri kaldırsın"),
        Some(t!("Ctrl basılı değilken oklar, Home/End ve Page Up/Down imleci taşırken tüm işaretleri ve seçimi kaldırır. Ctrl ile imleç işaretlere dokunmadan gider, Shift seçimi genişletir; Insert, Boşluk ve * işaretlemeye devam eder. Total Commander tuşları açıkken çalışır.")),
        sw("tc-arrows-unmark", p, s.tc_arrows_unmark, |s, v| s.tc_arrows_unmark = v),
    ));
    v.push(card(p, L::ArrowUp, t!("Boş alana çift tıklayınca üst klasöre çık"), None, sw("dbl-up", p, s.double_click_up, |s, v| s.double_click_up = v)));
    v.push(card(
        p,
        L::MousePointerClick,
        t!("Ctrl+çift tıklamayla klasörü yeni sekmede aç"),
        Some(t!("Bir klasöre Ctrl ile çift tıklamak onu yeni sekmede açar; dosyalar normal şekilde açılır. Kapalıyken Ctrl+çift tıklama Explorer’daki gibi davranır.")),
        sw("ctrl-dbl-tab", p, s.ctrl_double_new_tab, |s, v| s.ctrl_double_new_tab = v),
    ));
    v.push(card(
        p,
        L::ListChecks,
        t!("Satırın boş yerinden seçim kutusu başlat"),
        Some(t!("Ayrıntılar ve Sütunlar görünümünde. Kapalıyken öğe, satırının neresinden tutulursa tutulsun sürüklenir.")),
        sw("row-box", p, s.row_selection_box, |s, v| s.row_selection_box = v),
    ));
    v.push(card(
        p,
        L::ListChecks,
        t!("Ayrıntılar görünümünde yalnızca ad ve simgeyle seç"),
        Some(t!("Satırın geri kalanı boş alan gibi davranır. Seçim kutusu yalnızca ada veya simgeye değdiğinde öğeyi seçer.")),
        sw("details-name-only", p, s.details_name_only, |s, v| s.details_name_only = v),
    ));
    v.push(card(p, L::FolderUp, t!("Yukarı çıkınca önceki klasörü seç"), None, sw("prev-sel", p, s.select_previous_on_up, |s, v| s.select_previous_on_up = v)));
    v.push(card(
        p,
        L::SquareTerminal,
        t!("Adres çubuğundan komut çalıştır"),
        Some(t!("Adres çubuğuna yazılan metin var olan bir yer değilse program olarak aranır (cmd, powershell, wt…) ve açık klasörde başlatılır; Enter ile onaylanır")),
        sw("addr-cmd", p, s.address_commands, |s, v| s.address_commands = v),
    ));
    v.push(card(
        p,
        L::FolderTree,
        t!("Adres çubuğunda klasörlerin gerçek adları"),
        Some(t!("Yol, Windows'un çevirdiği adlar yerine diskteki adlarla gösterilir (Users, Documents…), programların ve komutların kullandığı gibi")),
        sw("addr-real", p, s.address_real_names, |s, v| s.address_real_names = v),
    ));
    part_at(v.len(), Sub::FilesArchives);
    v.push(card(
        p,
        L::FileArchive,
        t!("Arşivleri klasör gibi aç"),
        Some(t!("ZIP, 7z ve tar dosyalarının içine çift tıklayarak girilir; içindeki dosyalar açılınca geçici bir klasöre çıkarılır")),
        sw("browse-arc", p, s.browse_archives, |s, v| s.browse_archives = v),
    ));
    if s.browse_archives {
        use crate::settings::ArchiveOpen as A;
        v.push(card(
            p,
            L::AppWindow,
            t!("Arşivler nerede açılsın"),
            None,
            dropdown("archives-open-in", p, s.archives_open_in, vec![(A::Here, t!("Aynı sekmede").to_string()), (A::NewTab, t!("Yeni sekmede").to_string()), (A::NewWindow, t!("Yeni pencerede").to_string()), (A::OtherPane, t!("Diğer panelde aç").to_string())], |s, v| {
                s.archives_open_in = v
            }),
        ));
    }
    v.push(card(
        p,
        L::Lock,
        t!("Şifreli arşiv parolalarını oturum boyunca hatırla"),
        Some(t!("Kapalıyken parola bellekte tutulmaz ve her işlemde yeniden sorulur")),
        sw("archive-remember-pw", p, s.archive_remember_passwords, |s, v| s.archive_remember_passwords = v),
    ));
    {
        use crate::settings::QuickCompress as Q;
        let mut options = vec![(Q::Menu, t!("Yalnızca menüyü aç").to_string()), (Q::Zip, "ZIP".into()), (Q::SevenZ, "7z".into()), (Q::TarZst, "tar.zst".into()), (Q::TarGz, "tar.gz".into()), (Q::Tar, "tar".into())];
        if crate::archive_view::winrar().is_some() || s.quick_compress == Q::Rar {
            options.push((Q::Rar, "RAR (WinRAR)".into()));
        }
        v.push(card(
            p,
            L::Archive,
            t!("Sıkıştır'a tıklayınca"),
            Some(t!("Sağ tık menüsünde Sıkıştır'a tıklamak seçilenleri bu biçimde hemen sıkıştırır; diğer seçenekler üzerine gelince açılır")),
            dropdown("quick-compress", p, s.quick_compress, options, |s, v| s.quick_compress = v),
        ));
    }
    {
        use crate::settings::PlainDrag as D;
        part_at(v.len(), Sub::FilesCopy);
        v.push(card(
            p,
            L::Move,
            t!("Sürükleyip bırakınca"),
            Some(t!("Ctrl'siz ve Shift'siz bir sürükleme ne yapsın. Ctrl her zaman kopyalar, Shift her zaman taşır.")),
            dropdown(
                "plain-drag",
                p,
                s.plain_drag,
                vec![
                    (D::Auto, t!("Windows gibi: aynı sürücüde taşı, başka sürücüye kopyala").to_string()),
                    (D::Move, t!("Her zaman taşı").to_string()),
                    (D::Copy, t!("Her zaman kopyala").to_string()),
                ],
                |s, v| s.plain_drag = v,
            ),
        ));
        v.push(card(
            p,
            L::Move,
            t!("Sürüklerken üzerinde bekletilen klasör açılsın"),
            Some(t!("Dosyaları bir klasörün (listede, kenar çubuğunda, ağaçta ya da adres çubuğunda) üzerinde bir an tutunca o klasör açılır; bırakma daha derine yapılabilir")),
            sw("spring-folders", p, s.spring_folders, |s, v| s.spring_folders = v),
        ));
        use crate::settings::QuickExtract as X;
        let options = vec![
            (X::Menu, t!("Yalnızca menüyü aç").to_string()),
            (X::Named, t!("Klasöre çıkar").to_string()),
            (X::Smart, t!("Akıllı çıkar").to_string()),
            (X::Here, t!("Buraya çıkar").to_string()),
        ];
        part_at(v.len(), Sub::FilesArchives);
        v.push(card(
            p,
            L::FolderOutput,
            t!("Çıkar'a tıklayınca"),
            Some(t!("Sağ tık menüsünde Çıkar'a tıklamak arşivi bu şekilde hemen çıkarır; diğer seçenekler üzerine gelince açılır")),
            dropdown("quick-extract", p, s.quick_extract, options, |s, v| s.quick_extract = v),
        ));
    }
    v.push(card(
        p,
        L::FolderOutput,
        t!("Çıkardıktan sonra klasörü aç"),
        Some(t!("Bir arşiv yeni bir klasöre çıkarılınca o klasör yeni sekmede açılır")),
        sw("open-extracted", p, s.open_after_extract, |s, v| s.open_after_extract = v),
    ));
    use crate::settings::ExtractTaken as T;
    v.push(card(
        p,
        L::CopyPlus,
        t!("Çıkarılan dosyanın adı zaten varsa"),
        Some(t!("Sor, kopyalamadaki gibi sorar; diğerleri sormadan bütün dosyalar için geçerlidir")),
        dropdown(
            "extract-taken",
            p,
            s.extract_taken,
            vec![
                (T::Ask, t!("Sor").to_string()),
                (T::Replace, t!("Değiştir").to_string()),
                (T::Skip, t!("Atla").to_string()),
                (T::KeepBoth, t!("İkisini de tut").to_string()),
            ],
            |s, v| s.extract_taken = v,
        ),
    ));
    part_at(v.len(), Sub::FileSearch);
    v.push(card(
        p,
        L::Search,
        t!("Aramada Windows dizinini kullan"),
        Some(t!("Dizinlenmiş klasörlerde dosya içerikleri de aranır ve kind:picture, size:>10MB gibi filtreler çalışır")),
        sw("search-index", p, s.search_index, |s, v| s.search_index = v),
    ));
    // while a drive's first build runs, keep the status line moving: the entries counted so far
    // change every second or two, and a share can take minutes (issue 736's progress display)
    if cx.global::<Settings>().name_index && !collecting() && rf_win::indexer::status().iter().any(|(_, st, ..)| *st == rf_win::indexer::State::Building) {
        static POLLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !POLLING.swap(true, std::sync::atomic::Ordering::Relaxed) {
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                    let building = cx.update(|cx| {
                        let building = rf_win::indexer::status().iter().any(|(_, st, ..)| *st == rf_win::indexer::State::Building);
                        if building {
                            cx.refresh_windows();
                        }
                        building
                    });
                    if !building {
                        break;
                    }
                }
                POLLING.store(false, std::sync::atomic::Ordering::Relaxed);
            })
            .detach();
        }
    }
    v.push(card(
        p,
        L::Zap,
        t!("Hızlı arama dizini"),
        Some(&name_index_status()),
        sw("name-index", p, s.name_index, |s, v| s.name_index = v),
    ));
    if s.name_index {
        v.push(card(
            p,
            L::HardDrive,
            t!("Sabit diskleri de dizinle"),
            Some(t!("Dönen diskler (HDD) varsayılan olarak dizine alınmaz: taranmaları dakikalar sürer ve duyulur. Açılırsa tarama bilgisayar boştayken yapılır.")),
            sw("index-hard-drives", p, s.index_hard_drives, |s, v| s.index_hard_drives = v),
        ));
        v.push(index_drives_card(p, s, cx));
        v.push(index_exclusions(p, s));
    }
    part_at(v.len(), Sub::GeneralLanguage);
    v.push(card(
        p,
        L::HardDrive,
        t!("Boyut biçimi"),
        None,
        dropdown(
            "size-fmt",
            p,
            (s.decimal_sizes, s.binary_prefixes && !s.decimal_sizes),
            vec![
                ((false, false), t!("İkili (1 KB = 1024 bayt)").into()),
                ((false, true), t!("İkili, IEC adlarıyla (1 KiB = 1024 bayt)").into()),
                ((true, false), t!("Ondalık (1 KB = 1000 bayt)").into()),
            ],
            |s, (decimal, iec)| {
                s.decimal_sizes = decimal;
                s.binary_prefixes = iec;
            },
        ),
    ));
    let pp = *p;
    part_at(v.len(), Sub::FilesSizes);
    v.push(expander(
        "folder-sizes",
        p,
        L::FolderSearch,
        t!("Klasör boyutlarını hesapla"),
        Some(t!("Boyut sütununda klasörlerin toplam boyutu gösterilir")),
        Some(sw("calc-sizes", p, s.calculate_folder_sizes, |s, v| s.calculate_folder_sizes = v)),
        move || {
            vec![
                h_flex()
                    .mx_4()
                    .my_2()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(hsla_alpha(0xFCE100, 0.12))
                    .child(Icon::new(L::CircleAlert).size(icon::SM).text_color(rgb(0xFCE100)))
                    // (wrapped: a longer language ran out of the box, issue 283)
                    .child(div().flex_1().min_w_0().whitespace_normal().text_xs().text_color(pp.text).child(t!("Büyük klasörlerde disk ve işlemci yükü artabilir; hesap arka planda yapılır, arayüz donmaz.")))
                    .into_any_element(),
            ]
        },
        cx,
    ));

    v.push(card(
        p,
        L::Network,
        t!("Ağ sürücülerinde de hesapla"),
        Some(t!("Kapalıyken klasör boyutları yalnızca bu bilgisayarın sürücülerinde hesaplanır; ağ paylaşımları yorulmaz")),
        sw("calc-sizes-net", p, s.folder_sizes_on_network, |s, v| s.folder_sizes_on_network = v),
    ));
    v.push(card(
        p,
        L::HardDrive,
        t!("Klasörlerde disk üzerindeki boyutu göster"),
        Some(t!("Boyut sütunu klasörler için dosya boyutlarının toplamı yerine kümelere yuvarlanmış boyutu gösterir; sıralama da buna göre yapılır")),
        sw("folder-on-disk", p, s.folder_size_on_disk, |s, v| s.folder_size_on_disk = v),
    ));
    v.push(card(
        p,
        L::Search,
        t!("Klasör boyutlarını Everything'den al"),
        Some(t!("Everything açıksa ve klasör boyutlarını dizinliyorsa (Seçenekler › Dizinler › Klasör boyutunu dizinle), klasör boyutları diski taramadan onun dizininden gelir. Everything'in bilmediği klasörler yalnızca «Klasör boyutlarını hesapla» açıkken ya da elle istendiğinde ölçülür.")),
        sw("sizes-everything", p, s.folder_sizes_everything, |s, v| s.folder_sizes_everything = v),
    ));
    // issue 1378
    v.push(card(
        p,
        L::Copy,
        t!("En küçük kopya dosya"),
        Some(t!("Disk kullanımının Kopyalar sekmesi bundan küçük dosyaları karşılaştırmaz")),
        dropdown(
            "dupes-min",
            p,
            s.duplicates_min_mb,
            std::iter::once((0, t!("Her boyut").to_string())).chain([1u32, 10, 100, 1024].into_iter().map(|m| (m, rf_core::format::size(m as u64 * 1024 * 1024)))).collect(),
            |s, v| s.duplicates_min_mb = v,
        ),
    ));

    // Files' folder aliases: "@name" in the address box
    part_at(v.len(), Sub::AppearanceSidebar);
    v.push(section(p, t!("Sürücüler")));
    v.push(hidden_drives_card(p, s));
    if !s.hidden_places.is_empty() {
        v.push(hidden_places_card(p, s));
    }
    part_at(v.len(), Sub::Aliases);
    v.push(section(p, t!("Klasör takma adları")));
    let aliases: Vec<(String, std::path::PathBuf)> = s.folder_aliases.iter().map(|(n, p)| (n.clone(), p.clone())).collect();
    let count = aliases.len();
    v.push(expander(
        "aliases",
        p,
        L::AtSign,
        t!("Takma adlar"),
        Some(t!("Adres çubuğuna @ad yazarak klasöre gidin. Eklemek için bir klasöre Shift basılıyken sağ tıklayıp \"Takma ad ver…\" seçin (ya da Ayarlar › Genel › Sağ tık menüsünde her zaman tüm komutlar).")),
        Some(div().text_sm().text_color(p.text_secondary).child(count.to_string()).into_any_element()),
        move || {
            if aliases.is_empty() {
                return vec![sub(&pp, t!("Henüz takma ad yok"), None, div().into_any_element())];
            }
            aliases
                .into_iter()
                .enumerate()
                .map(|(i, (name, path))| {
                    let key = name.clone();
                    sub(
                        &pp,
                        &format!("@{name}"),
                        Some(&path.to_string_lossy()),
                        button(("alias-rm", i), &pp, t!("Kaldır"), move |_, cx| {
                            let key = key.clone();
                            settings::update(cx, move |s| {
                                s.folder_aliases.remove(&key);
                            });
                        }),
                    )
                })
                .collect()
        },
        cx,
    ));
    v
}

/// The shortcut editor's grid: every command with its keys.
/// `capturing`: the command waiting for new keys. `user_keys`: the user's own keys of a command, in GPUI syntax.
fn shortcut_grid(p: &Palette, entries: Vec<(&'static str, &'static str, String)>, capturing: Option<&str>, user_keys: &dyn Fn(&str) -> Option<String>) -> Div {
    let conflicts = crate::keymap_editor::conflicts(&entries, user_keys);
    let mut grid = div().px_4().py_3().flex().flex_wrap().gap_x_6().gap_y_0p5();
    for (i, (label, keys, action)) in entries.into_iter().enumerate() {
        let custom = user_keys(&action);
        // another command has the same keys: both are marked, hovering says which
        let clash = conflicts.get(&action).map(|other| format!("{} {}", t!("Aynı kısayol:"), crate::i18n::t(other)));
        let waiting = capturing == Some(action.as_str());
        let shown: SharedString = if waiting {
            t!("Tuşlara basın…").into()
        } else if let Some(k) = &custom {
            crate::keymap_editor::pretty(k).into()
        } else if keys.is_empty() {
            "—".into()
        } else {
            keys.into()
        };
        // the search finds the command by its name and by its keys (issue 2186: these rows are not made by the card
        // builders, so nothing else put them in the index)
        let named = crate::i18n::t(label);
        let named_keys = custom.as_deref().map(crate::keymap_editor::pretty).unwrap_or_else(|| keys.to_string());
        note_setting(named, (!named_keys.is_empty()).then_some(named_keys.as_str()));
        let act = action.clone();
        let reset_act = action.clone();
        let row = h_flex()
                .id(("kb", i))
                .w(px(380.))
                .h(px(32.))
                .px_2()
                .rounded(theme::RADIUS_SM)
                .justify_between()
                .items_center()
                .text_sm()
                .cursor_pointer()
                .hover(|s| s.bg(p.pressed))
                .when(waiting, |d| d.bg(p.selection))
                .on_click(move |_, window, cx| {
                    crate::keymap_editor::start(act.clone(), cx);
                    window.refresh();
                })
                .child(named)
                .child(
                    h_flex()
                        .id(("kb-keys", i))
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.border)
                                .text_xs()
                                .text_color(if clash.is_some() && !waiting {
                                    p.danger
                                } else if waiting || custom.is_some() {
                                    p.accent
                                } else {
                                    p.text_secondary
                                })
                                .when(clash.is_some() && !waiting, |d| d.border_color(p.danger))
                                .child(shown),
                        )
                        .when_some(clash.filter(|_| !waiting), |d, tip| {
                            d.tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
                        })
                        .when(custom.is_some() && !waiting, |d| {
                            d.child(
                                div()
                                    .id(("kb-reset", i))
                                    .px_1()
                                    .rounded(theme::RADIUS_SM)
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .hover(|s| s.bg(p.pressed))
                                    .child("↺")
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        crate::keymap_editor::reset(&reset_act, cx);
                                        window.refresh();
                                    }),
                            )
                        }),
                );
        grid = grid.child(found_mark(named, p, row));
    }
    grid
}

fn actions(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let capturing = crate::keymap_editor::capturing(cx);
    let entries = crate::command_palette::shortcut_entries();
    let grid = shortcut_grid(p, entries, capturing.as_deref(), &|a| crate::keymap_editor::custom_keys(a, cx));
    vec![
        card(
            p,
            L::Clock,
            t!("Komut paletinde geçmiş klasörleri göster"),
            Some(t!("Yazdıkça daha önce gidilen klasörler komutlarla birlikte listelenir. Ctrl+P her zaman yalnızca geçmiş klasörlerde arar.")),
            sw("palette-folders", p, s.palette_folder_history, |s, v| s.palette_folder_history = v),
        ),
        shell(p)
            .child(card_body(
                p,
                L::Keyboard,
                t!("Klavye kısayolları").into(),
                Some(t!("Değiştirmek için bir komuta tıklayıp yeni tuşlara basın (Esc: vazgeç, Delete: kısayolu kaldırır). ↺ varsayılana döndürür.").into()),
                None,
            ))
            .child(div().h(px(1.)).bg(p.divider))
            .child(grid)
            .into_any_element(),
    ]
}

fn tags(p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    let defs = cx.global::<crate::tags::Tags>().0.defs.clone();
    let mut list = v_flex().py_1();
    for d in defs {
        let (id, name, color) = (d.id, d.name.clone(), d.color);
        let rename_name = name.clone();
        list = list.child(
            h_flex()
                .min_h(px(48.))
                .pl(px(56.))
                .pr_4()
                .gap_3()
                .items_center()
                .child(
                    div()
                        .id(("tag-color", id as usize))
                        .size(px(18.))
                        .rounded_full()
                        .bg(rgb(color))
                        .cursor_pointer()
                        .on_click(move |ev: &ClickEvent, window, cx| {
                            let items = TAG_COLORS
                                .iter()
                                .map(|(n, c)| {
                                    let c = *c;
                                    Item::action(crate::i18n::t(n), MenuIcon::Dot(rgb(c).into()), move |_, cx| crate::tags::update(cx, |t| t.recolor(id, c)))
                                        .checked(c == color)
                                })
                                .collect();
                            fluent_menu::show(Menu { quick: Vec::new(), items }, ev.position(), window, cx);
                        }),
                )
                .child(div().flex_1().text_sm().child(crate::i18n::td(&name)))
                .child(button(("tag-edit", id as usize), p, t!("Yeniden adlandır"), move |window, cx| {
                    // the box starts from the name the list shows: a tag the app came with is kept under its Turkish name and shown
                    // in the interface's language, and the box began with the Turkish one (issue 320)
                    tag_name_dialog(Some((id, crate::i18n::td(&rename_name))), window, cx)
                }))
                .child(button(("tag-del", id as usize), p, t!("Sil"), move |window, cx| {
                    crate::prompt::show(
                        t!("Etiket silinsin mi?"),
                        Some(t!("Etiket tüm öğelerden kaldırılır. Dosyalar silinmez.").to_string()),
                        None,
                        vec![
                            crate::prompt::Button::new(t!("Sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                                crate::tags::update(cx, |t| t.remove(id));
                                Ok(())
                            }),
                            crate::prompt::Button::cancel(),
                        ],
                        window,
                        cx,
                    )
                })),
        );
    }
    vec![
        shell(p)
            .child(card_body(
                p,
                L::Tag,
                t!("Etiketler").into(),
                Some(t!("Renkli etiketlerle dosyaları klasörlerden bağımsız gruplayın. Renge tıklayarak değiştirin.").into()),
                Some(button("tag-new", p, t!("Yeni etiket"), |window, cx| tag_name_dialog(None, window, cx))),
            ))
            .child(div().h(px(1.)).bg(p.divider))
            .child(list)
            .into_any_element(),
    ]
}

const TAG_COLORS: [(&str, u32); 8] = [
    ("Kırmızı", 0xFF453A),
    ("Turuncu", 0xFF9F0A),
    ("Sarı", 0xFFD60A),
    ("Yeşil", 0x30D158),
    ("Turkuaz", 0x40C8E0),
    ("Mavi", 0x0A84FF),
    ("Mor", 0xBF5AF2),
    ("Gri", 0x8E8E93),
];

fn tag_name_dialog(existing: Option<(u32, String)>, window: &mut Window, cx: &mut App) {
    let title = if existing.is_some() { t!("Etiketi yeniden adlandır") } else { t!("Yeni etiket") };
    let initial = existing.as_ref().map(|e| e.1.clone()).unwrap_or_default();
    crate::prompt::show(
        title,
        None,
        Some((initial, t!("Etiket adı").to_string())),
        vec![
            crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |value, _, cx| {
                let name = value.unwrap_or_default().trim().to_string();
                if name.is_empty() {
                    return Err(t!("Bir ad yazın").to_string());
                }
                match &existing {
                    // (left as it was: the tag keeps the name it has, which every language shows in its own word)
                    Some((_, shown)) if *shown == name => {}
                    Some((id, _)) => crate::tags::update(cx, |t| t.rename(*id, &name)),
                    None => crate::tags::update(cx, |t| {
                        t.add(&name, TAG_COLORS[t.defs.len() % TAG_COLORS.len()].1);
                    }),
                }
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

fn dev(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    // The editors that are installed (`rf_win::editors`): each is a button that chooses it, and "automatic" is the first of them.
    // The look for them asks the disk and the registry, so it runs on another thread and the page is drawn again when the list
    // is another one; while the page is open it is repeated now and then (an editor installed meanwhile shows up).
    static LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let (editors, fresh) = rf_win::editors::peek();
    if !fresh && !LOOKING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        cx.spawn(async move |cx| {
            let changed = cx.background_executor().spawn(async { rf_win::editors::refresh() }).await;
            LOOKING.store(false, std::sync::atomic::Ordering::Relaxed);
            if changed {
                let _ = cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }
    let ide_label = if s.ide_path.is_empty() {
        match editors.first() {
            Some(editor) => format!("{}: {}", t!("Otomatik"), editor.name),
            None => t!("VS Code (otomatik)").to_string(),
        }
    } else {
        match rf_win::editors::name_of(&editors, std::path::Path::new(&s.ide_path)) {
            // (one of the installed editors: its name says it; its path beside it broke over three lines)
            Some(name) => name.to_string(),
            None => s.ide_path.clone(),
        }
    };
    let choices = editors.iter().enumerate().map(|(i, editor)| {
        let exe = editor.exe.display().to_string();
        button(("ide-editor", i), p, editor.name, move |_, cx| {
            let exe = exe.clone();
            settings::update(cx, move |s| s.ide_path = exe)
        })
    });
    vec![
        card(
            p,
            L::Code,
            t!("Durum çubuğunda \"Düzenleyicide aç\" düğmesi"),
            None,
            dropdown(
                "ide-btn",
                p,
                s.ide_button,
                vec![
                    (IdePref::GitRepos, t!("Git depolarında göster").into()),
                    (IdePref::Always, t!("Her zaman göster").into()),
                    (IdePref::Never, t!("Gösterme").into()),
                ],
                |s, v| s.ide_button = v,
            ),
        ),
        card(
            p,
            L::SquareTerminal,
            t!("Düzenleyici"),
            Some(&ide_label),
            h_flex()
                .gap_2()
                .flex_wrap()
                .justify_end()
                .children(choices)
                .child(button("ide-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Düzenleyici seç"), PickTarget::Ide)))
                .child(button("ide-reset", p, t!("Otomatik"), |_, cx| settings::update(cx, |s| s.ide_path.clear())))
                .into_any_element(),
        ),
        terminal_card(p, s, cx),
        text_editor_card(p, s, &editors, cx),
        card(
            p,
            L::GitCompare,
            t!("Git durumunu göster"),
            Some(t!("Depoların içinde dosyaların Git durumu, adın yanındaki işaret ve commit sütunları; kapalıyken liste için Git hiç çalıştırılmaz")),
            sw("git-integration", p, s.git_integration, |s, v| s.git_integration = v),
        ),
        git_card(p, s, cx),
    ]
}

/// The program every Git command runs: `git` from the PATH, or any one through "Browse" (another Git, `wslgit.exe`), with the version
/// it answers with. It is asked on another thread, and again now and then while the page is open, as the editors above are.
fn git_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    static LOOKING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn looking() -> std::sync::MutexGuard<'static, Vec<String>> {
        LOOKING.lock().unwrap_or_else(|e| e.into_inner())
    }
    let (version, fresh) = rf_win::git_program::peek(&s.git_path);
    if !fresh && !looking().contains(&s.git_path) {
        looking().push(s.git_path.clone());
        let program = s.git_path.clone();
        cx.spawn(async move |cx| {
            let asked = program.clone();
            let changed = cx.background_executor().spawn(async move { rf_win::git_program::refresh(&asked) }).await;
            looking().retain(|l| *l != program);
            if changed {
                let _ = cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }
    let found = match version {
        Some(Some(version)) => format!("Git {version}"),
        Some(None) => t!("Git bulunamadı").to_string(),
        None => t!("Denetleniyor…").to_string(),
    };
    let label = if s.git_path.is_empty() { format!("{}: {found}", t!("Otomatik")) } else { format!("{found} · {}", s.git_path) };
    card(
        p,
        L::GitBranch,
        "Git",
        Some(&label),
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_end()
            .child(button("git-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Git programı seç"), PickTarget::Git)))
            .child(button("git-reset", p, t!("Otomatik"), |_, cx| settings::update(cx, |s| s.git_path.clear())))
            .into_any_element(),
    )
}

/// What "automatic" is in the text editor card: Notepad on Windows.
#[cfg(not(target_os = "linux"))]
fn automatic_text_editor(_cx: &mut App) -> String {
    t!("Otomatik: Not Defteri").to_string()
}

/// What "automatic" is in the text editor card on Linux: the desktop's program for plain text (`openwith::text_editor_name`),
/// looked for once on another thread; the page is drawn again when it is known.
#[cfg(target_os = "linux")]
fn automatic_text_editor(cx: &mut App) -> String {
    static NAME: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);
    static LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let known = NAME.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if known.is_none() && !LOOKING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        cx.spawn(async move |cx| {
            let name = cx.background_executor().spawn(async { rf_win::openwith::text_editor_name() }).await;
            *NAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
            let _ = cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }
    match known.flatten() {
        Some(name) => format!("{}: {name}", t!("Otomatik")),
        None => t!("Otomatik").to_string(),
    }
}

/// The text editors a file can be edited in with F4 (or the toolbar's "Edit"): Notepad, the usual ones that are installed, the code
/// editors found for "Open in editor", or any program through "Browse".
fn text_editor_card(p: &Palette, s: &Settings, code_editors: &[rf_win::editors::Editor], cx: &mut App) -> AnyElement {
    // (looked for once: a few files in the programs folders)
    static FOUND: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();
    let found = FOUND.get_or_init(|| {
        let roots: Vec<std::path::PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(std::path::PathBuf::from).collect();
        let mut out = Vec::new();
        for (name, rel) in [("Notepad++", r"Notepad++\notepad++.exe"), ("Sublime Text", r"Sublime Text\sublime_text.exe"), ("Sublime Text 3", r"Sublime Text 3\sublime_text.exe")] {
            if let Some(exe) = roots.iter().map(|r| r.join(rel)).find(|p| p.is_file()) {
                out.push((name, exe.display().to_string()));
            }
        }
        out
    });
    // (Linux has no Notepad: "automatic" is the desktop's program for plain text, see `automatic_text_editor`)
    let mut choices: Vec<(String, String)> =
        if cfg!(target_os = "linux") { Vec::new() } else { vec![("Notepad".to_string(), "notepad.exe".to_string())] };
    choices.extend(found.iter().map(|(n, e)| (n.to_string(), e.clone())));
    choices.extend(code_editors.iter().map(|e| (e.name.to_string(), e.exe.display().to_string())));
    // (Linux: a "notepad.exe" picked from the old Notepad button is no choice there, see `workspace::edit_in_text_editor`)
    let notepad_on_linux = cfg!(target_os = "linux") && s.text_editor_path.eq_ignore_ascii_case("notepad.exe");
    let label = if s.text_editor_path.is_empty() || notepad_on_linux {
        automatic_text_editor(cx)
    } else {
        choices.iter().find(|(_, e)| e.eq_ignore_ascii_case(&s.text_editor_path)).map_or_else(|| s.text_editor_path.clone(), |(n, _)| n.clone())
    };
    let buttons = choices.into_iter().enumerate().map(|(i, (name, exe))| {
        button(("text-editor-pick", i), p, name, move |_, cx| {
            let exe = exe.clone();
            settings::update(cx, move |s| s.text_editor_path = exe)
        })
    });
    card(
        p,
        L::FilePen,
        t!("Metin düzenleyici (F4)"),
        Some(&label),
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_end()
            .children(buttons)
            .child(button("text-editor-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Metin düzenleyici seç"), PickTarget::TextEditor)))
            .child(button("text-editor-reset", p, t!("Otomatik"), |_, cx| settings::update(cx, |s| s.text_editor_path.clear())))
            .into_any_element(),
    )
}

/// "Open in Terminal" starts this program (issue 224): the usual ones as buttons, any other one through "Browse". Windows Terminal's
/// button opens a menu of its profiles, each with its own picture as Windows Terminal's new-tab menu shows it, "Default profile", and
/// "Custom…" for arguments written by hand.
fn terminal_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    const KNOWN: &[(&str, &str)] = &[("pwsh.exe", "PowerShell 7"), ("powershell.exe", "Windows PowerShell"), ("cmd.exe", "cmd")];
    let wt = rf_win::shell::is_windows_terminal(&s.terminal_path);
    let inalterm = rf_win::shell::is_inalterm(&s.terminal_path);
    let has_inalterm = crate::addons::installed(crate::ctx_menu::INALTERM).is_some();
    let profiles = wt_profiles(cx);
    let label = if s.terminal_path.is_empty() {
        t!("Otomatik: Windows Terminal, yoksa PowerShell").to_string()
    } else if inalterm {
        "inalterm".to_string()
    } else if wt && !s.terminal_arguments.is_empty() {
        format!("Windows Terminal · {}", s.terminal_arguments)
    } else if wt {
        let profile = &s.terminal_profile;
        let name = profiles.iter().find(|p| p.id.eq_ignore_ascii_case(profile)).map(|p| p.name.clone());
        // (a GUID is no name to show: while the list is read, or for a profile that has gone, the terminal alone)
        match name.or_else(|| (!profile.is_empty() && !profile.starts_with('{')).then(|| profile.clone())) {
            Some(name) => format!("Windows Terminal · {name}"),
            None => "Windows Terminal".to_string(),
        }
    } else {
        KNOWN.iter().find(|(exe, _)| exe.eq_ignore_ascii_case(&s.terminal_path)).map_or_else(|| s.terminal_path.clone(), |(_, name)| name.to_string())
    };
    let choices = KNOWN.iter().enumerate().map(|(i, (exe, name))| {
        let exe = exe.to_string();
        button(("terminal-pick", i), p, *name, move |_, cx| {
            let exe = exe.clone();
            settings::update(cx, move |s| s.choose_terminal(exe))
        })
    });
    let chosen = wt.then(|| WtChoice::of(s));
    card(
        p,
        L::SquareTerminal,
        t!("Terminal"),
        Some(&label),
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_end()
            .child(menu_button("terminal-wt", p, "Windows Terminal", move |cx| wt_profile_menu(chosen.as_ref(), cx)))
            .when(has_inalterm, |el| {
                el.child(button("terminal-inalterm", p, "inalterm", |_, cx| {
                    settings::update(cx, |s| s.choose_terminal(crate::ctx_menu::INALTERM.to_string()))
                }))
            })
            .children(choices)
            .child(button("terminal-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Terminal seç"), PickTarget::Terminal)))
            .child(button("terminal-reset", p, t!("Otomatik"), |_, cx| {
                settings::update(cx, |s| s.choose_terminal(String::new()))
            }))
            .into_any_element(),
    )
}

/// Windows Terminal's profiles as last read ([`rf_win::wt_profiles`]), and when. They are read on another thread when the page is
/// drawn, and again when it is drawn a minute later (a profile added in Windows Terminal meanwhile).
#[derive(Default)]
struct WtProfiles {
    list: std::rc::Rc<Vec<rf_win::wt_profiles::Profile>>,
    read: Option<std::time::Instant>,
    reading: bool,
}
impl Global for WtProfiles {}

/// The side of a profile's picture: the menu draws it at 16 px, so 32 is sharp up to 200 % scaling.
const WT_ICON_PX: u32 = 32;

fn wt_profiles(cx: &mut App) -> std::rc::Rc<Vec<rf_win::wt_profiles::Profile>> {
    let state = cx.default_global::<WtProfiles>();
    let stale = state.read.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(60));
    if stale && !state.reading {
        state.reading = true;
        cx.spawn(async move |cx| {
            let list = cx.background_executor().spawn(async move { rf_win::wt_profiles::profiles(WT_ICON_PX) }).await;
            let _ = cx.update(|cx| {
                let state = cx.default_global::<WtProfiles>();
                let changed = state.read.is_none() || state.list.iter().map(|p| (&p.id, &p.name)).ne(list.iter().map(|p| (&p.id, &p.name)));
                *state = WtProfiles { list: std::rc::Rc::new(list), read: Some(std::time::Instant::now()), reading: false };
                if changed {
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    }
    cx.default_global::<WtProfiles>().list.clone()
}

/// What Windows Terminal is started with: a profile (empty for the default one), or arguments written by hand.
#[derive(Debug, PartialEq)]
enum WtChoice {
    Profile(String),
    Custom(String),
}

impl WtChoice {
    fn of(s: &Settings) -> Self {
        if s.terminal_arguments.is_empty() { Self::Profile(s.terminal_profile.clone()) } else { Self::Custom(s.terminal_arguments.clone()) }
    }

    /// What "Custom…" starts from: the arguments as written, or the ones that do what the profile chosen does. The profile by its name
    /// where the name finds it, as a GUID says nothing to who reads it.
    fn text(&self, profiles: &[rf_win::wt_profiles::Profile]) -> String {
        match self {
            Self::Custom(text) => text.clone(),
            Self::Profile(id) => {
                let named = profiles.iter().find(|p| p.id.eq_ignore_ascii_case(id)).filter(|p| p.unique_name).map(|p| p.name.as_str());
                rf_win::shell::wt_arguments_for(named.unwrap_or(id))
            }
        }
    }
}

/// The grey example in the empty box of "Custom…" (a profile that needs nothing installed).
const WT_ARGUMENTS_EXAMPLE: &str = r#"-d {folder} ; split-pane -p "Command Prompt" -d {folder}"#;

/// What "Custom…" saves for the text typed; empty is the default profile.
fn wt_arguments_answer(text: &str) -> Result<String, String> {
    let text = text.trim();
    if rf_win::shell::wt_folder_misplaced(&settings::argument_list(text)) {
        return Err(t!("{folder} yalnızca çalıştırılacak programdan önce, -d ya da --startingDirectory değeri olarak kullanılabilir. O program klasör için . kullanabilir.").to_string());
    }
    Ok(text.to_string())
}

fn wt_arguments_dialog(initial: String, window: &mut Window, cx: &mut App) {
    crate::prompt::show(
        t!("Windows Terminal bağımsız değişkenleri"),
        Some(t!("{folder}, açılacak klasördür. Sekmeleri ve bölmeleri \";\" ile ayırın. Boş bırakırsanız varsayılan profil kullanılır.").to_string()),
        Some((initial, WT_ARGUMENTS_EXAMPLE.to_string())),
        vec![
            crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, |text, _, cx| {
                let args = wt_arguments_answer(&text.unwrap_or_default())?;
                settings::update(cx, move |s| {
                    s.choose_terminal("wt.exe".to_string());
                    s.terminal_arguments = args;
                });
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// The menu of Windows Terminal's button: its default profile, then every profile with its picture, then "Custom…". `chosen`: what is
/// chosen now, when Windows Terminal is the terminal; it is checked as menus check their chosen row (the tick in the picture's place,
/// or before it in the liquid look).
fn wt_profile_menu(chosen: Option<&WtChoice>, cx: &mut App) -> Vec<Item> {
    let pick = |id: String| {
        move |_: &mut Window, cx: &mut App| {
            let id = id.clone();
            settings::update(cx, move |s| {
                s.choose_terminal("wt.exe".to_string());
                s.terminal_profile = id;
            })
        }
    };
    let mut items = vec![Item::action(t!("Varsayılan profil"), MenuIcon::Lucide(L::SquareTerminal), pick(String::new())).checked(matches!(chosen, Some(WtChoice::Profile(id)) if id.is_empty()))];
    let profiles = wt_profiles(cx);
    if !profiles.is_empty() {
        items.push(Item::Separator);
    }
    for profile in profiles.iter() {
        let icon = match &profile.icon {
            Some(b) => {
                let icon = rf_win::ctxmenu::ShellIcon { width: b.width, height: b.height, bgra: b.data.clone(), monochrome: false };
                fluent_menu::shell_icon(&icon, cx).map(MenuIcon::Image).unwrap_or(MenuIcon::Lucide(L::SquareTerminal))
            }
            None => MenuIcon::Lucide(L::SquareTerminal),
        };
        let on = matches!(chosen, Some(WtChoice::Profile(id)) if id.eq_ignore_ascii_case(&profile.id));
        items.push(Item::action(profile.name.clone(), icon, pick(profile.id.clone())).checked(on));
    }
    items.push(Item::Separator);
    let initial = chosen.unwrap_or(&WtChoice::Profile(String::new())).text(&profiles);
    items.push(
        Item::action(t!("Özel…"), MenuIcon::Lucide(L::SlidersHorizontal), move |window, cx| wt_arguments_dialog(initial.clone(), window, cx))
            .checked(matches!(chosen, Some(WtChoice::Custom(_)))),
    );
    items
}

/// A button with a chevron that opens a menu right under it (the menu's items are made when it is clicked).
fn menu_button(id: &'static str, p: &Palette, label: impl Into<SharedString>, items: impl Fn(&mut App) -> Vec<Item> + 'static) -> AnyElement {
    let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
    let seen = bounds.clone();
    div()
        .id(id)
        .relative()
        .h(px(32.))
        .pl_4()
        .pr_3()
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme::RADIUS_SM)
        .bg(p.hover)
        .border_1()
        .border_color(p.border)
        .text_sm()
        .cursor_pointer()
        // Tab reaches the button, Enter / Space opens the menu
        .tab_index(0)
        .hover(|s| s.bg(p.pressed))
        .active(|s| s.opacity(0.8))
        .child(label.into())
        .child(Icon::new(L::ChevronDown).size(icon::SM).text_color(p.text_secondary))
        .child(canvas(move |b, _, _| seen.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .on_click(move |_, window, cx| {
            let b = bounds.get();
            let items = items(cx);
            // wide enough for the longest name (estimated, as the select box does: the menu is placed before it is drawn), with the
            // picture (or tick) before it and, in the liquid look, the tick column
            let longest = items.iter().map(|i| if let Item::Action { label, .. } = i { label.chars().count() } else { 0 }).max().unwrap_or(0) as f32;
            let width = (longest * 7.6 + 110.).min(560.);
            fluent_menu::show_wide(Menu { quick: Vec::new(), items }, point(b.left(), b.bottom() + px(4.)), width, window, cx);
        })
        .into_any_element()
}

/// DirectLook ayarı anahtarı (ayrı dosya `directlook.toml`; değişince DirectLook'a haber verilir).
fn lsw(id: &'static str, p: &Palette, on: bool, set: fn(&mut LookSettings, bool)) -> AnyElement {
    switch(id, p, on, move |_, cx| look_update(cx, |s| set(s, !on)))
}

fn look_update(cx: &mut App, f: impl FnOnce(&mut LookSettings)) {
    crate::look::config::update(cx, f);
    crate::look::ipc::send(crate::look::ipc::Msg::Reload, false);
}

fn ldropdown<T: Copy + PartialEq + 'static>(id: &'static str, p: &Palette, current: T, options: Vec<(T, String)>, set: fn(&mut LookSettings, T)) -> AnyElement {
    let label = options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_default();
    select_box(id, p, label, move |_| {
        options.iter().map(|(v, l)| {
            let v = *v;
            Choice::new(l.clone(), v == current, move |_, cx| look_update(cx, |s| set(s, v)))
        }).collect()
    })
}

/// DirectLook (Hızlı Bakış, ayrı program) ayarları.
fn look(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    use crate::settings::{LookBackdrop, LookImageTheme};
    // DirectLook da yazabilir: sayfa her açılışta dosyadan okunur
    let l = LookSettings::load();
    let enabled = s.directlook_enabled;
    let mut v = vec![card(
        p,
        L::Eye,
        t!("DirectLook'u kullan"),
        Some(t!("Boşluk ile önizleme. Ayrı bir program olarak çalışır: rustyfiles'ı yavaşlatmaz, biri kapanınca öteki etkilenmez.")),
        switch("dl-enabled", p, enabled, move |_, cx| {
            settings::update(cx, |s| s.directlook_enabled = !enabled);
            if enabled {
                crate::look::ipc::send(crate::look::ipc::Msg::Quit, false);
            } else {
                crate::look::ipc::send(crate::look::ipc::Msg::Wake, true);
            }
        }),
    )];
    // QuickLook instead (asked on Discord): shown with DirectLook off too, as that is how it is meant to be used
    let ql = s.space_quicklook;
    v.push(card(
        p,
        L::ScanEye,
        t!("Boşluk QuickLook'u açsın"),
        Some(if !s.quicklook_path.is_empty() || crate::quicklook::installed() {
            t!("Dosyalar QuickLook'a gönderilir ve açık önizleme seçimi izler. DirectLook'u yukarıdan kapatabilirsiniz.")
        } else {
            t!("QuickLook kurulu değil: Microsoft Store'dan ya da GitHub'dan (QL-Win/QuickLook) kurulabilir.")
        }),
        switch("space-ql", p, ql, move |_, cx| {
            settings::update(cx, |s| {
                s.space_quicklook = !ql;
                if s.space_quicklook {
                    s.space_seer = false;
                }
            })
        }),
    ));
    let seer = s.space_seer;
    v.push(card(
        p,
        L::ScanEye,
        t!("Space opens Seer"),
        Some(t!("Seer is a separate app available from 1218.io or the Microsoft Store. An open preview follows the selection.")),
        switch("space-seer", p, seer, move |_, cx| {
            settings::update(cx, |s| {
                s.space_seer = !seer;
                if s.space_seer {
                    s.space_quicklook = false;
                }
            })
        }),
    ));
    v.push(card(
        p,
        L::ScanEye,
        t!("QuickLook program yolu"),
        Some(if s.quicklook_path.is_empty() {
            t!("Otomatik algılanır. Taşınabilir sürümü kullanmak için QuickLook.exe dosyasını seçin.")
        } else {
            &s.quicklook_path
        }),
        h_flex()
            .gap_2()
            .child(button("ql-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("QuickLook program yolu"), PickTarget::QuickLook)))
            .when(!s.quicklook_path.is_empty(), |row| {
                row.child(button("ql-auto", p, t!("Otomatik"), |_, cx| settings::update(cx, |s| s.quicklook_path.clear())))
            })
            .into_any_element(),
    ));
    if !enabled {
        return v;
    }
    // Opening a picture with a double click: the system's photo viewer was opening instead, and the arrows of the preview window
    // are how a folder of pictures gets flipped through (asked for)
    let po = s.look_pictures_open;
    v.push(card(
        p,
        L::Image,
        t!("Resimleri DirectLook'ta aç"),
        Some(t!(
            "Bir resme çift tıklamak ya da Enter onu sistemin fotoğraf görüntüleyicisi yerine önizleme penceresinde gösterir; oklarla klasördeki resimler arasında gezilir."
        )),
        switch("dl-pictures-open", p, po, move |_, cx| settings::update(cx, |s| s.look_pictures_open = !po)),
    ));
    v.push(card(
        p,
        L::Monitor,
        t!("Explorer ve masaüstünde de Boşluk ile önizle"),
        Some(t!("DirectLook arka planda çalışır ve Windows başladığında açılır (bildirim alanında simge); rustyfiles kapalıyken de")),
        switch("look-wide", p, l.look_system_wide, {
            let on = l.look_system_wide;
            move |_, cx| {
                look_update(cx, |s| s.look_system_wide = !on);
                if let Some((exe, args)) = crate::look::ipc::start_with_windows_command() {
                    if let Err(e) = rf_win::dialogs::set_start_with_windows_as("DirectLook", &exe, &args, !on) {
                        log::warn!("DirectLook start with Windows: {e}");
                    }
                }
                crate::look::ipc::send(crate::look::ipc::Msg::Wake, true);
            }
        }),
    ));
    if l.look_system_wide && !l.look_ignore_quicklook && crate::look::system::quicklook_running() {
        v.push(card(
            p,
            L::TriangleAlert,
            t!("QuickLook çalışıyor"),
            Some(t!("İki uygulama aynı tuşu dinlemesin diye sistem geneli kısayol başlatılmadı")),
            button("look-force", p, t!("Yine de aç"), |window, cx| {
                look_update(cx, |s| s.look_ignore_quicklook = true);
                window.refresh();
            }),
        ));
    }
    let _ = cx;
    v.extend([
        section(p, t!("Pencere")),
        card(
            p,
            L::Layers,
            t!("Arka plan"),
            None,
            ldropdown(
                "look-backdrop",
                p,
                l.look_backdrop,
                vec![
                    (LookBackdrop::Mica, "Mica".into()),
                    (LookBackdrop::Acrylic, "Acrylic".into()),
                    (LookBackdrop::Tabbed, t!("Mica (sekmeli)").into()),
                    (LookBackdrop::None, t!("Düz renk").into()),
                ],
                |s, v| s.look_backdrop = v,
            ),
        ),
        card(p, L::PictureInPicture, t!("Her zaman üstte"), None, lsw("look-top", p, l.look_topmost, |s, v| s.look_topmost = v)),
        card(p, L::PanelBottom, t!("Görev çubuğunda göster"), None, lsw("look-taskbar", p, l.look_show_in_taskbar, |s, v| s.look_show_in_taskbar = v)),
        card(
            p,
            L::AppWindow,
            t!("Bildirim alanında DirectLook simgesi"),
            Some(t!("rustyfiles arka planda çalışırken gösterilmez: tek simge rustyfiles'ınkidir")),
            lsw("look-tray", p, l.look_tray_icon, |s, v| s.look_tray_icon = v),
        ),
        card(p, L::MousePointerClick, t!("Açılınca pencereyi odakla"), Some(t!("Kapalıyken klavye Explorer'da kalır: oklarla dosyalar arasında gezinilir")), lsw("look-focus", p, l.look_focus_on_open, |s, v| s.look_focus_on_open = v)),
        card(p, L::CircleX, t!("Başka pencereye geçince kapat"), Some(t!("Sabitlenmiş pencereler açık kalır")), lsw("look-lostfocus", p, l.look_close_on_lost_focus, |s, v| s.look_close_on_lost_focus = v)),
        card(p, L::Zap, t!("Geçiş animasyonu"), None, lsw("look-transition", p, l.look_transition, |s, v| s.look_transition = v)),
        card(p, L::RefreshCw, t!("Yeniden yükle düğmesi"), None, lsw("look-reload", p, l.look_show_reload, |s, v| s.look_show_reload = v)),
        card(p, L::FolderSync, t!("Dosya değişince yeniden yükle"), None, lsw("look-autoreload", p, l.look_auto_reload, |s, v| s.look_auto_reload = v)),
    ]);
    part_at(v.len(), Sub::LookContent);
    v.extend([
        section(p, t!("İçerik")),
        card(
            p,
            L::Image,
            t!("Resim zemini"),
            None,
            ldropdown(
                "look-imgtheme",
                p,
                l.look_image_theme,
                vec![(LookImageTheme::Dark, t!("Koyu").into()), (LookImageTheme::Light, t!("Açık").into())],
                |s, v| s.look_image_theme = v,
            ),
        ),
        card(p, L::RotateCw, t!("Videoları döngüde oynat"), None, lsw("look-loop", p, l.look_loop, |s, v| s.look_loop = v)),
        card(p, L::List, t!("Metinde satır numaraları"), Some(t!("Önizlemede Alt+L")), lsw("look-lines", p, l.look_text_line_numbers, |s, v| s.look_text_line_numbers = v)),
        card(p, L::TextAlignJustify, t!("Metinde sözcük kaydırma"), Some(t!("Önizlemede Alt+Z")), lsw("look-wrap", p, l.look_text_wrap, |s, v| s.look_text_wrap = v)),
    ]);
    // text font and size
    let font_label = if l.look_text_font.is_empty() { t!("Varsayılan").to_string() } else { l.look_text_font.clone() };
    let cur_font = l.look_text_font.clone();
    v.push(card(
        p,
        L::Type,
        t!("Metin yazı tipi"),
        None,
        select_box("look-font", p, font_label, move |cx| {
            std::iter::once(String::new())
                .chain(font_choices(cx))
                .map(|f| {
                    let label = if f.is_empty() { t!("Varsayılan").to_string() } else { f.clone() };
                    let sel = f == cur_font;
                    Choice::new(label, sel, move |_, cx| {
                        let f = f.clone();
                        look_update(cx, |s| s.look_text_font = f)
                    })
                })
                .collect()
        }),
    ));
    let cur_size = l.look_text_font_size.round() as u32;
    v.push(card(
        p,
        L::ALargeSmall,
        t!("Metin boyutu"),
        None,
        select_box("look-font-size", p, format!("{cur_size} px"), move |_| {
            [11u32, 12, 13, 14, 15, 16, 18, 20, 24]
                .into_iter()
                .map(|n| Choice::new(format!("{n} px"), n == cur_size, move |_, cx| look_update(cx, |s| s.look_text_font_size = n as f32)))
                .collect()
        }),
    ));
    // which file types DirectLook previews
    part_at(v.len(), Sub::LookTypes);
    v.push(card(
        p,
        L::ListFilter,
        t!("Önizlenecek dosyalar"),
        None,
        ldropdown(
            "look-ext-mode",
            p,
            l.look_ext_allow_mode,
            vec![(false, t!("Hepsi, listedekiler hariç").to_string()), (true, t!("Yalnızca listedekiler").to_string())],
            |s, v| s.look_ext_allow_mode = v,
        ),
    ));
    let allow = l.look_ext_allow_mode;
    let list = if allow { l.look_ext_allowlist.clone() } else { l.look_ext_blocklist.clone() };
    let shown = if list.trim().is_empty() { "—".to_string() } else { list.clone() };
    v.push(card(
        p,
        L::CircleSlash,
        if allow { t!("Önizlenecek uzantılar") } else { t!("Önizlenmeyecek uzantılar") },
        Some(&shown),
        button("look-ext-edit", p, t!("Düzenle…"), move |window, cx| {
            let ok = crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| {
                let text = normalize_exts(&text.unwrap_or_default());
                look_update(cx, |s| if allow { s.look_ext_allowlist = text } else { s.look_ext_blocklist = text });
                Ok(())
            });
            crate::prompt::show(
                if allow { t!("Önizlenecek uzantılar") } else { t!("Önizlenmeyecek uzantılar") },
                Some(t!("Noktalı virgülle ayırın, örneğin: .iso; .insv; .psd").to_string()),
                Some((list.clone(), ".iso; .insv".to_string())),
                vec![ok, crate::prompt::Button::cancel()],
                window,
                cx,
            );
        }),
    ));
    v
}

/// "iso, .PSD ;; insv" → ".iso;.psd;.insv": dots added, lowercase, no duplicates.
fn normalize_exts(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in text.split([';', ',', ' ']) {
        let p = part.trim().trim_start_matches('*').to_lowercase();
        if p.is_empty() || p == "." {
            continue;
        }
        let e = if p.starts_with('.') { p } else { format!(".{p}") };
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out.join(";")
}

#[cfg(test)]
mod wt_choice_tests {
    use super::{Settings, WT_ARGUMENTS_EXAMPLE, WtChoice, wt_arguments_answer};
    use rf_win::wt_profiles::Profile;

    #[test]
    fn custom_starts_from_what_is_chosen() {
        let profile = |name: &str, id: &str, unique_name| Profile { name: name.into(), id: id.into(), unique_name, icon: None };
        let list = [profile("Git Bash", "{aa}", true), profile("Same", "{bb}", false)];
        let text = |id: &str| WtChoice::Profile(id.into()).text(&list);
        assert_eq!(text(""), "-d {folder}");
        assert_eq!(text("{AA}"), r#"-p "Git Bash" -d {folder}"#);
        assert_eq!(text("{bb}"), "-p {bb} -d {folder}", "a name two profiles have does not name one");
        assert_eq!(text("{gone}"), "-p {gone} -d {folder}");
        assert_eq!(WtChoice::Custom("-M".into()).text(&list), "-M");
    }

    #[test]
    fn choosing_a_terminal_discards_the_arguments_and_the_profile() {
        let mut s = Settings::default();
        s.terminal_arguments = "-M".into();
        assert_eq!(WtChoice::of(&s), WtChoice::Custom("-M".into()));
        s.terminal_profile = "{aa}".into();
        s.choose_terminal("wt.exe".into());
        assert_eq!(WtChoice::of(&s), WtChoice::Profile(String::new()));
    }

    #[test]
    fn what_custom_saves() {
        assert_eq!(wt_arguments_answer("   "), Ok(String::new()));
        assert_eq!(wt_arguments_answer(" -d {folder} "), Ok("-d {folder}".to_string()));
        assert!(wt_arguments_answer(WT_ARGUMENTS_EXAMPLE).is_ok(), "the example can be saved as it is");
        assert!(wt_arguments_answer("tool --open {folder}").is_err());
    }
}

#[cfg(test)]
mod ext_tests {
    /// A description is shown as written: a path's backslashes, a list-like start and an asterisk are not read as Markdown.
    #[test]
    fn a_description_stays_as_written() {
        let source = "C:\\Users\\x\n1. a *b*";
        let (shown, at) = super::disclosure(source, 0, true, "Less");
        assert_eq!(&shown[..at], format!("{source} "));
        assert_eq!(&shown[at..], "Less");
        let (shown, at) = super::disclosure("Üç satır", "Üç".len(), false, "Devamı");
        assert_eq!(&shown[..at], "Üç… ");
        assert_eq!(&shown[at..], "Devamı");
    }

    /// The Dock's "Dock settings" opened DirectLook's page while rustyfiles ran: the page's name has to reach the running copy.
    #[test]
    fn a_settings_page_is_known_by_its_argument() {
        assert_eq!(super::page_from_arg("dock"), super::Page::Dock);
        assert_eq!(super::page_from_arg("addons"), super::Page::Addons);
        assert_eq!(super::page_from_arg(""), super::Page::Look);
    }

    #[test]
    fn extension_lists_are_normalized() {
        assert_eq!(super::normalize_exts("iso, .PSD ;; insv *.Mkv .iso"), ".iso;.psd;.insv;.mkv");
        assert_eq!(super::normalize_exts("  "), "");
    }
}

fn advanced(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let start_on = rf_win::dialogs::starts_with_windows();
    // (the fork samples the two loads only while asked, and the ask lasts 30 s: every look at this page renews it)
    hybrid::watch_load(true);
    let load = hybrid::load_snapshot();
    let pct = |v: Option<f32>| v.map(crate::i18n::pct).unwrap_or_else(|| "—".into());
    let live = format!(
        "{} {} · {} {} · {} {} · {} {:.1} ms · {} {}",
        t!("Şu an:"),
        hybrid::current_backend_label(),
        t!("GPU yükü"),
        pct(load.gpu_percent),
        t!("CPU yükü"),
        pct(load.cpu_percent),
        t!("son kare"),
        load.last_frame_ms,
        hybrid::switch_count(),
        t!("geçiş")
    );
    let dfm_on = crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed);
    let dialogs_on = crate::FILE_DIALOGS.load(std::sync::atomic::Ordering::Relaxed);
    // (only looks: the copy is made when the switch is turned on)
    let has_dll = std::env::current_exe().is_ok_and(|e| e.with_file_name(rf_win::dialog_reg::DLL_NAME).exists());
    // while rustyfiles is the default file manager: archives can be given to it too (only the
    // user can pick the default app, in Windows' own page)
    note_as(Sub::FilesArchives);
    let archives = dfm_on.then(|| {
        card(
            p,
            L::FileArchive,
            t!("Arşivleri rustyfiles ile aç"),
            Some(t!("Zip, 7z, rar, tar için varsayılan uygulama Windows'ta seçilir. Açılan sayfada rustyfiles'ı varsayılan yapın.")),
            button("dfm-arch", p, t!("Varsayılan uygulamalar"), |_, _| {
                let page = format!("ms-settings:defaultapps?registeredAppUser={}", rf_win::default_fm::APP_NAME);
                if let Err(e) = rf_win::shell::open(std::path::Path::new(&page)) {
                    log::warn!("default apps page: {e:#}");
                }
            }),
        )
    });
    let mut out: Vec<AnyElement> = Vec::new();
    part_at(out.len(), Sub::GeneralBackup);
    out.extend(vec![
        link_row(p, "export", L::Upload, t!("Ayarları dışa aktar"), None, |window, cx| pick_into(window, cx, t!("Ayarları dışa aktar"), PickTarget::Export)),
        link_row(p, "import", L::Download, t!("Ayarları içe aktar"), None, |window, cx| pick_into(window, cx, t!("Ayarları içe aktar"), PickTarget::Import)),
        // (in the text editor chosen under Developer tools, as Edit (F4) does: it was always Notepad, issue 1138)
        link_row(p, "edit-file", L::FilePen, t!("Ayar dosyasını düzenle"), Some(t!("settings.toml metin düzenleyicide açılır")), |_, cx| {
            if let Some(path) = settings::path() {
                crate::workspace::edit_in_text_editor(vec![path], cx.global::<Settings>().text_editor_path.clone());
            }
        }),
    ]);
    out.push(reset_all_card(p));
    part_at(out.len(), Sub::GeneralStartup);
    out.extend(vec![
        // (also at the top of General's own page, above its sub-pages; here the search finds it)
        run_mode_card(p, s),
        launch_window_card(p, s),
        reuse_window_card(p, s),
        card(
            p,
            L::Power,
            // (Linux: an autostart entry, read by the desktop at sign-in; see rf-linux `dialogs::set_start_with_windows`)
            if cfg!(target_os = "linux") { t!("Oturum açıldığında rustyfiles'ı aç") } else { t!("Windows başladığında rustyfiles'ı aç") },
            None,
            switch("start-win", p, start_on, move |window, _| {
                if let Ok(exe) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) {
                    if let Err(e) = rf_win::dialogs::set_start_with_windows(&exe, !start_on) {
                        log::warn!("start with Windows: {e}");
                    }
                }
                window.refresh();
            }),
        ),
        card(
            p,
            L::PanelBottom,
            t!("Pencere kapatılınca arka planda çalışmaya devam et"),
            Some(t!("Bildirim alanında bir simge kalır; yeni pencere anında açılır")),
            sw("background", p, s.run_in_background, |s, v| s.run_in_background = v),
        ),
        // Separate switch so background mode can keep running without showing a tray icon (issue 2504).
        card(
            p,
            L::EyeOff,
            t!("Hide system tray icon"),
            Some(t!("Keep running in the background without showing an icon in the notification area")),
            sw("hide-tray-icon", p, s.hide_tray_icon, |s, v| s.hide_tray_icon = v),
        ),
    ]);
    part_at(out.len(), Sub::GeneralOps);
    out.extend(vec![
        card(
            p,
            L::Bell,
            t!("Uzun işlemler bitince bildirim göster"),
            Some(t!("Kopyalama, taşıma, sıkıştırma 10 saniyeden uzun sürdüyse ve rustyfiles önde değilse")),
            sw("notify-ops", p, s.notify_long_ops, |s, v| s.notify_long_ops = v),
        ),
        card(
            p,
            L::Volume2,
            t!("Uzun işlemler bitince ses çal"),
            Some(t!("10 saniyeden uzun süren bir kopyalama, taşıma ya da sıkıştırma bitince Windows'un sesi çalar; başarısız olduysa hata sesi")),
            sw("sound-ops", p, s.sound_long_ops, |s, v| s.sound_long_ops = v),
        ),
        card(
            p,
            L::ListChecks,
            t!("Aktarım ilerlemesi"),
            Some(t!("Kopyalama, taşıma ve silme çalışırken ilerlemenin nerede görüneceği. Durum Merkezi düğmesindeki halka her durumda çalışır.")),
            dropdown(
                "transfer-progress",
                p,
                s.transfer_progress,
                vec![
                    (crate::settings::TransferProgress::StatusBar, t!("Durum çubuğu").into()),
                    (crate::settings::TransferProgress::FloatingCard, t!("Yüzen kart").into()),
                    (crate::settings::TransferProgress::StatusCenter, t!("Yalnız Durum Merkezi").into()),
                ],
                |s, v| s.transfer_progress = v,
            ),
        ),
        // discussion 700
        card(
            p,
            L::Eraser,
            t!("Biten işlemleri temizle"),
            Some(t!("Durum Merkezi'ndeki biten işlemler bu kadar süre sonra kendiliğinden kalkar")),
            dropdown(
                "status-clear",
                p,
                s.status_clear_hours,
                vec![(0, t!("Hiçbir zaman").into()), (1, t!("1 saat sonra").into()), (24, t!("1 gün sonra").into()), (168, t!("1 hafta sonra").into())],
                |s, v| s.status_clear_hours = v,
            ),
        ),
    ]);
    part_at(out.len(), Sub::FilesCopy);
    out.extend(vec![
        card(
            p,
            L::Zap,
            t!("Hızlı dosya işlemleri"),
            Some(t!("Kopyalama, başka sürücüye taşıma ve kalıcı silme kendi paralel motorumuzla. Kapalıyken her şey Windows'un motoruyla yapılır.")),
            sw("fast-ops", p, s.fast_file_ops, |s, v| s.fast_file_ops = v),
        ),
        disk_kinds(p, s, cx),
    ]);
    part_at(out.len(), Sub::FilesDelete);
    out.extend(vec![
        card(
            p,
            L::Trash,
            t!("Hızlı Geri Dönüşüm Kutusu"),
            Some(t!("NTFS sürücülerde silinen öğeler Geri Dönüşüm Kutusu'na tek adımda taşınır (20.000 dosya bir saniyeden kısa). Kapalıyken Windows'un motoru kullanılır.")),
            sw("fast-recycle", p, s.fast_recycle, |s, v| s.fast_recycle = v),
        ),
    ]);
    part_at(out.len(), Sub::FilesCopy);
    out.extend(vec![
        card(
            p,
            L::SquareTerminal,
            t!("WSL'e kopyalarken indirme işaretini bırakma"),
            Some(t!("Windows, internetten inen bir dosyanın yanına WSL'de ayrı bir \"Zone.Identifier\" dosyası yazar. Açıkken kopyalama onu siler.")),
            sw("wsl-zone", p, s.wsl_drop_zone, |s, v| s.wsl_drop_zone = v),
        ),
        card(
            p,
            L::ShieldCheck,
            t!("Kopyaları doğrula"),
            Some(t!("Kopyalama bitince her dosya kaynağıyla karşılaştırılır. Tam doğrulama kopyayı diskten okur; daha uzun sürer.")),
            dropdown(
                "copy-verify",
                p,
                s.copy_verify,
                vec![
                    (crate::settings::CopyVerify::Off, t!("Kapalı").into()),
                    (crate::settings::CopyVerify::Quick, t!("Hızlı: boyut ve tarih").into()),
                    (crate::settings::CopyVerify::Full, t!("Tam: içerik").into()),
                ],
                |s, v| s.copy_verify = v,
            ),
        ),
        card(
            p,
            L::Gauge,
            t!("Kopyalama hız sınırı"),
            Some(t!("Ağa veya USB belleğe kopyalarken bağlantıyı tıkamamak için.")),
            dropdown(
                "copy-limit",
                p,
                s.copy_speed_limit,
                std::iter::once((0, t!("Sınırsız").to_string())).chain([5u32, 10, 25, 50, 100, 250].into_iter().map(|m| (m, format!("{m} MB/s")))).collect(),
                |s, v| s.copy_speed_limit = v,
            ),
        ),
        card(
            p,
            L::List,
            t!("Kopyalama ve taşıma işlerini sırayla çalıştır"),
            Some(t!("Yeni kopyalama ve taşıma işleri önceki bitene kadar sırada bekler.")),
            sw("copy-queue-one", p, s.copy_queue_one, |s, v| s.copy_queue_one = v),
        ),
    ]);
    part_at(out.len(), Sub::Performance);
    out.extend(vec![
        card(
            p,
            L::Activity,
            t!("Durum çubuğunda performans bilgisi"),
            Some(t!("Klasörün listelenme süresi ve çizim yöntemi (GPU / CPU)")),
            sw("perf-info", p, s.show_perf_info, |s, v| s.show_perf_info = v),
        ),
        shell(p)
            .child(card_body(
                p,
                L::Activity,
                t!("Çizim yöntemi").into(),
                Some(t!("Otomatik: açılışta ekran kartı denetlenir, sorun yoksa arayüz GPU ile çizilir. GPU doluyken (oyun, render) CPU'ya geçer, boşalınca geri döner. Geçiş fark edilmez.").into()),
                Some(dropdown(
                    "renderer",
                    p,
                    s.renderer,
                    vec![(RendererPref::Auto, t!("Otomatik").into()), (RendererPref::Gpu, "GPU".into()), (RendererPref::Cpu, "CPU".into())],
                    |s, v| s.renderer = v,
                )),
            ))
            .child(div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_tertiary).child(live))
            .into_any_element(),
    ]);
    part_at(out.len(), Sub::Integration);
    out.extend(vec![
        card(
            p,
            L::AppWindow,
            t!("Varsayılan dosya yöneticisi olarak ayarla"),
            Some(t!("Klasörler, Win+E ve Dosya Gezgini'nin kendisi (aramadan ya da kısayolundan açılsa da) rustyfiles ile açılır. Yalnızca bu kullanıcı için; istediğiniz an geri alınır.")),
            switch("dfm", p, dfm_on, move |window, _| {
                let exe = std::env::current_exe().map(|e| rf_win::package::launch_path(&e).display().to_string()).unwrap_or_default();
                std::thread::spawn(move || {
                    let classes = rf_win::default_fm::CLASSES;
                    let r = if dfm_on { rf_win::default_fm::disable(classes) } else { rf_win::default_fm::enable(&exe, classes) };
                    if let Err(e) = r {
                        log::warn!("default file manager: {e:#}");
                    }
                    crate::DEFAULT_FM.store(rf_win::default_fm::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
                });
                window.refresh();
            }),
        ),
        card(
            p,
            L::ExternalLink,
            t!("Explorer'da açılan klasör pencereleri"),
            Some(t!("Diskteki bir klasörü gösteren yeni bir Explorer penceresi, onu kim açmış olursa olsun (bir program ya da siz) kapanır ve aynı yer rustyfiles'ta açılır. Bu Bilgisayar ve Denetim Masası gibi disk dışı yerler Explorer'da kalır. rustyfiles çalışırken geçerlidir.")),
            sw("catch-explorer", p, s.catch_explorer_windows, |s, v| s.catch_explorer_windows = v),
        ),
    ]);
    // The one switch for the jobs that need administrator rights (off by default; crate::admin_helper): Windows asks once when it is
    // turned on, and again when it is turned off (the helper and its task are removed then). Shown once a feature uses it
    // (`admin_helper::OFFERED`), or in a debug build, or when it is on already.
    part_at(out.len(), Sub::Admin);
    if crate::admin_helper::OFFERED || cfg!(debug_assertions) || crate::admin_helper::ON.load(std::sync::atomic::Ordering::Relaxed) {
        let on = crate::admin_helper::ON.load(std::sync::atomic::Ordering::Relaxed);
        let busy = crate::admin_helper::busy();
        let mut row = div().child(card(
            p,
            L::ShieldCheck,
            t!("Yönetici izni gereken özellikler"),
            Some(t!("Açınca Windows bir kez yönetici izni sorar; ondan sonra yönetici izni gereken özellikler sormadan çalışır. Kapalıyken rustyfiles hiçbir zaman yönetici izni istemez. Kapatınca yapılan her şey geri alınır.")),
            switch("admin-helper", p, on, move |window, cx| {
                if !crate::admin_helper::busy() {
                    crate::admin_helper::toggle(!on, cx);
                }
                window.refresh();
            }),
        ));
        // what the switch does today (one line more for each feature that starts using the helper)
        row = row.child(
            div().pl(px(56.)).pr_4().pb_2().text_xs().text_color(p.text_tertiary).child(t!("Şu an: sabit disklerde (HDD) Disk kullanımı, sürücünün dosya tablosunu okuyarak klasörleri tek tek gezmekten çok daha hızlı taranır.")),
        );
        let note = if busy { Some(t!("Windows'un izin penceresi bekleniyor…").into()) } else { crate::admin_helper::note() };
        if let Some(n) = note {
            row = row.child(div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_tertiary).child(n));
        }
        out.push(row.into_any_element());
    }
    // rustyfiles as the Windows shell from the next sign-in (experimental): the per-user Winlogon Shell value names the guard, which
    // gives Explorer back on its own when the shell cannot run (rf_win::shell_switch). Only an installed copy has the guard.
    part_at(out.len(), Sub::Integration);
    // (not in the Store edition: Winlogon would have to start the guard from the package's folder, which changes with every Store
    // update, and a sign-in whose shell is gone falls back to Explorer only through that same guard)
    if let Some(guard) = std::env::current_exe().ok().and_then(|e| rf_win::shell_switch::guard_next_to(&e)).filter(|_| !rf_win::package::is_packaged()) {
        let on = rf_win::shell_switch::is_on(&guard);
        out.push(card(
            p,
            L::Monitor,
            t!("Windows kabuğu olarak rustyfiles (deneysel)"),
            Some(t!("Bir sonraki oturum açışından itibaren Explorer yerine rustyfiles'ın masaüstü, dock'u ve Başlat'ı açılır. Kapatıp oturumu yeniden açınca Explorer geri gelir. Bir sorun olursa ya da oturum açarken Shift basılı tutulursa Explorer kendiliğinden açılır.")),
            switch("shell-switch", p, on, move |window, cx| {
                let guard = guard.clone();
                if on {
                    shell_off(&guard);
                    window.refresh();
                    return;
                }
                ask_shell_on(guard, window, cx, |_| {});
            }),
        ));
    }
    // another program is the folder handler for this user (Discord, 2026-11-29: File Pilot's leftover entry, its program gone, made
    // every folder answer "Application not found", and it also wins over the switch above): said, with a way to take its place
    if let Some(other) = rf_win::default_fm::other_folder_handler(rf_win::default_fm::CLASSES) {
        let who = other.program.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| other.command.clone());
        let mut text = t!("{program} klasörleri açan program olarak kayıtlı: Windows klasörleri onunla açar, rustyfiles'ın varsayılan dosya yöneticisi ayarı geçerli olmaz.").replace("{program}", &who);
        if !other.program_exists {
            text.push(' ');
            text.push_str(t!("Bu program artık bulunamıyor, bu yüzden klasörler açılmıyor olabilir (\"Uygulama bulunamadı\")."));
        }
        let take = button("dfm-take-over", p, t!("Yine de rustyfiles kullansın"), |window, _| {
            let exe = std::env::current_exe().map(|e| rf_win::package::launch_path(&e).display().to_string()).unwrap_or_default();
            std::thread::spawn(move || {
                let classes = rf_win::default_fm::CLASSES;
                // (its values are kept and put back when the default file manager is turned off)
                let r = rf_win::default_fm::enable(&exe, classes).and_then(|_| rf_win::default_fm::take_over_folders(&exe, classes));
                if let Err(e) = r {
                    log::warn!("default file manager, taking over: {e:#}");
                }
                crate::DEFAULT_FM.store(rf_win::default_fm::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
            });
            window.refresh();
        });
        out.push(card(p, L::TriangleAlert, t!("Klasörleri başka bir program açıyor"), Some(&text), take));
    }
    part_at(out.len(), Sub::FilesArchives);
    out.extend(archives);
    part_at(out.len(), Sub::Integration);
    // other apps' Open / Save / folder dialogs show rustyfiles (needs rustyfiles_dialog.dll)
    // (issue 4165: Smart App Control blocks the unsigned dialog DLL inside browsers, so the card says so while it is on)
    let dialogs_desc: String = {
        let base = if has_dll {
            t!("Uygulamaların dosya açma, kaydetme ve klasör seçme pencereleri rustyfiles ile açılır. Pencereye kendi seçeneklerini ekleyen uygulamalarda Windows'un penceresi açılır. Açık uygulamalarda, yeniden başlatınca geçerli olur.")
        } else {
            t!("rustyfiles_dialog.dll bulunamadı: rustyfiles'ı kurulum betiğiyle kurun.")
        };
        if rf_win::smart_app_control::is_on() { format!("{base} {}", t!("Akıllı Uygulama Denetimi açık: rustyfiles imzalanana kadar tarayıcılarda indirmeler engellenebilir.")) } else { base.to_string() }
    };
    out.push(card(
        p,
        L::FolderOpen,
        t!("Aç / Kaydet pencerelerinde rustyfiles"),
        Some(dialogs_desc.as_str()),
        switch("dlg", p, dialogs_on, move |window, _| {
            if !has_dll && !dialogs_on {
                return;
            }
            std::thread::spawn(move || {
                let classes = rf_win::dialog_reg::CLASSES;
                let r = crate::set_file_dialogs(!dialogs_on);
                if let Err(e) = r {
                    log::warn!("file dialogs: {e:#}");
                }
                crate::FILE_DIALOGS.store(rf_win::dialog_reg::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
            });
            window.refresh();
        }),
    ));
    out.push(card(
        p,
        L::Sparkles,
        t!("Aç / Kaydet penceresinde de HyperGlass"),
        Some(t!("Kapalıyken pencere mattır: arkasındaki program görünmez, yazılar okunaklı kalır. Açıkken ana pencerenin malzemesi kullanılır.")),
        sw("picker-glass", p, s.picker_see_through, |s, v| s.picker_see_through = v),
    ));
    // (issue 473: a dialog kept its sidebar open only after its edge had been dragged wide, which nobody would guess)
    out.push(card(
        p,
        L::PanelLeft,
        t!("Aç / Kaydet penceresinde kenar çubuğu açık"),
        Some(t!("Kapalıyken kenar çubuğu bir simge şerididir, üstüne gelince açılır. Pencerede kenarını sürükleyerek de değişir.")),
        sw("picker-sidebar", p, !s.picker_sidebar_rail, |s, v| s.picker_sidebar_rail = !v),
    ));
    // issue 1022: the dialog used to open on the primary monitor even when the app was on a secondary one
    out.push(card(
        p,
        L::Monitor,
        t!("Aç / Kaydet penceresinin konumu"),
        Some(t!("Diğer programların Aç / Kaydet penceresi programın olduğu ekranda açılır; konumu buradan seçilir.")),
        dropdown(
            "dialog-placement",
            p,
            s.dialog_placement,
            vec![
                (DialogPlacement::Center, t!("Ekranın ortası").into()),
                (DialogPlacement::TopLeft, t!("Sol üst köşe").into()),
            ],
            |s, v| s.dialog_placement = v,
        ),
    ));
    // the folders some apps' Open / Save windows always start in (set with the pin button of the dialog)
    for (i, (app, dir)) in s.dialog_folders.iter().enumerate() {
        let key = app.clone();
        out.push(card(
            p,
            L::Pin,
            app.trim_end_matches(".exe"),
            Some(&format!("{} {dir}", t!("Aç / Kaydet penceresi hep bu klasörde açılır:"))),
            button(("dlg-folder", i), p, t!("Kaldır"), move |_, cx| {
                let key = key.clone();
                crate::settings::update(cx, move |s| {
                    s.dialog_folders.remove(&key);
                });
            }),
        ));
    }
    // the apps whose Open / Save windows stay Windows' own (added with the dialog's own button, issue 371), in a card of their own
    // that opens: one card per program made the page long (the reporter: "a sub-section ... to keep the menu clean"). A program can
    // be added here too: one whose dialog fails to come up can't be added from the dialog (issue 371: FreeCAD).
    {
        let apps = s.dialog_windows_apps.clone();
        let pp = *p;
        let add = button("dlg-windows-add", p, t!("Program ekle…"), |_, cx| {
            // (on the shell thread, never inside the click: see the index's "Klasör ekle…")
            let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
            let title = t!("Windows'un Aç / Kaydet penceresini alacak program").to_string();
            let label = t!("Programlar").to_string();
            rf_win::sta::run(move |owner| {
                let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::File { filters: &[(&label, "*.exe")] }));
            });
            cx.spawn(async move |cx| {
                let Ok(Some(exe)) = rx.await else { return };
                let Some(key) = exe.file_name().map(|n| n.to_string_lossy().trim().to_lowercase()).filter(|k| !k.is_empty()) else { return };
                cx.update(|cx| {
                    settings::update(cx, move |s| {
                        if !s.dialog_windows_apps.contains(&key) {
                            s.dialog_windows_apps.push(key);
                            s.dialog_windows_apps.sort();
                        }
                    })
                });
            })
            .detach();
        });
        out.push(expander(
            "dlg-windows-apps",
            p,
            L::AppWindow,
            t!("Windows'un Aç / Kaydet penceresini alan programlar"),
            None,
            Some(add),
            move || {
                apps.iter()
                    .enumerate()
                    .map(|(i, app)| {
                        let key = app.clone();
                        sub(
                            &pp,
                            app.trim_end_matches(".exe"),
                            Some(t!("Bu programda Windows'un Aç / Kaydet penceresi açılır.")),
                            button(("dlg-windows", i), &pp, t!("Kaldır"), move |_, cx| {
                                let key = key.clone();
                                crate::settings::update(cx, move |s| s.dialog_windows_apps.retain(|a| *a != key));
                            }),
                        )
                    })
                    .collect()
            },
            cx,
        ));
    }
    part_at(out.len(), Sub::ContextMenu);
    out.extend([
        card(
            p,
            L::FolderTree,
            t!("Düzleştirme seçeneğini göster"),
            Some(t!("Klasördeki tüm alt klasörlerin dosyalarını tek seviyeye taşır. Ctrl+Z ile geri alınır.")),
            sw("flatten", p, s.show_flatten, |s, v| s.show_flatten = v),
        ),
        // issue 690: for the user's own scripts and launchers, read-only, off by default
    ]);
    part_at(out.len(), Sub::Developer);
    out.extend([
        card(
            p,
            L::SquareTerminal,
            t!("Betikler açık klasörleri okuyabilsin"),
            Some(t!("\"rustyfiles --state\" açık pencereleri, sekmelerin klasörlerini ve seçimi JSON olarak yazar. Yalnızca bu Windows kullanıcısının programları okuyabilir; hiçbir şey değiştirilemez.")),
            sw("state-api", p, s.state_api, |s, v| s.state_api = v),
        ),
    ]);
    part_at(out.len(), Sub::Diagnostics);
    out.extend([
        card(
            p,
            L::ScrollText,
            t!("Günlük dosyası"),
            Some(t!("Uyarılar ve hatalar rustyfiles.log dosyasına yazılır (en çok 1 MB; dolunca eskisi .old olur). Bir sorunu bildirirken eklenebilir.")),
            button("log-open", p, t!("Klasörde göster"), |_, cx| {
                if let Some(path) = crate::logfile::path() {
                    // (after this window's own update: a window cannot be given a tab while it handles the click, and a second
                    // window was made instead: see `workspace::show_in_folder_from`)
                    cx.defer(move |cx| crate::workspace::route_ipc(format!("{}{}", crate::workspace::SELECT_TAB_PREFIX, path.display()), cx));
                }
            }),
        ),
    ]);
    // the thumbnail cache's limit and a clear button (thumb_cache.rs)
    out.push(section(p, t!("Önbellek")));
    out.extend(crate::thumb_cache::cards(p, s, cx));
    out
}

pub(crate) fn open_url(url: &'static str) {
    std::thread::spawn(move || {
        let _ = rf_win::shell::open(std::path::Path::new(url));
    });
}

/// Update status and the button that fits it (Settings → About).
fn update_card(p: &Palette, s: &Settings) -> AnyElement {
    use crate::installer::State;
    let state = crate::installer::state();
    let text = match &state {
        State::NotInstalled => t!("Bu kopya kurulum programıyla kurulmadı: güncellemeleri GitHub'dan indirin.").to_string(),
        State::Store => t!("Güncellemeleri Microsoft Store getirir.").to_string(),
        State::StoreUpdate => t!("Microsoft Store'da yeni sürüm var.").to_string(),
        State::Idle => t!("Güncellemeler GitHub'dan gelir.").to_string(),
        State::Checking => t!("Denetleniyor…").to_string(),
        State::UpToDate => t!("rustyfiles güncel.").to_string(),
        State::Available(v) => format!("{} {v}", t!("Yeni sürüm var:")),
        // (the percent sign where the language puts it: issue 1114, "%85" in a language that writes "85%")
        State::Downloading(v, pct) => format!("{} {v} · {}", t!("İndiriliyor:"), crate::i18n::pct(*pct as f32)),
        State::Preparing(v) => format!("{} {v}", t!("Hazırlanıyor:")),
        State::Ready(v) => format!("{} {v}. {}", t!("İndirildi:"), t!("Yeniden başlatınca uygulanır.")),
        State::Failed(e) => format!("{} {e}", t!("Denetlenemedi:")),
    };
    let control = match state {
        State::NotInstalled => button("upd-web", p, t!("Sürümler sayfası"), |_, _| open_url(RELEASES_URL)),
        // (the app's own page in the Store, Store ID 9N240DPGLG00: its updates are offered there)
        State::Store => h_flex()
            .gap_2()
            .child(button("upd-check", p, t!("Güncellemeleri denetle"), |window, cx| {
                check_updates_now(cx);
                window.refresh();
            }))
            .child(button("upd-store", p, t!("Microsoft Store'da aç"), |_, _| open_url(STORE_PAGE)))
            .into_any_element(),
        State::StoreUpdate => button("upd-store", p, t!("Microsoft Store'da aç"), |_, _| open_url(STORE_PAGE)),
        // Looking again stays possible here too: a release that came out after the download is taken instead, so the one restart
        // lands on the newest version (the user, 2026-12-08: "there is no button to check again once a new version was found")
        State::Ready(_) => h_flex()
            .gap_2()
            .child(button("upd-again", p, t!("Yeniden denetle"), |window, cx| {
                check_updates_now(cx);
                window.refresh();
            }))
            .child(button("upd-restart", p, t!("Yeniden başlat ve güncelle"), |_, cx| {
                crate::installer::restart_to_update_saving(cx);
            }))
            .into_any_element(),
        // (found while "Download updates automatically" is off: downloaded only when asked). Looking again stays possible: a newer
        // release may have come out since (discussion 675: the card kept offering 1.0.5 while 1.0.6 was out)
        State::Available(_) => h_flex()
            .gap_2()
            .child(button("upd-again", p, t!("Yeniden denetle"), |window, cx| {
                check_updates_now(cx);
                window.refresh();
            }))
            .child(button("upd-download", p, t!("İndir"), |window, cx| {
                download_update_now(cx);
                window.refresh();
            }))
            .into_any_element(),
        State::Checking | State::Downloading(..) | State::Preparing(_) => div().into_any_element(),
        _ => button("upd-check", p, t!("Güncellemeleri denetle"), |window, cx| {
            check_updates_now(cx);
            window.refresh();
        }),
    };
    let _ = s;
    let icon = match state {
        State::Available(_) | State::Downloading(..) | State::Preparing(_) => L::Download,
        State::Ready(_) => L::CircleCheck,
        _ => L::RefreshCw,
    };
    // behind the row: a light sweeping while checking, a bar filling while downloading, full when done
    let tint = p.accent;
    let layer = match state {
        // The sweep runs at the display's rate: drawn at the slow redraw's pace it stuttered at about 5 frames a second (user,
        // 2026-12-04). It asks for frames only while the card is on screen.
        // preparing has no percent of its own: the same sweep as checking, so the card is
        // visibly working instead of standing at a percent (issue 3319)
        State::Checking | State::Preparing(_) => Some(
            glow(tint, 0.22)
                .w(relative(0.3))
                .with_animation(
                    "upd-sweep",
                    Animation::new(std::time::Duration::from_millis(1200)).repeat().with_easing(ease_in_out),
                    |el, t| el.left(relative(-0.3 + 1.3 * t)),
                )
                .into_any_element(),
        ),
        State::Downloading(_, pct) => Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(relative(pct as f32 / 100.0))
                .overflow_hidden()
                .bg(tint.opacity(0.18))
                .child(
                    // a soft highlight running along the filled part, at the display's rate: it asks for frames only while the card
                    // is on screen (a hidden or closed Settings window draws nothing)
                    glow(tint, 0.2).w(px(120.)).with_animation(
                        "upd-run",
                        Animation::new(std::time::Duration::from_millis(1000)).repeat(),
                        |el, t| el.left(relative(-0.2 + 1.2 * t)),
                    ),
                )
                .into_any_element(),
        ),
        State::Ready(_) => Some(div().absolute().inset_0().bg(tint.opacity(0.14)).into_any_element()),
        _ => None,
    };
    shell(p)
        .relative()
        .overflow_hidden()
        .when(matches!(state, State::Ready(_)), |d| d.border_color(tint.opacity(0.6)))
        .children(layer)
        .child(card_body(p, icon, t!("Güncellemeler").into(), Some(text.into()), Some(control)))
        .into_any_element()
}

/// A soft band of light: transparent at both edges, `alpha` in the middle.
fn glow(c: Hsla, alpha: f32) -> Div {
    let half = |from: f32, to: f32| {
        div().flex_1().h_full().bg(linear_gradient(90., linear_color_stop(c.opacity(from), 0.), linear_color_stop(c.opacity(to), 1.)))
    };
    div().absolute().top_0().bottom_0().flex().child(half(0., alpha)).child(half(alpha, 0.))
}

/// "Check for updates": runs off the UI thread and redraws while it checks, and downloads what it finds only while "Download
/// updates automatically" is on (off: the card offers a Download button, `installer::check`).
/// The Store edition's page in the Microsoft Store (Store ID from Partner Center): updates are installed there.
pub(crate) const STORE_PAGE: &str = "ms-windows-store://pdp/?ProductId=9N240DPGLG00";

pub(crate) fn check_updates_now(cx: &mut App) {
    // (the beta switch as it is now: the check itself runs off this thread)
    crate::installer::set_update_channel(cx.global::<Settings>().beta_updates);
    let download = cx.global::<Settings>().auto_update;
    cx.spawn(async move |cx| {
        let run = cx.background_executor().spawn(async move { crate::installer::check(download) });
        crate::installer::redraw_while_busy(cx).await;
        run.await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// The card's Download button: the update the check found is downloaded now, off the UI thread.
fn download_update_now(cx: &mut App) {
    cx.spawn(async move |cx| {
        let run = cx.background_executor().spawn(async { crate::installer::download_available() });
        crate::installer::redraw_while_busy(cx).await;
        run.await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

const REPO_URL: &str = "https://github.com/gelenmedya/rustyfiles";
const SITE_URL: &str = "https://rustyfiles.com";
pub(crate) const DISCORD_URL: &str = "https://discord.gg/rustyfiles";
pub(crate) const SOURCEFORGE_REVIEW_URL: &str = "https://sourceforge.net/projects/rustyfiles/reviews/";
pub(crate) const STORE_REVIEW_URL: &str = "ms-windows-store://review/?ProductId=9N240DPGLG00";
const REDDIT_URL: &str = "https://www.reddit.com/r/rustyfilesapp/";
const ISSUES_URL: &str = "https://github.com/gelenmedya/rustyfiles/issues/new";
const IDEAS_URL: &str = "https://github.com/gelenmedya/rustyfiles/discussions/categories/ideas";

/// The bug form on GitHub with what a reporter rarely writes and we always ask for filled in: the version and build, and the
/// setup around it (Windows build, architecture, scale, mode, material, language). Many reports waited for a "which version?"
/// round trip (2026-12-23: 32 open issues lacked exactly this). The log and paths are left out on purpose: they name the person's
/// folders, and nothing of them is sent without being seen; the person reads and edits every field before posting.
fn bug_report_url(window: &Window, cx: &App) -> String {
    let s = cx.global::<Settings>();
    // (the Dock page and its switch are Windows only; elsewhere rustyfiles is always the file manager)
    #[cfg(windows)]
    let mode = crate::dock_page::run_mode_words(s);
    #[cfg(not(windows))]
    let mode = "file manager";
    let setup = setup_line(
        rf_win::osver::is_win11(),
        rf_win::osver::build(),
        std::env::consts::ARCH,
        (window.scale_factor() * 100.0).round() as u32,
        mode,
        &format!("{:?}", s.backdrop),
        crate::i18n::active().code(),
    );
    bug_report_url_with(&crate::installer::version_full(), &setup)
}

/// "Windows 11, build 26300, x86_64, 150 %, shell mode, Glass, tr": one line, in English, as the form's other fields are. Pure.
fn setup_line(win11: bool, build: u32, arch: &str, scale_pct: u32, mode: &str, material: &str, lang: &str) -> String {
    format!("Windows {}, build {build}, {arch}, {scale_pct} %, {mode}, {material}, {lang}", if win11 { 11 } else { 10 })
}

/// The address of the bug form with its `version` and `windows` fields set (GitHub fills issue-form fields from query
/// parameters named after their ids). Pure.
fn bug_report_url_with(version: &str, setup: &str) -> String {
    format!("{ISSUES_URL}?template=bug_report.yml&version={}&windows={}", query_value(version), query_value(setup))
}

/// Percent-encodes everything but unreserved URL characters, so spaces, "·" and "%" survive the trip. Pure.
fn query_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
const RELEASES_URL: &str = "https://github.com/gelenmedya/rustyfiles/releases";

/// The About page's top: the logo beside the name (the brand wordmark, as on rustyfiles.com and the speed test card), drawn once per
/// theme at twice its size so it stays sharp up to 200 % scaling.
fn about_wordmark(p: &Palette) -> AnyElement {
    use std::sync::{Arc, Mutex};
    static DRAWN: Mutex<[Option<Arc<gpui::RenderImage>>; 2]> = Mutex::new([None, None]);
    const HEIGHT: f32 = 44.0;
    let ink = if p.dark { crate::brand::WORDMARK_INK } else { "#1b1a1f" };
    let image = {
        let mut drawn = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut drawn[p.dark as usize];
        if slot.is_none() {
            *slot = crate::brand::wordmark_image((HEIGHT * 2.0) as u32, ink);
        }
        slot.clone()
    };
    let Some(image) = image else { return div().into_any_element() };
    div()
        .px_1()
        .pt_2()
        .pb_3()
        .child(gpui::img(image).h(px(HEIGHT)).w(px(HEIGHT * crate::brand::wordmark_aspect())))
        .into_any_element()
}

fn about(p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    let ver = crate::installer::version_full();
    let version = format!("{} {ver}", t!("Sürüm:"));
    let pp = *p;
    let s = cx.global::<Settings>().clone();
    // the Store edition is updated by the Store: the switches for our own updates have nothing to switch there
    let own_updates: Vec<AnyElement> = if rf_win::package::is_packaged() {
        Vec::new()
    } else {
        vec![
        card(
            p,
            L::Download,
            t!("Güncellemeleri kendiliğinden indir"),
            Some(t!("Arka planda denetlenir ve indirilir; bir sonraki açılışta uygulanır.")),
            sw("auto-upd", p, s.auto_update, |s, v| s.auto_update = v),
        ),
        card(
            p,
            L::Sparkles,
            t!("Güncelleme kanalı"),
            Some(if crate::installer::is_beta(env!("CARGO_PKG_VERSION")) && s.beta_updates == crate::settings::UpdateChannel::Stable {
                t!("Bu kopya bir test sürümüdür: kanal Kararlı olsa da kendi kanalının sonraki sürümlerini alır, kararlı sürüm çıkınca ona geçer.")
            } else {
                t!("Kararlı yalnızca yayınlanan sürümleri alır. Canary yayın öncesi betaları da alır. Nightly ana daldan günlük yapıları da alır, bozulabilir.")
            }),
            dropdown(
                "update-channel",
                p,
                s.beta_updates,
                vec![
                    (crate::settings::UpdateChannel::Stable, t!("Kararlı (Stable)").into()),
                    (crate::settings::UpdateChannel::Canary, "Canary".into()),
                    (crate::settings::UpdateChannel::Nightly, "Nightly".into()),
                ],
                |s, v| s.beta_updates = v,
            ),
        ),
        ]
    };
    let mut v = vec![
        about_wordmark(p),
        card(
            p,
            L::FolderOpen,
            "rustyfiles",
            Some(&version),
            button("copy-ver", p, t!("Kopyala"), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(format!("rustyfiles {ver}")))),
        ),
        update_card(p, &s),
        section(p, "GitHub"),
        link_row(p, "gh-star", L::Star, t!("GitHub'da yıldız ver"), Some(t!("rustyfiles işinize yarıyorsa başkalarının da bulmasına yardım eder.")), |_, _| open_url(REPO_URL)),
        link_row(p, "coffee", L::Coffee, t!("Geliştiriciye bir kahve ısmarla"), Some(t!("rustyfiles'ı tek başıma geliştiriyorum; her destek, devam etmeme yardım eder.")), |_, _| open_url(crate::installer::DONATE)),
        link_row(p, "gh-issue", L::MessageSquare, t!("Hata bildir"), Some(t!("Sürüm ve sistem bilgileri forma eklenir; göndermeden önce görüp değiştirebilirsin.")), |window, cx| {
            let url = bug_report_url(window, cx);
            std::thread::spawn(move || {
                let _ = rf_win::shell::open(std::path::Path::new(&url));
            });
        }),
        link_row(p, "gh-idea", L::Sparkles, t!("Öneride bulun"), None, |_, _| open_url(IDEAS_URL)),
        link_row(p, "gh-notes", L::ScrollText, t!("Sürüm notları"), None, |_, _| open_url(RELEASES_URL)),
        section(p, t!("Topluluk")),
        link_row(p, "site", L::Globe, t!("Web sitesi"), Some("rustyfiles.com"), |_, _| open_url(SITE_URL)),
        link_row(p, "discord", L::Users, t!("Discord sunucusu"), Some(t!("Soru sor, fikir paylaş, yeni sürümlerden haberdar ol.")), |_, _| open_url(DISCORD_URL)),
        link_row(p, "reddit", L::MessageCircle, "Reddit", Some("r/rustyfilesapp"), |_, _| open_url(REDDIT_URL)),
        div()
            .px_1()
            .text_xs()
            .text_color(p.text_secondary)
            .child(t!("Rust + GPUI ile yazılmış, hiç donmayan hafif dosya yöneticisi."))
            .into_any_element(),
        section(p, t!("Yardım ve destek")),
        // in rustyfiles itself: it is a file manager, and the folder opened in File Explorer even with rustyfiles as the default
        // one (issue 1163)
        link_row(p, "open-log", L::FolderOpen, t!("Kayıt ve ayar klasörünü aç"), settings::app_dir().map(|d| d.display().to_string()).as_deref(), |_, cx| {
            if let Some(d) = settings::app_dir() {
                crate::open_main_window_in_front(Some(rf_core::history::Location::Path(d)), cx);
            }
        }),
        section(p, t!("Açık kaynak")),
        link_row(
            p,
            "icons8-credit",
            L::Image,
            "Icons8",
            Some("icons8.com"),
            |_, _| open_url("https://icons8.com/icon/Ey9jEx96rxU0/undo"),
        ),
        expander(
            "libs",
            p,
            L::Library,
            t!("Üçüncü taraf kütüphaneler"),
            None,
            None,
            move || {
                [
                    ("GPUI", "Apache-2.0"),
                    ("Velopack", "MIT"),
                    ("windows-rs", "MIT / Apache-2.0"),
                    ("Lucide icons", "ISC"),
                    ("zip, sevenz-rust2, tar, flate2, zstd", "MIT / Apache-2.0"),
                    ("notify", "CC0 / Artistic-2.0"),
                    ("chrono, serde, toml", "MIT / Apache-2.0"),
                ]
                .iter()
                .map(|(n, l)| sub(&pp, n, Some(l), div().into_any_element()))
                .collect()
            },
            cx,
        ),
        expander(
            "emoji-license",
            p,
            L::ScrollText,
            t!("Emoji verileri"),
            Some("Unicode License v3"),
            None,
            || {
                let notice = include_str!("../assets/emoji/unicode-license.txt");
                notice.replace("\r\n", "\n").split("\n\n").map(|paragraph| {
                    div().px_4().py_1().whitespace_normal().text_sm().text_color(p.text)
                        .child(paragraph.trim().replace('\n', " ")).into_any_element()
                }).collect()
            },
            cx,
        ),
    ];
    // The "What's new" tab after an update: its switch (on by default), and a row that opens the page of this version again when it has one
    let mut own_updates = own_updates;
    own_updates.push(card(
        p,
        L::Sparkles,
        t!("Güncellemeden sonra yenilikleri göster"),
        Some(t!("Güncellemeden sonra açılan ilk pencerede, yeni sürümün getirdiklerini anlatan bir sekme bir kez açılır.")),
        sw("whats-new", p, s.show_whats_new, |s, v| s.show_whats_new = v),
    ));
    if crate::whats_new::has_page_for_running_version() {
        // (deferred: this click runs inside the window's update, which the workspace's own window update cannot nest in)
        own_updates.push(link_row(p, "whats-new-open", L::Sparkles, t!("Yenilikler"), Some(t!("Bu sürümde neler yeni, bir sekmede.")), |_, cx| {
            cx.defer(|cx| {
                crate::workspace::show_whats_new(cx);
            });
        }));
    }
    // (after the update card: the wordmark, the version, the update card)
    v.splice(3..3, own_updates);
    v
}

/// Shows or hides a section of the Home page (`Settings::home_hidden`).
fn show_home_section(s: &mut Settings, key: &str, show: bool) {
    s.home_hidden.retain(|h| h != key);
    if !show {
        s.home_hidden.push(key.to_string());
    }
}

/// Shows or hides a sidebar section (`Settings::sidebar_hidden`).
fn show_section(s: &mut Settings, key: &str, show: bool) {
    s.sidebar_hidden.retain(|h| h != key);
    if !show {
        s.sidebar_hidden.push(key.to_string());
    }
}

enum PickTarget {
    BackgroundImage,
    Ide,
    Export,
    Import,
    Terminal,
    TextEditor,
    Git,
    QuickLook,
}

/// Shows a notice on the window the user clicked in. The file dialog belongs to the shell thread and its hidden owner so by the
/// time it closes no window of ours may count as active: asking only the active window lost the import question without a word
/// (issue 2635). The clicked window is tried first and the others after it.
fn notice_on(origin: AnyWindowHandle, title: &str, message: String, cx: &mut App) {
    for w in [Some(origin), cx.active_window(), cx.windows().first().copied()].into_iter().flatten() {
        if w.update(cx, |_, window, cx| crate::prompt::notice(title.to_string(), message.clone(), window, cx)).is_ok() {
            return;
        }
    }
    log::warn!("a notice could not be shown: {title}: {message}");
}

/// Runs a Windows file dialog on the shell thread and applies the result.
fn pick_into(window: &mut Window, cx: &mut App, title: &str, target: PickTarget) {
    let origin = window.window_handle();
    let title = title.to_string();
    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
    let images = [(t!("Resimler"), "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif")];
    let exe = [(t!("Programlar"), "*.exe;*.cmd;*.bat")];
    let toml = [(t!("Ayar dosyası"), "*.toml")];
    let (images, exe, toml) = (
        images.map(|(a, b)| (a.to_string(), b.to_string())),
        exe.map(|(a, b)| (a.to_string(), b.to_string())),
        toml.map(|(a, b)| (a.to_string(), b.to_string())),
    );
    let kind = match target {
        PickTarget::BackgroundImage => 0,
        PickTarget::Ide => 1,
        PickTarget::Export => 2,
        PickTarget::Import => 3,
        PickTarget::Terminal => 4,
        PickTarget::TextEditor => 5,
        PickTarget::Git => 6,
        PickTarget::QuickLook => 7,
    };
    rf_win::sta::run(move |owner| {
        use rf_win::dialogs::{Pick, pick};
        fn f(v: &[(String, String)]) -> Vec<(&str, &str)> {
            v.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
        }
        let r = match kind {
            0 => pick(owner, &title, Pick::File { filters: &f(&images) }),
            1 | 4 | 5 | 6 => pick(owner, &title, Pick::File { filters: &f(&exe) }),
            7 => pick(owner, &title, Pick::File { filters: &[("QuickLook", "QuickLook.exe")] }),
            2 => pick(owner, &title, Pick::Save { filters: &f(&toml), default_name: "rustyfiles-ayarlar.toml" }),
            _ => pick(owner, &title, Pick::File { filters: &f(&toml) }),
        };
        let _ = tx.send(r);
    });
    cx.spawn(async move |cx| {
        let Ok(Some(path)) = rx.await else { return };
        let _ = cx.update(|cx| match kind {
            0 => settings::update(cx, |s| s.background_image = Some(path)),
            1 => settings::update(cx, |s| s.ide_path = path.display().to_string()),
            4 => settings::update(cx, |s| s.choose_terminal(path.display().to_string())),
            5 => settings::update(cx, |s| s.text_editor_path = path.display().to_string()),
            7 => {
                if crate::quicklook::valid_override(&path) {
                    settings::update(cx, |s| s.quicklook_path = path.display().to_string());
                } else {
                    notice_on(origin, t!("QuickLook program yolu"), t!("QuickLook.exe dosyasını seçin.").into(), cx);
                }
            }
            6 => {
                let program = path.display().to_string();
                rf_win::git_program::forget(&program);
                settings::update(cx, |s| s.git_path = program)
            }
            2 => {
                let s = cx.global::<Settings>().clone();
                // (the Open / Save dialog choice is in the registry, and profile paths name this PC's folders: issue 432)
                let dialogs = rf_win::dialog_reg::is_enabled(rf_win::dialog_reg::CLASSES);
                std::thread::spawn(move || {
                    let table = toml::Table::try_from(&s).unwrap_or_default();
                    if let Ok(text) = crate::settings_transfer::export_text(&table, dialogs, &crate::settings_transfer::profile()) {
                        let _ = std::fs::write(&path, text);
                    }
                });
            }
            _ => {
                // Every exit here says what happened (issue 2635): a file that cannot be read or parsed used to end the import
                // with no prompt and no message and that looked exactly like a click that did nothing.
                let read = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(e) => {
                        log::warn!("import settings: {} could not be read: {e}", path.display());
                        notice_on(origin, t!("Ayarları içe aktar"), format!("{}: {e}", t!("Ayar dosyası okunamadı")), cx);
                        return;
                    }
                };
                let (text, dialogs) = match crate::settings_transfer::import_text(read.trim_start_matches('\u{feff}'), &crate::settings_transfer::profile()) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("import settings: {} is not a settings file: {e}", path.display());
                        notice_on(origin, t!("Ayarları içe aktar"), format!("{}: {e}", t!("Ayar dosyası geçerli bir ayar dosyası değil")), cx);
                        return;
                    }
                };
                // Programs the file would have rustyfiles start, and the Open / Save dialog registration, are asked about first:
                // a settings file may come from someone else (a private security report).
                let classes = rf_win::dialog_reg::CLASSES;
                let current = toml::Table::try_from(cx.global::<Settings>()).unwrap_or_default();
                let imported: toml::Table = toml::from_str(&text).unwrap_or_default();
                let programs = crate::settings_transfer::changed_programs(&imported, &current);
                let dialogs_on = dialogs == Some(true) && !rf_win::dialog_reg::is_enabled(classes);
                if programs.is_empty() && !dialogs_on {
                    if !crate::settings_transfer::apply_import(text, dialogs, true, cx) {
                        notice_on(origin, t!("Ayarları içe aktar"), t!("Ayarlar alınamadı. Ayrıntı günlükte.").into(), cx);
                    }
                    return;
                }
                let mut what: Vec<String> = programs.iter().map(|k| program_key_name(k).to_string()).collect();
                // (Ferry's three switches are one line)
                what.dedup();
                if dialogs_on {
                    what.push(t!("rustyfiles'ın Aç / Kaydet pencereleri").to_string());
                }
                let message = format!("{}\n\n• {}", t!("Bu dosya rustyfiles'ın çalıştıracağı programları da değiştiriyor. Yalnızca dosyaya güveniyorsan al:"), what.join("\n• "));
                // The question goes to the window the click came from first (issue 2635): after the file dialog closes there
                // may be no active window, and the import then ended here without asking or saying anything.
                let mut asked = None;
                for w in [Some(origin), cx.active_window(), cx.windows().first().copied()].into_iter().flatten() {
                    let message = message.clone();
                    match w.update(cx, |_, window, cx| {
                        crate::prompt::pick_rich(
                            t!("Ayarları içe aktar"),
                            message,
                            None,
                            vec![
                                (t!("Bunları da al").into(), crate::prompt::Kind::Normal),
                                (t!("Benimkiler kalsın").into(), crate::prompt::Kind::Primary),
                                (t!("İptal").into(), crate::prompt::Kind::Normal),
                            ],
                            window,
                            cx,
                        )
                    }) {
                        Ok(rx) => {
                            asked = Some(rx);
                            break;
                        }
                        Err(e) => log::warn!("import settings: the question could not be shown on a window: {e}"),
                    }
                }
                let Some(rx) = asked else {
                    log::warn!("import settings: no window could show the question so nothing was imported");
                    return;
                };
                cx.spawn(async move |cx| {
                    let take = match rx.await {
                        Ok(0) => true,
                        Ok(1) => false,
                        _ => return,
                    };
                    cx.update(|cx| {
                        if !crate::settings_transfer::apply_import(text, dialogs, take, cx) {
                            notice_on(origin, t!("Ayarları içe aktar"), t!("Ayarlar alınamadı. Ayrıntı günlükte.").into(), cx);
                        }
                    });
                })
                .detach();
            }
        });
    })
    .detach();
}

/// What the import question calls a key of [`crate::settings_transfer::PROGRAM_KEYS`].
fn program_key_name(key: &str) -> &'static str {
    match key {
        "git_path" => t!("Git programı"),
        "ide_path" => t!("Kod düzenleyici"),
        "terminal_path" => t!("Terminal"),
        "terminal_arguments" => t!("Windows Terminal bağımsız değişkenleri"),
        "quicklook_path" => t!("QuickLook program yolu"),
        "text_editor_path" => t!("Metin düzenleyici"),
        "open_rules" => t!("Dosya türlerinin açıldığı programlar"),
        "toolbar_commands" => t!("Özel komutlar"),
        "app_icon" => t!("Uygulama simgesi"),
        "background_image" => t!("Arka plan resmi"),
        "dock_start_icon" => t!("Başlat düğmesi simgesi"),
        "ferry_enabled" | "ferry_visibility" | "ferry_auto_accept_trusted" => t!("Ferry"),
        _ => t!("Tema klasörü"),
    }
}

/// The drives to pick from for the drives-to-index card (issue 736), read off the UI thread like
/// the editors are: a network drive whose server is away answers slowly. With them, the letters
/// the automatic set would index with and without hard drives, so the card can draw every drive
/// with its switch already right. Refreshed while the page is open: a drive plugged in
/// meanwhile shows up.
type DrivePick = (Vec<rf_win::drives::Drive>, Vec<String>, Vec<String>, Vec<rf_win::syncroots::SyncRoot>);

fn drive_pick(cx: &mut App) -> DrivePick {
    static PICK: parking_lot::Mutex<Option<(std::time::Instant, DrivePick)>> = parking_lot::Mutex::new(None);
    static LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let fresh = PICK.lock().as_ref().is_some_and(|(at, _)| at.elapsed() < std::time::Duration::from_secs(60));
    if !fresh && !LOOKING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        cx.spawn(async move |cx| {
            let pick = cx
                .background_executor()
                .spawn(async {
                    let drives = rf_win::drives::list_drives();
                    let letters = |roots: Vec<std::path::PathBuf>| {
                        roots.iter().filter_map(|r| r.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase().to_string())).collect::<Vec<_>>()
                    };
                    (drives, letters(rf_win::indexer::local_roots(false)), letters(rf_win::indexer::local_roots(true)), rf_win::syncroots::list())
                })
                .await;
            *PICK.lock() = Some((std::time::Instant::now(), pick));
            LOOKING.store(false, std::sync::atomic::Ordering::Relaxed);
            let _ = cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }
    PICK.lock().as_ref().map(|(_, d)| d.clone()).unwrap_or_else(|| (Vec::new(), Vec::new(), Vec::new(), Vec::new()))
}

/// The drives of the name index, one switch each (issue 736). Toggling one freezes the automatic
/// set into the list of drives to index, so a drive that appears later is not indexed unasked —
/// and a network drive (SMB share) only ever is when it was picked here.
fn index_drives_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let (drives, auto_soft, auto_hard, clouds) = drive_pick(cx);
    let auto: HashSet<String> = if s.index_hard_drives { auto_hard } else { auto_soft }.into_iter().collect();
    let mut rows = v_flex().py_1();
    // (an empty slot of a card reader is no drive to index: Windows lists it, and it has nothing in it)
    for d in drives.into_iter().filter(|d| !d.no_media) {
        let letter = d.letter.to_ascii_uppercase().to_string();
        let on = s.index_drives.iter().any(|l| l.eq_ignore_ascii_case(&letter)) || (s.index_drives.is_empty() && auto.contains(&letter));
        let (auto_at_click, letter_at_click) = (auto.iter().cloned().collect::<Vec<String>>(), letter.clone());
        rows = rows.child(
            h_flex()
                .min_h(px(40.))
                .pl(px(56.))
                .pr_4()
                .gap_3()
                .items_center()
                .child(Icon::new(if d.kind == rf_win::drives::DriveKind::Network { L::Network } else { L::HardDrive }).size(icon::SM).text_color(p.text_secondary))
                .child(div().flex_1().min_w_0().text_sm().text_ellipsis().overflow_hidden().whitespace_nowrap().child(crate::places::drive_name(&d)))
                .child(switch(
                    ElementId::Name(SharedString::from(format!("idx-drive-{letter}"))),
                    p,
                    on,
                    move |_, cx| {
                        let (auto_at_click, letter) = (auto_at_click.clone(), letter_at_click.clone());
                        settings::update(cx, |s| {
                            let mut list: Vec<String> = if s.index_drives.is_empty() { auto_at_click } else { s.index_drives.clone() };
                            if list.iter().any(|l| l.eq_ignore_ascii_case(&letter)) {
                                list.retain(|l| !l.eq_ignore_ascii_case(&letter));
                            } else {
                                list.push(letter);
                                list.sort_by_key(|l| l.to_ascii_uppercase());
                            }
                            s.index_drives = list;
                        });
                    },
                )),
        );
    }
    // the cloud sync folders (OneDrive, Proton Drive, …): their directories are reparse points
    // the walk now enters, so a folder not picked here is left out of its drive's walk like an
    // excluded folder — the switch holds either way (issue 885)
    if !clouds.is_empty() {
        rows = rows
            .child(div().h(px(1.)).bg(p.divider))
            .child(
                h_flex()
                    .min_h(px(36.))
                    .pl(px(56.))
                    .pr_4()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(L::Cloud).size(icon::SM).text_color(p.text_secondary))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(t!("Bulut klasörleri")))
                            .child(div().text_xs().text_color(p.text_secondary).child(t!("OneDrive ve benzeri bulut klasörleri buradan seçilir: seçilen klasörün kendi dizini tutulur, seçilmeyen disk taranırken atlanır."))),
                    ),
            );
        for r in clouds {
            let path = r.path.to_string_lossy().trim_end_matches('\\').to_string();
            let on = s.index_clouds.iter().any(|c| c.eq_ignore_ascii_case(&path));
            let picked = path.clone();
            rows = rows.child(
                h_flex()
                    .min_h(px(40.))
                    .pl(px(56.))
                    .pr_4()
                    .gap_3()
                    .items_center()
                    .child(Icon::new(L::Cloud).size(icon::SM).text_color(p.text_secondary))
                    .child(div().flex_1().min_w_0().text_sm().text_ellipsis().overflow_hidden().whitespace_nowrap().child(if r.name.is_empty() { path.clone() } else { r.name }))
                    .child(switch(
                        ElementId::Name(SharedString::from(format!("idx-cloud-{path}"))),
                        p,
                        on,
                        move |_, cx| {
                            let picked = picked.clone();
                            settings::update(cx, |s| {
                                if s.index_clouds.iter().any(|c| c.eq_ignore_ascii_case(&picked)) {
                                    s.index_clouds.retain(|c| !c.eq_ignore_ascii_case(&picked));
                                } else {
                                    s.index_clouds.push(picked);
                                }
                            });
                        },
                    )),
            );
        }
    }
    // the list stands under the card's words, not in the place of its control: a control keeps its own width, and the long line of
    // the cloud folders made the list wider than the card, with the switches cut off at its right end
    shell(p)
        .child(card_body(p, L::Network, t!("Dizine alınacak sürücüler").into(), Some(t!("Ağ sürücüleri (SMB paylaşımları) buradan seçilirse dizine alınır: değişiklikler izlenir ve dizin arada bir yeniden taranır. Bulut klasörleri (OneDrive ve benzeri) de buradan seçilir. Hiçbir sürücü seçilmemişse yerel diskler otomatik dizine alınır.")).map(Into::into), None))
        .child(rows)
        .into_any_element()
}

/// "Local drives' file names are kept in an index … · C:\ 2.1 million entries, 84 MB · E:\ indexing…"
fn name_index_status() -> String {
    let mut s = t!("Yerel sürücülerdeki dosya adları bir dizinde tutulur: alt klasörlerde arama milisaniyeler sürer. Dizin arka planda hazırlanır ve güncel tutulur.").to_string();
    let entries: std::collections::HashMap<PathBuf, usize> = rf_win::indexer::entries_so_far().into_iter().collect();
    let parts: Vec<String> = rf_win::indexer::status()
        .into_iter()
        .map(|(root, state, live, mem)| {
            let r = root.to_string_lossy().trim_end_matches('\\').to_string();
            match state {
                // how far the running build has got (issue 736: a drive that is building says so)
                rf_win::indexer::State::Building => {
                    let n = entries.get(&root).copied().unwrap_or(0);
                    format!("{r} {} ({} {})", t!("hazırlanıyor…"), crate::bench_view::count(n as u64), t!("öğe"))
                }
                rf_win::indexer::State::Failed => format!("{r} {}", t!("dizinlenemedi")),
                rf_win::indexer::State::Ready => {
                    t!("{root} {n} öğe, {mb} MB").replace("{root}", &r).replace("{n}", &crate::bench_view::count(live as u64)).replace("{mb}", &(mem >> 20).to_string())
                }
            }
        })
        .collect();
    if !parts.is_empty() {
        s.push_str(" · ");
        s.push_str(&parts.join(" · "));
    }
    s
}

/// The folders left out of the search index: the user's (removable) and the built-in ones.
fn index_exclusions(p: &Palette, s: &Settings) -> AnyElement {
    let mut list = v_flex().py_1();
    for (i, dir) in s.index_excluded.iter().enumerate() {
        let d = dir.clone();
        list = list.child(
            h_flex()
                .min_h(px(40.))
                .pl(px(56.))
                .pr_4()
                .gap_3()
                .items_center()
                .child(Icon::new(L::FolderX).size(icon::SM).text_color(p.text_secondary))
                .child(div().flex_1().min_w_0().text_sm().text_ellipsis().overflow_hidden().whitespace_nowrap().child(dir.clone()))
                .child(
                    div()
                        .id(("idx-excl-rm", i))
                        .p_1()
                        .rounded(theme::RADIUS_SM)
                        .hover(|st| st.bg(p.pressed))
                        .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                        .on_click(move |_, _, cx| {
                            let d = d.clone();
                            settings::update(cx, |s| s.index_excluded.retain(|e| *e != d));
                        }),
                ),
        );
    }
    let defaults = rf_win::nameindex::default_excluded_names().join(", ");
    shell(p)
        .child(
            h_flex()
                .min_h(px(48.))
                .pl(px(56.))
                .pr_4()
                .py_2()
                .gap_4()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().child(t!("Dizine alınmayan klasörler")))
                        .child(div().text_xs().text_color(p.text_secondary).child(format!(
                            "{} {defaults}, Windows. {}",
                            t!("Her zaman:"),
                            t!("Bu klasörlerin içinde arama diskte yapılır. Bir klasörü sağ tıklayıp \"Aramada dizine alma\" ile de ekleyebilirsiniz.")
                        ))),
                )
                .child(button("idx-excl-add", p, t!("Klasör ekle…"), |_, cx| {
                    // The dialog runs on the shell thread, never inside this click: its modal loop pumped the window's messages
                    // while the click still held the app, and the next one crashed it (issue 188: "click the Add Folders... Button
                    // ... crashes the App").
                    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
                    let title = t!("Dizine alınmayacak klasör").to_string();
                    rf_win::sta::run(move |owner| {
                        let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
                    });
                    cx.spawn(async move |cx| {
                        let Ok(Some(dir)) = rx.await else { return };
                        let d = dir.to_string_lossy().trim_end_matches('\\').to_string();
                        cx.update(|cx| {
                            settings::update(cx, |s| {
                                if !s.index_excluded.iter().any(|e| e.eq_ignore_ascii_case(&d)) {
                                    s.index_excluded.push(d);
                                }
                            });
                        });
                    })
                    .detach();
                })),
        )
        .when(!s.index_excluded.is_empty(), |d| d.child(div().h(px(1.)).bg(p.divider)).child(list))
        .into_any_element()
}

#[cfg(test)]
mod search_tests {
    use super::{COLLECT, COLLECT_AT, Found, matching};
    use crate::settings_nav::{Cat, Sub};
    use crate::settings::Settings;
    use crate::theme::Palette;

    #[test]
    fn settings_are_found_by_every_word_of_the_query() {
        let f = |title: &str, desc: Option<&str>, sub: Sub| Found { title: title.into(), desc: desc.map(str::to_string), sub, expander: None };
        let all = vec![
            f("Arşivleri klasör gibi aç", Some("ZIP, 7z ve tar dosyaları"), Sub::FilesArchives),
            f("Önizleme paneli", None, Sub::FilesPreview),
            f("Önizleme paneli", None, Sub::FilesPreview),
            f("İlerleme çubuğu", None, Sub::AppearanceTheme),
        ];
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles("arşiv"), vec!["Arşivleri klasör gibi aç"]);
        // a word of the description; every word must be there
        assert_eq!(titles("zip klasör"), vec!["Arşivleri klasör gibi aç"]);
        assert!(titles("zip panel").is_empty());
        // the same setting drawn twice is one result; the Turkish İ folds
        assert_eq!(titles("ÖNİZLEME"), vec!["Önizleme paneli"]);
        assert_eq!(titles("ilerleme"), vec!["İlerleme çubuğu"]);
        assert!(titles("   ").is_empty());
    }

    /// The words people ask with find the setting they mean, and every setting the list names still exists under that title.
    #[test]
    fn settings_are_found_by_the_words_people_ask_with() {
        for (title, _) in super::SEARCH_WORDS {
            assert!(crate::i18n_en::EN.iter().any(|(tr, _)| tr == title), "no setting is called {title:?} any more");
        }
        let f = |title: &str| Found { title: title.into(), desc: None, sub: Sub::AppearanceTheme, expander: None };
        let all = vec![f("Düz arka plan"), f("Simge büyütme"), f("Klasör boyutlarını hesapla"), f("Önizleme paneli")];
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles("transparent"), vec!["Düz arka plan"]);
        assert_eq!(titles("zoom"), vec!["Simge büyütme"]);
        assert_eq!(titles("folder size"), vec!["Klasör boyutlarını hesapla"]);
        assert_eq!(titles("şeffaf"), vec!["Düz arka plan"]);
    }

    /// Issue 4694: "weather" found the whole "Start, search, weather" page through its blurb, in page order, with the one weather
    /// setting at the bottom. The settings that name the words themselves come first; the page's others still follow.
    #[test]
    fn a_setting_that_names_the_words_comes_before_those_its_page_names() {
        let f = |title: &str| Found { title: title.into(), desc: None, sub: Sub::DockLeft, expander: None };
        let all = vec![f("Başlat düğmesi"), f("Arama kutusu"), f("Hava durumu şehri")];
        let titles = matching(all, "weather").into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles.first().map(String::as_str), Some("Hava durumu şehri"), "{titles:?}");
        assert_eq!(titles.len(), 3, "the page's other settings are still found: {titles:?}");
    }

    /// Issue 3448: a setting is found by the name of the sub-page it lives on, although its own title and description never
    /// spell that name ("HyperMouse" found nothing), and by the page's blurb words too.
    #[test]
    fn settings_are_found_by_the_name_of_their_page() {
        let f = |title: &str, sub: Sub| Found { title: title.into(), desc: None, sub, expander: None };
        let all = vec![f("İmleç hareket bulanıklığı", Sub::HyperMouse), f("Sallayınca imleci büyüt", Sub::HyperMouse), f("Akıcı kaydırma", Sub::Scrolling), f("Kısayollar", Sub::Shortcuts)];
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles("HyperMouse"), vec!["İmleç hareket bulanıklığı", "Sallayınca imleci büyüt"]);
        assert_eq!(titles("hyper mouse"), vec!["İmleç hareket bulanıklığı", "Sallayınca imleci büyüt"]);
        // the blurb of the page counts: its words find the page's settings
        assert!(titles("sallayınca büyüyen").contains(&"İmleç hareket bulanıklığı".to_string()));
        // "Scrolling and mouse" is the page's English name: the one setting on it is found by it and by "fare" in Turkish
        assert_eq!(titles("kaydırma ve fare"), vec!["Akıcı kaydırma"]);
        assert!(titles("mouse").contains(&"Akıcı kaydırma".to_string()));
        // a page name does not pull in settings from other pages
        assert!(!titles("HyperMouse").contains(&"Kısayollar".to_string()));
    }

    /// Pull request 1103: "Klasöre taşı" is a new row of the item menu, so its switch is off by default, and the search finds it by
    /// its name (the row is the menu's own label, translated already), and by its English name in another language (issue 381).
    #[test]
    fn the_move_to_a_folder_switch_is_off_by_default_and_found_by_its_name() {
        assert!(!Settings::default().menu.move_to);
        let both: &[&str] = &["klasöre taşı", "move to a folder", "move"];
        for (lang, queries) in [(crate::i18n::Lang::Tr, both), (crate::i18n::Lang::En, &both[1..])] {
            crate::i18n::set(lang);
            let entry = Found { title: crate::t!("Klasöre taşı").into(), desc: None, sub: Sub::ContextMenu, expander: Some("ctx") };
            for &q in queries {
                assert_eq!(matching(vec![entry.clone()], q).len(), 1, "query {q:?} missed in {lang:?}");
            }
        }
        crate::i18n::set(crate::i18n::Lang::Tr);
    }

    #[test]
    fn sidebar_rail_setting_is_searchable_by_rail_and_sidebar() {
        for lang in [crate::i18n::Lang::Tr, crate::i18n::Lang::En] {
            crate::i18n::set(lang);
            let entry = Found {
                title: crate::t!("Kenar çubuğu simge şeridi").into(),
                desc: Some(crate::t!("Açıkken kenar çubuğu dar bir simge şeridine dönüşür ve üstüne gelince açılır. Kenarını sürükleyerek de değiştirebilirsiniz.").into()),
                sub: Sub::AppearanceSidebar,
                expander: None,
            };
            for q in ["rail", "sidebar", "icon rail"] {
                assert_eq!(matching(vec![entry.clone()], q).len(), 1, "query {q:?} missed in {lang:?}");
            }
        }
        crate::i18n::set(crate::i18n::Lang::Tr);
    }

    /// Builds the Dock page the way the search does (the builders note their texts) and returns what was noted.
    fn noted_on_the_dock_page(s: &Settings, p: &Palette) -> Vec<Found> {
        COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
        COLLECT_AT.with(|a| a.set((Sub::DockGeneral, None)));
        let _ = crate::dock_page::page(p, s, None, None, None);
        COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default()
    }

    #[test]
    fn the_weather_from_position_card_stands_directly_after_the_weather_city_row() {
        crate::dock_page::while_turkish(|| {
            let p = Palette::light();
            let s = Settings { dock_enabled: true, ..Default::default() };
            let titles: Vec<String> = noted_on_the_dock_page(&s, &p).into_iter().map(|f| f.title).collect();
            let city = titles.iter().position(|t| t == "Hava durumu şehri").expect("the city row");
            assert_eq!(titles.get(city + 1).map(String::as_str), Some("Konumumu kullan"), "{titles:?}");
            // and it is in the left island's section, not after the last one: the next row after it is the middle island's first
            assert!(city + 2 < titles.len(), "the page goes on after the card: {titles:?}");
            assert_eq!(titles.iter().filter(|t| *t == "Konumumu kullan").count(), 1);
        });
    }

    /// Issue 2186: the shortcut editor's rows are made by hand, not by the card builders, so the search index never held
    /// them. Every command is found by its name and by its keys, and opens the keyboard page.
    #[test]
    fn the_shortcut_editor_commands_are_found_by_their_name_and_keys() {
        crate::i18n::set(crate::i18n::Lang::Tr);
        COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
        COLLECT_AT.with(|a| a.set((Sub::Shortcuts, None)));
        let _ = super::shortcut_grid(&Palette::light(), crate::command_palette::shortcut_entries(), None, &|_: &str| None);
        let all = COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default();
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert!(titles("kopyala").iter().any(|t| t == "Kopyala"), "a command by its name: {:?}", titles("kopyala"));
        assert!(titles("ctrl+c").iter().any(|t| t == "Kopyala"), "a command by its keys: {:?}", titles("ctrl+c"));
        assert!(all.iter().all(|f| f.sub == Sub::Shortcuts), "every row is on the keyboard page");
    }

    #[test]
    fn the_dock_page_follows_the_look_page_and_the_search_finds_every_dock_setting_on_it() {
        crate::dock_page::while_turkish(|| {
            assert_eq!(crate::settings_nav::cat_of(Sub::DockGeneral), Cat::Shell, "the Dock is in Dock and shell");
            for p in [Palette::light(), Palette::dark()] {
                // dock off (the dimmed rows) and on (the live ones): the same texts are noted either way
                for dock_enabled in [false, true] {
                    let s = Settings { dock_enabled, ..Default::default() };
                    let noted = noted_on_the_dock_page(&s, &p);
                    let entries = crate::dock_page::entries();
                    // (the weather-from-position card stands right after the weather city's row, inside the page, and notes its texts too)
                    // (and the card of the right island's own buttons, at the end of the right island's section: one more)
                    // (and the card of what our control centre shows, right under that switch: one more)
                    let extra = crate::dock::weather_card::cards(&p, &s).len() + 2;
                    assert_eq!(noted.len(), entries.len() + extra, "one card per entry, none dropped and none twice");
                    assert_eq!(noted.last().map(|f| f.title.as_str()), Some("Durum simgeleri"), "the buttons' card closes the page");
                    for e in &entries {
                        // searched by its own title, and by a word of its description, it is found and opens the Dock page
                        let hits = matching(noted.clone(), e.title);
                        // (on its island's own sub-page: the Dock's settings are split by island)
                        assert!(hits.iter().any(|f| f.title == e.title && f.sub == e.section.sub()), "{} is not found by its title on its island's page", e.field);
                        if let Some(d) = e.desc {
                            let word = d.split_whitespace().find(|w| w.chars().count() > 6).unwrap_or(d);
                            assert!(matching(noted.clone(), word).iter().any(|f| f.title == e.title), "{} is not found by `{word}`", e.field);
                        }
                    }
                    assert!(noted.iter().all(|f| matches!(f.sub, Sub::DockGeneral | Sub::DockLeft | Sub::DockMiddle | Sub::DockRight)));
                }
            }
        });
    }
}

#[cfg(test)]
mod desktop_page_tests {
    use super::{COLLECT, COLLECT_AT, Found, PAGES, Page, experimental, matching, page_title};
    use crate::settings_nav::{Cat, Sub};
    use crate::settings::Settings;
    use crate::theme::Palette;

    fn noted_on_the_desktop_page(s: &Settings, p: &Palette) -> Vec<Found> {
        COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
        COLLECT_AT.with(|a| a.set((Sub::Desktop, None)));
        let _ = crate::desktop_page::page(p, s);
        COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default()
    }

    #[test]
    fn the_desktop_page_follows_the_dock_page_and_the_search_finds_every_desktop_setting_on_it() {
        crate::dock_page::while_turkish(|| {
            assert_eq!(crate::settings_nav::cat_of(Sub::Desktop), Cat::Shell, "the desktop is in Dock and shell, beside the Dock");
            for p in [Palette::light(), Palette::dark()] {
                for dock_enabled in [false, true] {
                    let s = Settings { dock_enabled, ..Default::default() };
                    let noted = noted_on_the_desktop_page(&s, &p);
                    let entries = crate::desktop_page::entries();
                    assert_eq!(noted.len(), entries.len(), "one card per entry, none dropped and none twice");
                    for e in &entries {
                        let hits = matching(noted.clone(), e.title);
                        assert!(hits.iter().any(|f| f.title == e.title && f.sub == Sub::Desktop), "{} is not found by its title", e.field);
                    }
                }
            }
        });
    }

    #[test]
    fn the_experimental_pages_are_marked_and_the_mark_is_not_part_of_their_names() {
        crate::dock_page::while_turkish(|| {
            let exp: Vec<Page> = PAGES.iter().map(|x| x.0).filter(|p| experimental(*p)).collect();
            assert_eq!(exp, [Page::Ferry], "exactly these (the Dock and the desktop are no longer experimental)");
            for (page, _, name) in PAGES {
                let title = page_title(page, name);
                if experimental(page) {
                    assert!(title.starts_with(name) && title.ends_with("(deneysel)"), "{title}");
                    assert!(!name.contains("eney"), "the name in the list stays plain so the search and the translation find it: {name}");
                } else {
                    assert_eq!(title, name, "a page that is not experimental is not marked");
                }
            }
            // the mark and the title word have their English pair
            let en: std::collections::HashSet<&str> = crate::i18n_en::EN.iter().map(|(k, _)| *k).collect();
            assert!(en.contains("Deneysel") && en.contains("deneysel"));
            assert!(en.contains("Masaüstü"));
        });
    }

    /// The text of the function that starts with `signature`, from its opening brace to the matching closing one (string literals are
    /// skipped, so a brace inside a text does not count). The page's own braces end it, not a marker comment that may be moved.
    fn fn_body<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src.find(signature).unwrap_or_else(|| panic!("{signature} is not in the file any more"));
        let open = start + src[start..].find('{').expect("a body");
        let (mut depth, mut in_str, mut esc) = (0usize, false, false);
        for (i, c) in src[open..].char_indices() {
            if in_str {
                match (esc, c) {
                    (true, _) => esc = false,
                    (false, '\\') => esc = true,
                    (false, '"') => in_str = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &src[open..open + i + 1];
                    }
                }
                _ => {}
            }
        }
        panic!("{signature} has no closing brace");
    }

    #[test]
    fn the_body_finder_stops_at_the_functions_own_closing_brace() {
        let src = "fn a() { let s = \"}{\"; if x { y } }
fn b() { z }";
        assert_eq!(fn_body(src, "fn a("), "{ let s = \"}{\"; if x { y } }");
        assert_eq!(fn_body(src, "fn b("), "{ z }");
    }

    #[test]
    fn nothing_of_the_dock_or_the_desktop_is_on_the_developer_or_advanced_page() {
        // the pages' builders live in this file: their source must not read or write a dock_*, shell_* (but shell_submenu) or desktop_* field
        let src = include_str!("settings_view.rs");
        let dev = fn_body(src, "fn dev(p: &Palette");
        let adv = fn_body(src, "fn advanced(p: &Palette");
        // (a finder that found the wrong text would let anything through: both pages are long and are made of rows)
        assert!(dev.len() > 300 && adv.len() > 300, "{} {}", dev.len(), adv.len());
        for (name, body) in [("dev", dev), ("advanced", adv)] {
            for needle in [".dock_", ".shell_desktop", ".shell_win", ".shell_own", ".shell_tray", ".shell_hide", ".desktop_"] {
                assert!(!body.contains(needle), "{name} page still touches {needle}");
            }
        }
    }
}

#[cfg(test)]
mod hyperglass_tests {
    use super::{Hg, SLIDER_W, THUMB, slider_key, slider_value_at};
    use crate::settings::Settings;

    /// The list of pages gives way before the settings do: in a narrow pane it is a strip of icons, and the settings' column is
    /// then wide enough for a setting's words and its widest control side by side or one under the other.
    #[test]
    fn only_a_drives_root_has_a_drive_letter() {
        use std::path::Path;
        assert_eq!(super::drive_letter(Path::new(r"V:\")), Some('V'));
        assert_eq!(super::drive_letter(Path::new("c:")), Some('C'));
        assert_eq!(super::drive_letter(Path::new("D:/")), Some('D'));
        for other in [r"C:\Users", r"\\server\share", "", "C", r"1:\", r"C:\\"] {
            assert_eq!(super::drive_letter(Path::new(other)), None, "{other:?}");
        }
    }

    #[test]
    fn hiding_and_showing_a_drive_keeps_the_letters_once_and_in_order() {
        let mut s = crate::settings::Settings::default();
        super::set_drive_hidden(&mut s, 'v', true);
        super::set_drive_hidden(&mut s, 'D', true);
        super::set_drive_hidden(&mut s, 'V', true);
        assert_eq!(s.hidden_drives, ["D", "V"]);
        super::set_drive_hidden(&mut s, 'd', false);
        assert_eq!(s.hidden_drives, ["V"]);
        super::set_drive_hidden(&mut s, 'Z', false);
        super::set_drive_hidden(&mut s, '1', true);
        assert_eq!(s.hidden_drives, ["V"], "a drive that was not hidden, and what is no drive, change nothing");
        // a list written by hand is cleaned the first time it is changed
        s.hidden_drives = vec!["v:".into(), "x".into(), "V".into(), "?".into()];
        super::set_drive_hidden(&mut s, 'A', true);
        assert_eq!(s.hidden_drives, ["A", "V", "X"]);
    }

    #[test]
    fn a_colour_of_the_users_own_is_kept_as_rrggbb_or_refused_with_words() {
        assert_eq!(super::accent_answer("f7630c"), Ok("#F7630C".to_string()));
        assert_eq!(super::accent_answer(" #abc "), Ok("#AABBCC".to_string()));
        assert!(super::accent_answer("turuncu").is_err());
        assert!(super::accent_answer("").is_err());
        // every colour that is offered is a colour, and none is offered twice
        let unique: std::collections::HashSet<u32> = super::ACCENT_CHOICES.into_iter().collect();
        assert_eq!(unique.len(), super::ACCENT_CHOICES.len());
        assert!(super::ACCENT_CHOICES.iter().all(|c| *c <= 0xFF_FFFF));
    }

    #[test]
    fn a_narrow_pane_gets_the_strip_of_icons_and_a_readable_column() {
        assert!(!super::nav_is_strip(0.0), "a pane that was not measured yet gets the full list");
        assert!(super::nav_is_strip(480.0), "the narrowest window with the app's sidebar open");
        assert!(super::nav_is_strip(super::NAV_STRIP_BELOW - 1.0));
        assert!(!super::nav_is_strip(super::NAV_STRIP_BELOW));
        assert!(!super::nav_is_strip(1200.0));
        // the settings' column with the strip, in the narrowest pane the app's window allows (480): room for a list of the widest
        // kind (320) on a line of its own inside a card's padding, and for the words at their narrowest
        let column = 480.0 - super::NAV_STRIP_W - 48.0;
        assert!(column - 32.0 >= 320.0, "{column}");
        assert!(column - 32.0 >= super::WORDS_MIN + 34.0);
        // and with the full list just above the limit the column is no narrower than that
        assert!(super::NAV_STRIP_BELOW - super::NAV_W - 48.0 >= column - 16.0);
    }

    #[test]
    fn the_thumbs_travel_maps_to_0_through_100() {
        // a slider at x = 100: the thumb's centre runs from 100 + 9 to 100 + 220 - 9 (the classic round thumb), or from + 11 (the liquid one)
        for thumb in [THUMB, crate::liquid::SL_REST_W] {
            let at = |x: f32| slider_value_at(x, 100.0, SLIDER_W, thumb);
            assert_eq!(at(100.0), 0, "left of the track");
            assert_eq!(at(100.0 + thumb / 2.0), 0);
            assert_eq!(at(100.0 + SLIDER_W - thumb / 2.0), 100);
            assert_eq!(at(100.0 + SLIDER_W + 500.0), 100, "far right of the track, as a drag goes on past the end");
            assert_eq!(at(-300.0), 0);
            let mid = at(100.0 + SLIDER_W / 2.0);
            assert_eq!(mid, 50, "the middle of the track is the middle of the range");
            // the thumb drawn for a value is under the pointer that gave it
            for v in [0u8, 1, 37, 52, 99, 100] {
                let centre = 100.0 + f32::from(v) / 100.0 * (SLIDER_W - thumb) + thumb / 2.0;
                assert_eq!(at(centre), v);
            }
        }
        // the liquid thumb's drawn centre (liquid::slider_centre) is the pointer position that gives the value; it grows about its
        // centre while it is held, so the mapping always uses the resting width
        for v in 0..=100u8 {
            let centre = 100.0 + crate::liquid::slider_centre(SLIDER_W, f32::from(v) / 100.0);
            assert_eq!(slider_value_at(centre, 100.0, SLIDER_W, crate::liquid::SL_REST_W), v);
        }
        // a box too small to hold the thumb does not divide by zero
        assert_eq!(slider_value_at(5.0, 0.0, 0.0, THUMB), 0);
    }

    #[test]
    fn keys_move_a_slider_by_one_ten_or_to_an_end() {
        assert_eq!(slider_key(50, "right", false), Some(51));
        assert_eq!(slider_key(50, "up", false), Some(51));
        assert_eq!(slider_key(50, "left", false), Some(49));
        assert_eq!(slider_key(50, "down", false), Some(49));
        assert_eq!(slider_key(50, "right", true), Some(60));
        assert_eq!(slider_key(50, "left", true), Some(40));
        assert_eq!(slider_key(50, "pageup", false), Some(60));
        assert_eq!(slider_key(50, "pagedown", false), Some(40));
        assert_eq!(slider_key(50, "home", false), Some(0));
        assert_eq!(slider_key(50, "end", false), Some(100));
        // at the ends they stay (and are still taken, so the file list does not move)
        assert_eq!(slider_key(0, "left", false), Some(0));
        assert_eq!(slider_key(3, "left", true), Some(0));
        assert_eq!(slider_key(100, "right", false), Some(100));
        assert_eq!(slider_key(95, "pageup", false), Some(100));
        // a value the file had out of range counts as 100
        assert_eq!(slider_key(200, "left", false), Some(99));
        // other keys are not the slider's
        assert_eq!(slider_key(50, "a", false), None);
        assert_eq!(slider_key(50, "enter", false), None);
        assert_eq!(slider_key(50, "tab", false), None);
    }

    #[test]
    fn each_slider_reads_and_writes_its_own_setting() {
        let mut s = Settings::default();
        for (i, which) in Hg::ALL.into_iter().enumerate() {
            which.set(&mut s, 10 + i as u8);
        }
        assert_eq!([s.hg_frost, s.hg_tint, s.hg_refraction, s.hg_saturation, s.hg_surface], [10, 11, 12, 13, 14]);
        for (i, which) in Hg::ALL.into_iter().enumerate() {
            assert_eq!(which.get(&s), 10 + i as u8);
            assert_eq!(which as usize, i, "the slider id is the position on the card");
        }
        // a number out of range is cut on both sides
        Hg::Frost.set(&mut s, 250);
        assert_eq!(s.hg_frost, 100);
        s.hg_tint = 180;
        assert_eq!(Hg::Tint.get(&s), 100);
    }

    #[test]
    fn every_label_and_description_is_there() {
        for which in Hg::ALL {
            assert!(!which.title().is_empty() && !which.desc().is_empty());
        }
    }
}

#[cfg(test)]
mod font_tests {
    use super::sort_font_names;

    #[test]
    fn the_recommendation_keeps_its_family_name_and_the_default_stays_available() {
        let choices = |names: &[&str]| super::interface_fonts(names.iter().map(|s| s.to_string()).collect()).collect::<Vec<_>>();
        assert_eq!(choices(&["Inal Sans", "Arial"]), ["Inal Sans", "", "Arial"]);
        assert_eq!(choices(&["Arial"]), ["", "Arial"]);
        assert_eq!(choices(&[]), [""]);
    }

    #[test]
    fn the_built_in_font_heads_the_font_list() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(super::built_in_first(names(&["Arial", "Inal Sans", "Segoe UI"])), names(&["Inal Sans", "Arial", "Segoe UI"]));
        assert_eq!(super::built_in_first(names(&["Arial", "Segoe UI"])), names(&["Arial", "Segoe UI"]), "a list without it is left alone");
    }

    #[test]
    fn font_names_are_filtered_deduped_and_alphabetical() {
        let names = vec![
            "Tahoma".into(),
            ".SystemUIFont".into(),
            "@Yu Gothic".into(),
            "   ".into(),
            "".into(),
            "arial".into(),
            "Arial".into(),
            "Arial".into(),
            "BIZ UDGothic".into(),
            "游ゴシック".into(),
            "Consolas".into(),
            " @Vertical".into(),
        ];
        assert_eq!(
            sort_font_names(names),
            vec!["Arial", "arial", "BIZ UDGothic", "Consolas", "Tahoma", "游ゴシック"]
        );
    }
}

#[cfg(test)]
mod desc_cut_tests {
    use super::desc_cut;

    /// The visible part of a cut description, in characters.
    fn shown(text: &str) -> Option<usize> {
        desc_cut(text).map(|bytes| {
            assert!(text.is_char_boundary(bytes), "cut inside a character");
            text[..bytes].chars().count()
        })
    }

    #[test]
    fn a_long_description_is_cut_at_a_sentence_and_a_short_one_is_kept() {
        // up to 160 characters: the whole text
        assert_eq!(shown(&"x".repeat(160)), None);
        // longer, but what would be hidden is under 40 characters: the whole text too
        assert_eq!(shown(&"x".repeat(199)), None);
        // a sentence ends at the 130th character: the cut is right after its full stop
        let sentence = format!("{}. {}", "a".repeat(129), "b".repeat(169));
        assert_eq!(sentence.chars().count(), 300);
        assert_eq!(shown(&sentence), Some(130));
        // no sentence end between 120 and 160: at the last space in that range (before it)
        let words = "abcd ".repeat(60);
        assert_eq!(shown(&words), Some(159));
        // Turkish letters are more than one byte: the cut stays on a character boundary, in the range
        let turkish = "ğüşıöç ".repeat(45);
        let n = shown(&turkish).expect("315 characters are cut");
        assert!((120..=160).contains(&n), "{n}");
    }

    #[test]
    fn a_cut_after_a_full_stop_gets_no_ellipsis_and_one_inside_a_sentence_does() {
        assert_eq!(super::desc_short("One sentence. Two", 13), "One sentence.");
        assert_eq!(super::desc_short("one two three", 7), "one two…");
    }
}

#[cfg(test)]
mod placement_tests {
    /// The sub-page a setting's row lands on, read from its page function's source: the last `part_at(…, Sub::X)` before its title
    /// (`None`: before any mark, the page's own sub-page).
    fn sub_in_source(func: &str, title: &str) -> Option<String> {
        let src = include_str!("settings_view.rs");
        let start = src.find(&format!("\nfn {func}(")).unwrap_or_else(|| panic!("fn {func} is not in the file"));
        let end = src[start + 1..].find("\nfn ").map_or(src.len(), |e| start + 1 + e);
        let body = &src[start..end];
        let at = body.find(&format!("t!(\"{title}\")")).unwrap_or_else(|| panic!("{title} is not in fn {func}"));
        let before = &body[..at];
        let mark = before.rfind("part_at(")?;
        let sub = &before[mark..];
        let s = sub.find("Sub::")? + 5;
        Some(sub[s..].chars().take_while(|c| c.is_alphanumeric()).collect())
    }

    /// D1268: a result picked from the search opens its page with the query kept; typing again, or Back, shows the results.
    #[test]
    fn a_picked_result_shows_its_page_until_the_query_changes() {
        use super::shows_page;
        assert!(shows_page("", None), "no search: the page");
        assert!(!shows_page("arşiv", None), "a search: the results");
        assert!(shows_page("arşiv", Some("arşiv")), "a result picked for this query: its page");
        assert!(!shows_page("arşivler", Some("arşiv")), "the query changed since: the results again");
    }

    /// Back in Settings (review findings): from a picked result to the results; with the results themselves on screen, out of
    /// Settings (the tab's own Back), not up a level nobody sees; else up a level.
    #[test]
    fn back_goes_to_the_results_then_out_of_them_and_otherwise_up() {
        use super::{BackStep, back_step};
        use crate::settings_nav::{Cat, Place, Sub};
        let sub = Place::sub(Sub::FilesCopy);
        assert_eq!(back_step("kopya", Some("kopya"), sub), BackStep::Results);
        assert_eq!(back_step("kopya", None, sub), BackStep::Leave, "the results are on screen");
        assert_eq!(back_step("", None, sub), BackStep::To(Place::cat(Cat::Files)));
        assert_eq!(back_step("", None, Place::cat(Cat::Files)), BackStep::Leave);
        // a box cleared since a result was picked: that pick is over
        assert_eq!(super::result_for_now("", Some("kopya")), None);
        assert_eq!(super::result_for_now("kopya", Some("kopya")).as_deref(), Some("kopya"));
    }

    /// Issue 3166: Enter in the search box, or a click into it, brings the results back after a result was picked; typing and leaving
    /// the box do not.
    #[test]
    fn enter_and_a_click_in_the_search_box_show_the_results_again() {
        use rf_ui::input::InputEvent;
        assert!(super::shows_results_again(&InputEvent::PressEnter { secondary: false, shift: false }));
        assert!(super::shows_results_again(&InputEvent::Focus));
        assert!(!super::shows_results_again(&InputEvent::Change));
        assert!(!super::shows_results_again(&InputEvent::Blur));
    }

    /// The subs named in a function's marks (`part_at`, `note_as`), from its source.
    fn marked_subs(src: &str, func: &str) -> Vec<String> {
        let start = src.find(&format!("fn {func}(")).unwrap_or_else(|| panic!("fn {func}"));
        let end = src[start..].find("\n}").map_or(src.len(), |e| start + e);
        let body = &src[start..end];
        let mut out = Vec::new();
        for mark in ["part_at(", "note_as("] {
            for (i, _) in body.match_indices(mark) {
                let rest = &body[i..];
                let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
                if let Some(at) = line.find("Sub::") {
                    out.push(line[at + 5..].chars().take_while(|c| c.is_alphanumeric()).collect());
                }
            }
        }
        out
    }

    /// Nothing is lost when the pages are split: every sub-page a page's rows are marked for is one the page gives rows to
    /// (`SOURCES`; a part for a sub-page not listed there would never be drawn), and every sub-page has rows from some page.
    #[test]
    fn every_marked_row_is_drawn_and_no_sub_page_is_empty() {
        use super::{PAGES, Page, sources_of};
        use crate::settings_nav::SUBS;
        let view = include_str!("settings_view.rs");
        let dock = include_str!("dock_page.rs");
        let name = |sub: crate::settings_nav::Sub| format!("{sub:?}");
        for (func, src, page) in [
            ("general", view, Page::General),
            ("files", view, Page::Files),
            ("advanced", view, Page::Advanced),
            ("look", view, Page::Look),
            ("build_page", view, Page::Advanced),
        ] {
            let fed: Vec<String> = sources_of(page).into_iter().map(name).collect();
            for sub in marked_subs(src, func) {
                assert!(fed.contains(&sub), "fn {func} marks rows for {sub}, which {page:?} does not give rows to: they would never show");
            }
        }
        for sec in crate::dock_page::Section::ALL {
            assert!(sources_of(Page::Dock).contains(&sec.sub()), "{sec:?}");
        }
        let _ = dock;
        let fed: std::collections::HashSet<_> = PAGES.iter().flat_map(|x| sources_of(x.0)).collect();
        for info in &SUBS {
            assert!(fed.contains(&info.sub), "{:?} gets rows from no page: an empty page in the list", info.sub);
        }
    }

    #[test]
    fn a_heading_that_repeats_its_sub_page_name_is_not_drawn_and_one_that_says_more_is() {
        use super::heading_repeats;
        assert!(heading_repeats("Sağ tık menüsü", "Sağ tık menüsü"));
        assert!(heading_repeats("Ana sayfa", "Ana Sayfa"), "case does not matter");
        assert!(heading_repeats("SOL ADA", "Dock: sol ada"), "a part of the name");
        assert!(heading_repeats("Davranışlar", "Davranış"), "the name is a part of it");
        assert!(heading_repeats("Tema", "Tema ve renkler"));
        assert!(!heading_repeats("Sürücüler", "Kenar çubuğu"));
        assert!(!heading_repeats("Deneysel", "Windows ile bütünleşme"));
        assert!(!heading_repeats("Yazı", "Tema ve renkler"));
    }

    #[test]
    fn every_heading_of_the_appearance_page_lands_on_its_sub_page() {
        use super::AppearanceGroup as G;
        use crate::settings_nav::Sub;
        let want = [
            (G::Theme, Sub::AppearanceTheme),
            (G::Text, Sub::AppearanceTheme),
            (G::Window, Sub::AppearanceWindow),
            (G::Tabs, Sub::Tabs),
            (G::Toolbar, Sub::AppearanceBars),
            (G::Sidebar, Sub::AppearanceSidebar),
            (G::Files, Sub::FilesView),
            (G::Preview, Sub::FilesPreview),
            (G::Home, Sub::AppearanceHome),
        ];
        assert_eq!(want.len(), G::ALL.len());
        for (g, sub) in want {
            assert_eq!(g.sub(), sub);
            assert!(super::sources_of(super::Page::Appearance).contains(&sub), "{sub:?} is not fed by the Appearance page");
        }
    }

    #[test]
    fn the_settings_people_looked_for_elsewhere_are_on_the_sub_page_they_belong_to() {
        let on = |func: &str, title: &str| sub_in_source(func, title);
        assert_eq!(on("general", "Win+V ile rustyfiles pano geçmişini aç").as_deref(), Some("Shortcuts"));
        assert_eq!(on("general", "Win+. ile rustyfiles emoji panelini aç").as_deref(), Some("Shortcuts"));
        // Discord, Dugl: the context menu's switches are with the context menu now, not among the tabs
        assert_eq!(on("general", "Sağ tık menüsünde her zaman tüm komutlar").as_deref(), Some("ContextMenu"));
        assert_eq!(on("general", "Benzer komutlar satırın yanında düğme olarak").as_deref(), Some("ContextMenu"));
        assert_eq!(on("general", "Sekmelerde kapatma düğmesi").as_deref(), Some("Tabs"));
        assert_eq!(on("general", "Dil"), None, "the language stays on the page's own sub-page");
        assert_eq!(on("files", "Arşivleri klasör gibi aç").as_deref(), Some("FilesArchives"));
        assert_eq!(on("files", "Hızlı arama dizini").as_deref(), Some("FileSearch"));
        assert_eq!(on("files", "Boyut biçimi").as_deref(), Some("GeneralLanguage"));
        assert_eq!(on("files", "Silmeden önce onay iste").as_deref(), Some("FilesDelete"));
        assert_eq!(on("advanced", "Windows kabuğu olarak rustyfiles (deneysel)").as_deref(), Some("Integration"));
        assert_eq!(on("advanced", "Kopyaları doğrula").as_deref(), Some("FilesCopy"));
        assert_eq!(on("advanced", "Günlük dosyası").as_deref(), Some("Diagnostics"));
        assert_eq!(on("advanced", "Ayarları dışa aktar").as_deref(), Some("GeneralBackup"));
        // (review: DirectLook's window settings had landed on İçerik)
        assert_eq!(on("look", "Her zaman üstte"), None, "a window setting stays on DirectLook › Pencere");
        assert_eq!(on("look", "Videoları döngüde oynat").as_deref(), Some("LookContent"));
        assert_eq!(on("look", "Önizlenecek uzantılar").as_deref(), Some("LookTypes"));
    }

    #[test]
    fn shell_prompt_warns_when_shell_app_runtime_is_missing() {
        let with_rt = super::shell_prompt_body(true);
        let without_rt = super::shell_prompt_body(false);
        assert!(!with_rt.contains("ShellAppRuntime.exe"));
        assert!(without_rt.contains("ShellAppRuntime.exe"));
    }
}

#[cfg(test)]
mod bug_report_tests {
    #[test]
    fn the_bug_form_comes_with_the_version_and_the_setup_filled_in() {
        let setup = super::setup_line(true, 26300, "x86_64", 150, "shell mode", "Glass", "tr");
        assert_eq!(setup, "Windows 11, build 26300, x86_64, 150 %, shell mode, Glass, tr");
        let url = super::bug_report_url_with("1.3.4-beta.1 · e19b908 · 2026.12.23 05:10", &setup);
        assert!(url.starts_with("https://github.com/gelenmedya/rustyfiles/issues/new?template=bug_report.yml&version=1.3.4-beta.1%20%C2%B7%20e19b908"), "{url}");
        assert!(url.contains("&windows=Windows%2011%2C%20build%2026300%2C%20x86_64%2C%20150%20%25%2C%20shell%20mode"), "{url}");
        assert!(!url.contains(' ') && !url.contains('·'), "everything is encoded: {url}");
        assert_eq!(super::query_value("a-b_c.d~e"), "a-b_c.d~e");
    }
}
