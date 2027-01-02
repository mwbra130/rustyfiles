//! Settings page (Location::Settings), laid out like Files: a navigation column on the left,
//! one page of cards on the right. Every card is one setting: icon, title, optional
//! description, and its control (a switch, a drop-down that opens our Acrylic menu, buttons) —
//! or an expander with child settings.

use crate::settings_find::{FIND_PEAK, FIND_PULSES, FIND_PULSE_MS, find_mark_for, pulse_opacity};
use std::collections::{HashMap, HashSet};
#[cfg(not(target_os = "linux"))]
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

#[cfg(not(target_os = "linux"))]
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
#[cfg(target_os = "linux")]
use crate::fluent_menu::{self, Menu};
use crate::select_box::{Choice, select_box};
use crate::i18n::Lang;
use crate::settings::{
    self, AnimPref, BackdropPref, ClickPref, DatePref, DefaultView, DeletePref, DialogPlacement, FolderAnimPref, IconThemePref, IdePref, InactiveTabStyle, PlaceholderIconsPref,
    LayoutDirection, ProgramCommands, RendererPref, Settings, StartupPref, ThemePref,
};
use crate::settings_nav::{self as nav, Cat, Place, Sub};
use crate::t;
use crate::look::config::LookSettings;
use crate::theme::{self, Palette};
use crate::places::recent_filter::Rules;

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
#[cfg(test)]
fn page_title(page: Page, name: &str) -> String {
    if experimental(page) { format!("{name} ({})", t!("deneysel")) } else { name.to_string() }
}

/// The quiet pill next to an experimental page's name in the page list (the same for every such page).
pub(crate) fn experimental_pill(p: &Palette) -> Div {
    div().flex_shrink_0().whitespace_nowrap().px(px(6.)).py(px(1.)).rounded_full().border_1().border_color(p.border).text_size(px(10.)).text_color(p.text_secondary).child(t!("Deneysel"))
}

/// Which page is shown and which expanders are open (kept while the app runs).
struct Ui {
    /// Where Settings stands: a category and a sub-page in it (`settings_nav`).
    at: Place,
    /// The pages walked through in this visit to Settings, each with where it was scrolled to: Back returns through them.
    trail: Vec<(Place, Pixels)>,
    /// The search box's text at the last paint (Back needs to know whether the results are on screen).
    query_now: String,
    /// The query a search result was picked for: its page is shown with the query kept in the box (D1268); Back, or a change of
    /// the query, shows the results again.
    result_for: Option<String>,
    open: HashSet<&'static str>,
    /// The expanders their own switch has opened once already in this session ([`toggle_expander`]): turning the switch on opens
    /// the card the first time only, so a person who closed it again is not shown it on every turn.
    opened_by_switch: HashSet<&'static str>,
    /// The search box above the pages (made at the first draw: it needs a window).
    search: Option<Entity<rf_ui::input::InputState>>,
    /// The filter box over the shortcut list (issue 5004): made when the page is drawn, and gone when Settings or a place
    /// of it is opened.
    shortcut_box: Option<Entity<rf_ui::input::InputState>>,
    shortcut_filter: ShortcutFilter,
    /// One focus handle per HyperGlass slider (made at the first draw, kept so the arrow keys have something to be focused on).
    hg_focus: Vec<FocusHandle>,
    /// How wide the Settings pane was at its last paint, logical px (0: not painted yet). The list of pages is drawn as a strip of
    /// icons when the pane is narrow ([`nav_is_strip`]).
    pane_w: f32,
    /// The settings the search last folded ([`ranked_kept`]): kept while the pages give the same settings in the same language, so
    /// that a redraw while results are shown (a hover, a refresh) only compares the query with them.
    searched: Option<Searched>,
    /// Cached result of [`collect`] keyed by `(lang, settings::changes(), addons::CHANGES)` so search/filter renders avoid
    /// rebuilding all settings pages on every hover, scroll, or keystroke.
    /// Kept for [`COLLECTED_FOR`] at most: a few rows come from elsewhere (the terminal's profiles, the key bindings).
    collected_cache: Option<((Lang, u64, u64), std::time::Instant, std::rc::Rc<Vec<Found>>)>,
    /// The title of the row a `--settings=…#id` link named ([`open_link`]), marked at the next draw: the mark needs the window, which
    /// the link, coming from another process or the command line, does not have.
    link: Option<String>,
    /// The Overview was opened: its search box takes the keys at the next draw (design 4.10, "focused on open").
    focus_search: bool,
    /// The search's filter chip that is on (M29): with an empty box it lists what it keeps (Changed: the Changed view), with a query
    /// it narrows the results. Going to a page with an empty box takes it off.
    filter: Option<crate::settings_changed::Filter>,
    /// The Changed view for one page alone (that page's "Changed N" chip).
    filter_page: Option<Sub>,
    /// Categories currently unfolded in the left navigation tree (issue 6084): each unfolds and folds independently so opening
    /// one never collapses the ones above it and shifts the clicked row under the pointer.
    open_cats: HashSet<Cat>,
}
impl Global for Ui {}

/// The settings searched, folded once (`settings_search::Index`), and what they were made from.
struct Searched {
    lang: Lang,
    /// Every setting the pages gave, as collected (the same shared list says whether the index still holds).
    collected: std::rc::Rc<Vec<Found>>,
    /// The settings searched: each once, and only those of a page this system shows.
    kept: Vec<Found>,
    index: crate::settings_search::Index,
}

/// The pane's width under which the list of pages is a strip of icons, and the widths of the list in its two forms.
const NAV_STRIP_BELOW: f32 = 656.0;
const NAV_W: f32 = 248.0;
const NAV_STRIP_W: f32 = 60.0;

/// Where the search box is drawn: (at the top of the list of pages, in the page). It stands at the top of the list on every page,
/// so that moving between pages does not move it (the owner, 2026-12-25: on the Overview it was the page's own, and it jumped out of
/// the list and back with every click). The strip of icons has no room for it: there the Overview draws it itself.
fn search_box_places(strip: bool, sub: Option<Sub>) -> (bool, bool) {
    (!strip, strip && sub == Some(Sub::Overview))
}

/// Whether the search box is drawn anywhere on this page: in a narrow pane only the Overview has it.
fn search_box_shown(strip: bool, sub: Option<Sub>) -> bool {
    let (in_nav, in_page) = search_box_places(strip, sub);
    in_nav || in_page
}

/// Whether the list of pages is drawn as a strip of icons: the pane is narrow, and the full list (248 px) would leave the settings
/// themselves a column too thin to read (the user's pictures: the app's sidebar and this list took 464 px of a 736 px window, and the
/// settings had 200). A pane that has not been measured yet gets the full list.
pub(crate) fn nav_is_strip(pane_w: f32) -> bool {
    pane_w > 0.0 && pane_w < NAV_STRIP_BELOW
}

fn ui(cx: &mut App) -> &mut Ui {
    if !cx.has_global::<Ui>() {
        // the page shown last, kept across runs; the first time, the Overview (design 4.2, 6.14: it opened on Language every run)
        let last = cx.try_global::<Settings>().map(|s| s.settings_page.clone()).unwrap_or_default();
        let at = nav::place_from_arg(&last).place.filter(|p| p.sub.is_some_and(nav::on_this_system)).unwrap_or(Place::sub(Sub::Overview));
        let focus_search = at.sub == Some(Sub::Overview);
        cx.set_global(Ui { at, trail: Vec::new(), query_now: String::new(), result_for: None, open: HashSet::new(), opened_by_switch: HashSet::new(), search: None, shortcut_box: None, shortcut_filter: ShortcutFilter::default(), hg_focus: Vec::new(), pane_w: 0.0, searched: None, collected_cache: None, link: None, focus_search, filter: None, filter_page: None, open_cats: HashSet::from([at.cat]) });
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
    /// The row says it is experimental (its pill): the search's Experimental chip keeps it (M29).
    experimental: bool,
    /// The keys its links show now (`settings_keys`, issue 6326): "F9" finds "Text editor (F9)", whose own title says F4.
    keys: String,
    /// What can be chosen in it, by name (issue 7195: "End task" finds the card with that chip).
    choices: Vec<String>,
}

thread_local! {
    /// The names of the choices of the row that is noted next (see [`note_choices`]).
    static CHOICES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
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
    /// The window whose list of pages goes to its top at the next draw: the search box stands there ([`focus_search`]).
    static NAV_TO_TOP: std::cell::Cell<Option<WindowId>> = const { std::cell::Cell::new(None) };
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
        rf_ui::a11y::button(row, label).cursor_pointer()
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
    note_setting_marked(title, desc, false, String::new());
}

/// Notes the names of a control's choices for the search. A control is made before the row it goes into, so the names are the next
/// noted row's.
pub(crate) fn note_choices<T: Into<String>>(names: impl IntoIterator<Item = T>) {
    if collecting() {
        CHOICES.with(|c| c.borrow_mut().extend(names.into_iter().map(Into::into)));
    }
}

/// [`note_choices`] for choices drawn under their row, as boxes are: the row was noted just before.
pub(crate) fn note_choices_above<T: Into<String>>(names: impl IntoIterator<Item = T>) {
    COLLECT.with(|c| {
        if let Some(row) = c.borrow_mut().as_mut().and_then(|list| list.last_mut()) {
            row.choices.extend(names.into_iter().map(Into::into));
        }
    });
}

/// [`note_setting`] for a row that says it is experimental, or not.
fn note_setting_marked(title: &str, desc: Option<&str>, experimental: bool, keys: String) {
    COLLECT.with(|c| {
        if let Some(list) = c.borrow_mut().as_mut() {
            let (sub, expander) = COLLECT_AT.with(|a| a.get());
            let choices = CHOICES.with(|c| c.take());
            list.push(Found { title: title.to_string(), desc: desc.map(str::to_string), sub, expander, experimental, keys, choices });
        }
    });
}

/// The words a setting's page gives it for the search: the page's name and blurb, and its category's name, as shown and in
/// English (issue 3448: "HyperMouse" finds that page's settings although neither setting spells the page's name).
pub(crate) fn page_words(sub: Sub) -> String {
    let info = nav::info(sub);
    let cat = nav::CATS.iter().find(|c| c.0 == info.cat).map_or("", |c| c.2);
    let mut words: Vec<&str> = Vec::new();
    for text in [info.name, info.shown_name(), info.shown_blurb(), cat] {
        words.push(text);
        words.push(crate::i18n::t(text));
        words.extend(crate::i18n::english_of(text));
        words.extend(crate::i18n::english_of(crate::i18n::t(text)));
    }
    words.join(" ")
}

/// The settings the search reads: a setting drawn twice on a page is one, and one on a page this system leaves out (the Dock's on
/// Linux) is none.
fn kept(all: &[Found]) -> Vec<Found> {
    let mut seen = HashSet::new();
    all.iter().filter(|f| seen.insert((f.title.clone(), f.sub))).filter(|f| nav::on_this_system(f.sub)).cloned().collect()
}

/// The settings' words folded for the search, with their pages' words.
fn index_of(kept: &[Found]) -> crate::settings_search::Index {
    let docs: Vec<crate::settings_search::Doc> = kept
        .iter()
        .map(|f| crate::settings_search::Doc { title: f.title.clone(), desc: f.desc.clone().unwrap_or_default(), page: page_words(f.sub), keys: f.keys.clone(), choices: f.choices.clone() })
        .collect();
    crate::settings_search::Index::new(&docs)
}

/// The settings the search finds for `query`, best first, with how each was found (`settings_search`, design 3).
fn ranked_in(kept: &[Found], index: &crate::settings_search::Index, query: &str) -> Vec<(Found, crate::settings_search::Hit)> {
    index.search(query).into_iter().map(|h| (kept[h.index].clone(), h)).collect()
}

/// [`ranked_in`] over the settings the pages gave, folded again only when they or the language changed since the last search
/// (the window is drawn again on every hover while results are shown; folding every setting and its page's words each time was
/// work for nothing: review of M11).
fn ranked_kept(all: &std::rc::Rc<Vec<Found>>, query: &str, cx: &mut App) -> Vec<(Found, crate::settings_search::Hit)> {
    let lang = crate::i18n::active();
    let u = ui(cx);
    // The same shared list, not a deep comparison of every row on every frame.
    if !u.searched.as_ref().is_some_and(|s| s.lang == lang && std::rc::Rc::ptr_eq(&s.collected, all)) {
        let kept = kept(all);
        let index = index_of(&kept);
        u.searched = Some(Searched { lang, collected: all.clone(), kept, index });
    }
    u.searched.as_ref().map(|s| ranked_in(&s.kept, &s.index, query)).unwrap_or_default()
}

/// The search over settings folded for it alone (the tests' way).
#[cfg(test)]
fn ranked(all: &[Found], query: &str) -> Vec<(Found, crate::settings_search::Hit)> {
    let kept = kept(all);
    ranked_in(&kept, &index_of(&kept), query)
}

/// [`ranked`] without the how (the tests' view of the order).
#[cfg(test)]
fn matching(all: Vec<Found>, query: &str) -> Vec<Found> {
    ranked(&all, query).into_iter().map(|(f, _)| f).collect()
}

/// The small count after a category's name in the list while results are shown.
fn count_pill(p: &Palette, n: usize) -> Div {
    div().flex_shrink_0().whitespace_nowrap().px(px(6.)).py(px(1.)).rounded_full().bg(p.selection).text_size(px(10.)).text_color(p.text_secondary).child(n.to_string())
}

/// A text with the query's words in semibold (no colour: colour stays for links and the accent, design 3.7).
fn marked_text(text: &str, query: &str) -> StyledText {
    let bold = HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let marks: Vec<(std::ops::Range<usize>, HighlightStyle)> = crate::settings_search::marks(text, query).into_iter().map(|r| (r, bold)).collect();
    StyledText::new(SharedString::from(text.to_string())).with_highlights(marks)
}

/// Opens the page of a setting found, at its row (marked for a moment: issue 126), its expander open, the query kept in the box so
/// that Back shows the results again (D1268).
fn open_found(f: &Found, query: &str, window: &mut Window, cx: &mut App) {
    open_place(Place::sub(f.sub), cx);
    if let Some(k) = f.expander {
        ui(cx).open.insert(k);
    }
    mark_found(f.title.clone(), window, cx);
    ui(cx).result_for = Some(query.to_string());
    window.refresh();
}

/// The search's results (design 3.7): by page, in the order of each page's best result, each page under its path and with at
/// most five results, the rest a click away; the results that hold all but one word apart at the end. Each result shows the
/// query's words in semibold and, when its title does not hold them, why it is there.
fn result_rows(p: &Palette, s: &Settings, found: Vec<(Found, crate::settings_search::Hit)>, query: &str) -> Vec<AnyElement> {
    use crate::settings_search::{Tier, Why, groups};
    let keys: Vec<(Sub, bool)> = found.iter().map(|(f, h)| (f.sub, h.tier == Tier::Partly)).collect();
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut partly_said = false;
    for (gi, g) in groups(&keys).into_iter().enumerate() {
        if g.partly && !std::mem::replace(&mut partly_said, true) {
            rows.push(section(p, t!("Kısmen eşleşenler")));
        }
        rows.push(typography::CAPTION.apply(div()).pt_2().px_1().text_color(p.text_secondary).child(path_text(g.key)).into_any_element());
        for &i in &g.rows {
            let (f, hit) = &found[i];
            let why = match &hit.why {
                Why::Problem(line) if !line.is_empty() => Some(crate::i18n::t(line).to_string()),
                Why::Word(w) => Some(t!("‘{x}’ ile eşleşiyor").replace("{x}", w)),
                Why::Choice(name) => Some(t!("Seçenek: ‘{x}’").replace("{x}", name)),
                // (for two versions after the rename, design 4.14; the old name still finds it after that)
                Why::OldName(name) if crate::settings_spec::trail_shown(env!("CARGO_PKG_VERSION"), crate::settings_spec::RENAMED_UNTIL) => Some(t!("Eski adı: ‘{x}’").replace("{x}", name)),
                _ => None,
            };
            let (target, q) = (f.clone(), query.to_string());
            rows.push(
                rf_ui::a11y::list_item(shell(p).id(("set-found", i)), crate::settings_keys::title_now(&f.title, s), false)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.pressed))
                    .on_click(move |_, window, cx| open_found(&target, &q, window, cx))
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
                                    .child(div().min_w_0().whitespace_normal().text_sm().child(marked_text(&crate::settings_keys::title_now(&f.title, s), query)))
                                    .children(f.desc.as_deref().map(|d| div().min_w_0().whitespace_normal().text_xs().text_color(p.text_secondary).child(marked_text(&crate::settings_keys::desc_now(&f.title, d, s), query))))
                                    .children(why.map(|w| div().min_w_0().whitespace_normal().text_xs().italic().text_color(p.text_secondary).child(w))),
                            )
                            .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)),
                    )
                    .into_any_element(),
            );
        }
        if let (true, Some(first)) = (g.more > 0, g.first_hidden) {
            let (target, q) = (found[first].0.clone(), query.to_string());
            rows.push(
                rf_ui::a11y::button(div().id(("set-found-more", gi)), t!("Bu sayfada {n} ayar daha").replace("{n}", &g.more.to_string()))
                    .px_1()
                    .py_1()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .hover(|s| s.text_color(p.text))
                    .on_click(move |_, window, cx| open_found(&target, &q, window, cx))
                    .child(t!("Bu sayfada {n} ayar daha").replace("{n}", &g.more.to_string()))
                    .into_any_element(),
            );
        }
    }
    rows
}

/// What the search shows when nothing matches (design 3.7): says so, offers the three titles nearest the query, a way to ask on
/// Discord, and Windows' own settings that match it (the catalogue the Dock's search reads, `settings_rows`).
fn no_results(p: &Palette, s: &Settings, all: &[Found], query: &str) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = vec![div().pt_4().pb_2().text_sm().text_color(p.text_secondary).child(t!("‘{x}’ ile eşleşen ayar yok.").replace("{x}", query)).into_any_element()];
    let mut seen = HashSet::new();
    let all: Vec<&Found> = all.iter().filter(|f| seen.insert((f.title.clone(), f.sub))).filter(|f| nav::on_this_system(f.sub)).collect();
    let docs: Vec<crate::settings_search::Doc> = all.iter().map(|f| crate::settings_search::Doc { title: f.title.clone(), ..Default::default() }).collect();
    let near = crate::settings_search::nearest(&docs, query, 3);
    if !near.is_empty() {
        rows.push(typography::CAPTION.apply(div()).px_1().text_color(p.text_secondary).child(t!("Bunu mu demek istediniz?")).into_any_element());
        for (n, i) in near.into_iter().enumerate() {
            let (target, q) = ((*all[i]).clone(), query.to_string());
            rows.push(
                rf_ui::a11y::list_item(shell(p).id(("set-near", n)), crate::settings_keys::title_now(&all[i].title, s), false)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.pressed))
                    .on_click(move |_, window, cx| open_found(&target, &q, window, cx))
                    .child(
                        h_flex()
                            .min_h(px(44.))
                            .px_4()
                            .py_2()
                            .gap_4()
                            .items_center()
                            .child(words_and_place(p, div().whitespace_normal().text_sm().child(crate::settings_keys::title_now(&all[i].title, s)), all[i].sub)),
                    )
                    .into_any_element(),
            );
        }
    }
    rows.push(link_row(p, "set-found-discord", L::Users, t!("Discord'da sorun"), None, |_, _| open_url(DISCORD_URL)));
    // (Windows' catalogue is read once in the background: until then there is nothing to show, and the next keystroke has it)
    let windows: Vec<crate::quick_search::Item> = crate::settings_rows::find(&crate::quick_search::ParsedQuery::new(crate::quick_search::fold(query)), &|_| 0).into_iter().take(3).collect();
    if windows.is_empty() {
        crate::settings_rows::warm();
    } else {
        rows.push(section(p, &t!("Windows ayarlarında: ‘{x}’").replace("{x}", query)));
        for (n, item) in windows.into_iter().enumerate() {
            let crate::quick_search::Target::Setting { launch, .. } = item.target.clone() else { continue };
            let id: &'static str = ["set-win-0", "set-win-1", "set-win-2"][n];
            rows.push(link_row(p, id, L::Settings, &item.title, (!item.detail.is_empty()).then_some(item.detail.as_str()), move |_, _| {
                let launch = launch.clone();
                // (Windows starts what it opens on its own time: off this thread)
                std::thread::spawn(move || {
                    if let Err(e) = crate::settings_rows::open(&launch) {
                        log::warn!("settings search: could not open a Windows setting: {e:#}");
                    }
                });
            }));
        }
    }
    rows
}

/// Cached [`collect`]: rebuilds all settings pages only when the language, settings, or installed add-ons changed.
fn collect_cached(p: &Palette, s: &Settings, cx: &mut App) -> std::rc::Rc<Vec<Found>> {
    let key = (crate::i18n::active(), crate::settings::changes(), crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed));
    if let Some((cached_key, at, cached)) = &ui(cx).collected_cache
        && *cached_key == key
        && at.elapsed() < COLLECTED_FOR
    {
        return cached.clone();
    }
    let all = std::rc::Rc::new(collect(p, s, cx));
    ui(cx).collected_cache = Some((key, std::time::Instant::now(), all.clone()));
    all
}

const COLLECTED_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// Something a page looked up in the background arrived (which add-ons are installed): the search lists the rows again.
pub(crate) fn pages_changed(cx: &mut App) {
    ui(cx).collected_cache = None;
}

/// Every setting of every page: the pages are built once with the builders noting their texts.
fn collect(p: &Palette, s: &Settings, cx: &mut App) -> Vec<Found> {
    COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
    CHOICES.with(|c| c.borrow_mut().clear());
    // every old page once: its marks say which sub-page each row is noted under
    // (a page that gives no rows any more, the speed test's, would only be found twice)
    for (page, _, _) in PAGES.iter().filter(|x| !sources_of(x.0).is_empty()) {
        let _ = page_parts(*page, p, s, cx);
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
        CHOICES.with(|c| c.borrow_mut().clear());
    }
}

/// The old pages that give rows to sub-pages, and to which (in the order a sub-page shows rows from several pages). A page not in
/// the list gives all its rows to its own sub-page (`nav::from_old`).
const SOURCES: &[(Page, &[Sub])] = &[
    (Page::General, &[Sub::GeneralLanguage, Sub::TabsOpening, Sub::GeneralStartup, Sub::Tabs, Sub::ContextMenu, Sub::TwinPane, Sub::Scrolling, Sub::HyperMouse, Sub::GeneralSeasonal]),
    (Page::Actions, &[Sub::Shortcuts, Sub::ShortcutsGlobal]),
    (Page::Files, &[Sub::FilesView, Sub::FilesBehaviour, Sub::AppearanceBars, Sub::FilesDelete, Sub::FilesArchives, Sub::FilesCopy, Sub::FileSearch, Sub::GeneralLanguage, Sub::FilesSizes, Sub::AppearanceSidebar, Sub::Aliases]),
    (Page::Appearance, &[Sub::AppearanceTheme, Sub::AppearanceGlass, Sub::AppearanceText, Sub::AppearanceWindow, Sub::Tabs, Sub::AppearanceBars, Sub::AppearanceSidebar, Sub::FilesView, Sub::FilesPreview, Sub::AppearanceHome]),
    (Page::Advanced, &[Sub::FilesArchives, Sub::GeneralBackup, Sub::WindowsStartup, Sub::FilesCopy, Sub::FilesDelete, Sub::Performance, Sub::WindowsExplorer, Sub::Admin, Sub::WindowsDialogs, Sub::Diagnostics, Sub::Developer, Sub::Privacy]),
    (Page::Look, &[Sub::LookWindow, Sub::LookContent]),
    // (nothing: the speed test's cards come with Diagnostics' other rows from Page::Advanced; from here too they showed twice,
    // Discord, Mystic, 2026-12-25)
    (Page::Speed, &[]),
    // (About's update rows went to System › Updates, its help rows to Help and tips: design 1.11 and 1.12, M21)
    (Page::About, &[Sub::About, Sub::Updates, Sub::GeneralStartup]),
    // (each installed add-on's settings on a page of its own, after the store: design 1.10, M23)
    (Page::Addons, &[Sub::Addons, Sub::AddonHyperDownload, Sub::AddonHyperTask, Sub::AddonInalterm, Sub::AddonHypersnip, Sub::AddonHyperdrive]),
    (Page::Dock, &[Sub::DockGeneral, Sub::DockLook, Sub::AppearanceGlass, Sub::DockLeft, Sub::DockMiddle, Sub::DockAltTab, Sub::DockRight]),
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
            let s = &*crate::dock_page::as_the_dock_is(s);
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
            part_at(v.len(), Sub::Privacy);
            v.extend(privacy(p, s, cx));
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
#[cfg(test)]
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

/// What the `#id` of an address starts with when it names an add-on of the store: `addons#addon:hypersnip`.
pub const ADDON_ID: &str = "addon:";

/// Opens what a `--settings=<address>#<id>` argument names (design 4.13): the row's own page when the id names a known row (its
/// title is marked at the next draw), else the address's page; `--settings=` alone leaves Settings where it was last (4.2).
pub fn open_link(arg: &str, cx: &mut App) {
    // an add-on's card (a link on rustyfiles.com)
    if let Some(id) = nav::place_from_arg(arg).id.as_deref().and_then(|id| id.strip_prefix(ADDON_ID)) {
        crate::addons_page::show_card(id, cx);
    }
    let (place, title) = link_place(arg);
    if let Some(place) = place {
        open_place(place, cx);
    }
    ui(cx).link = title;
}

/// Where a `--settings=` argument goes and the title of the row to mark there, without opening it (what [`open_link`] does).
fn link_place(arg: &str) -> (Option<Place>, Option<String>) {
    let target = nav::place_from_arg(arg);
    match target.id.as_deref().and_then(row_of_id) {
        // an id names one row: its page wins, as the page part may already name the page the row moves to (design 5.1)
        Some((sub, title)) => (Some(Place::sub(sub)), title),
        // (an unknown id: the page without a mark)
        None => (target.place, None),
    }
}

/// The row an address's `#id` names: the sub-page that draws it today and its title as drawn. From the Dock's and the desktop's
/// tables, then the labels the page resets name (`settings_spec::LABELS`) on the first sub-page whose reset lists the field. An id
/// that is none of these (a setting with no label yet, a misspelt one) is `None`.
pub(crate) fn row_of_id(id: &str) -> Option<(Sub, Option<String>)> {
    // (the speed test is a part of Diagnostics, design 4.13: its page, unmarked)
    if id == "action:speed_test" {
        return Some((Sub::Diagnostics, None));
    }
    if let Some(e) = crate::dock_page::entries().into_iter().find(|e| e.field == id) {
        return Some((e.section.sub(), Some(e.title.to_string())));
    }
    if let Some(e) = crate::desktop_page::entries().into_iter().find(|e| e.field == id) {
        return Some((Sub::Desktop, Some(e.title.to_string())));
    }
    let (_, title, _) = crate::settings_spec::LABELS.iter().find(|(f, ..)| *f == id)?;
    let sub = crate::settings_reset::sub_of_field(id)?;
    Some((sub, Some(crate::i18n::t(title).to_string())))
}

/// Marks the row a link named ([`open_link`]), at the first draw after it. The search's notes say where that title is drawn and in
/// which expander: a field two pages reset is marked where its row is, and a row in a closed expander gets the expander opened.
fn mark_link(p: &Palette, window: &mut Window, cx: &mut App) {
    let Some(title) = ui(cx).link.take() else {
        return;
    };
    let s = cx.global::<Settings>().clone();
    let found: Vec<Found> = collect(p, &s, cx).into_iter().filter(|f| f.title == title).collect();
    let at = ui(cx).at;
    if let Some(f) = found.iter().find(|f| Some(f.sub) == at.sub).or(found.first()) {
        open_place(Place::sub(f.sub), cx);
        if let Some(k) = f.expander {
            ui(cx).open.insert(k);
        }
    }
    mark_found(title, window, cx);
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

/// Opens a place of Settings. A category opens its first sub-page (there is no list of cards, design 6.5).
/// Puts a filter chip on or takes it off (M29); `page`: the Changed view of that page alone.
pub(crate) fn set_filter(filter: Option<crate::settings_changed::Filter>, page: Option<Sub>, cx: &mut App) {
    let u = ui(cx);
    u.filter = filter;
    u.filter_page = filter.and(page);
    u.result_for = None;
    PAGE_SCROLL.with(|s| {
        if let Some(scroll) = s.borrow().as_ref() {
            scroll.set_offset(Point::default());
        }
    });
}

pub fn open_place(place: Place, cx: &mut App) {
    let from = (ui(cx).at, PAGE_SCROLL.with(|s| s.borrow().as_ref().map_or(px(0.), |s| s.offset().y)));
    show_place(place, cx);
    let u = ui(cx);
    if u.at != from.0 {
        remember(&mut u.trail, from);
    }
}

/// Keeps a page left for another one, for Back; the oldest is let go of in a very long visit.
fn remember(trail: &mut Vec<(Place, Pixels)>, page: (Place, Pixels)) {
    const KEPT: usize = 64;
    if trail.len() == KEPT {
        trail.remove(0);
    }
    trail.push(page);
}

/// [`open_place`] without the step in Back's trail (Back itself).
fn show_place(place: Place, cx: &mut App) {
    // (a page opened with no query in the box leaves a chip's list: with a query the chip stays, so Back finds the same results)
    if ui(cx).query_now.is_empty() {
        let u = ui(cx);
        u.filter = None;
        u.filter_page = None;
    }
    let place = match place.sub {
        // (a page this system leaves out, asked for by `--settings=dock` or a notice: its category instead)
        Some(sub) if !nav::on_this_system(sub) && !waits_for_addons(sub, cx) => Place::cat(place.cat),
        None => Place::cat(place.cat),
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
        ui(cx).focus_search = place.sub == Some(Sub::Overview);
        // (kept across runs, design 4.2: written after this draw, as the open may come from inside one)
        if let Some(addr) = place.sub.map(address_of) {
            if cx.try_global::<Settings>().is_some_and(|s| s.settings_page != addr) {
                cx.defer(move |cx| settings::update(cx, |s| s.settings_page = addr));
            }
        }
    }
    ui(cx).at = place;
    // Unfold the destination category without collapsing any other open category (issue 6084).
    ui(cx).open_cats.insert(place.cat);
    // The shortcut list is whole again whenever a page is opened: a command picked from the search has its row there, whatever its
    // filter box held (issue 5004).
    ui(cx).shortcut_box = None;
}

/// A tab goes to Settings (not one that shows it already and comes to the front): the shortcut list is whole again. The box is
/// also made anew for this window: the one it was made in may be closed.
pub(crate) fn entered(cx: &mut App) {
    ui(cx).shortcut_box = None;
    // (Back in Settings goes through the pages of this visit, then out of it)
    ui(cx).trail.clear();
    let how = cx.try_global::<Settings>().map(|s| s.settings_sections).unwrap_or_default();
    let u = ui(cx);
    if let Some(open) = sections_on_open(how, u.at.cat) {
        u.open_cats = open;
    }
    // (an add-on installed on the last visit stands with the installed ones now)
    crate::addons_page::start_addon_order(cx);
}

/// The sections of the list that stand open when Settings is opened on a page of `at`; `None`: as they were left (discussion 8375).
fn sections_on_open(how: crate::settings::SettingsSections, at: Cat) -> Option<HashSet<Cat>> {
    use crate::settings::SettingsSections::*;
    match how {
        Remember => None,
        Collapsed => Some(HashSet::from([at])),
        Expanded => Some(nav::CATS.iter().map(|c| c.0).collect()),
    }
}

/// The address `--settings=` takes for a sub-page: its page's in the new layout (design 4.13), else its old pair.
fn address_of(sub: Sub) -> String {
    crate::settings_spec::Page::ALL
        .iter()
        .find(|p| nav::drawn_on(**p) == sub)
        .map_or_else(|| format!("{}/{}", nav::arg_of_cat(nav::cat_of(sub)), nav::arg_of(sub)), |p| p.address().to_string())
}

/// An add-on's page asked for before it is known which add-ons are installed (`--settings=addons/<id>` at the start, a what's-new
/// card before Settings was drawn): kept, and that read started. `render` leaves it for the store if the add-on is not there.
fn waits_for_addons(sub: Sub, cx: &mut App) -> bool {
    let waits = crate::addons_page::id_of_page(sub).is_some() && !crate::addons_page::pages_known();
    if waits {
        crate::addons_page::watch_pages(cx);
    }
    waits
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
    /// To the page before this one (it went to the category's first page, from its top: reported in the 1.3.5 beta).
    Before,
    /// Out of Settings: the tab's own Back (the results themselves are on screen, or no page was before this one).
    Leave,
}

fn back_step(query: &str, result_for: Option<&str>, walked: bool) -> BackStep {
    if !query.is_empty() {
        // a picked result's page, or the results (another page behind them would be a Back nobody sees: review)
        return if result_for == Some(query) { BackStep::Results } else { BackStep::Leave };
    }
    if walked { BackStep::Before } else { BackStep::Leave }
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

/// The search key (Ctrl+F) in Settings: its own search box takes the keyboard, not the toolbar's, which looks for files (issue 6634).
/// What is in the box is selected, so that typing replaces it. A page without the box (a narrow pane) gives way to the Overview,
/// which draws it; Back returns to that page while the box is empty.
pub(crate) fn focus_search(window: &mut Window, cx: &mut App) {
    let strip = nav_is_strip(ui(cx).pane_w);
    if !search_box_shown(strip, ui(cx).at.sub) {
        open_place(Place::sub(Sub::Overview), cx);
    }
    // (a result was picked: its results again, as with a click into the box. The box tells of its focus only in the window it was made in)
    if ui(cx).result_for.is_some() {
        show_results(cx);
    }
    // (the box scrolls with what it stands in: scrolled away, it would take the keys unseen)
    if strip {
        PAGE_SCROLL.with(|s| {
            if let Some(scroll) = s.borrow().as_ref() {
                scroll.set_offset(Point::default());
            }
        });
    } else {
        NAV_TO_TOP.with(|w| w.set(Some(window.window_handle().window_id())));
    }
    match ui(cx).search.clone() {
        Some(search) => search.update(cx, |st, cx| {
            st.focus(window, cx);
            st.select_all(window, cx);
        }),
        // (Settings was not drawn yet: at its first draw)
        None => ui(cx).focus_search = true,
    }
    window.refresh();
}

/// Whether the search box still has this window's keyboard though the place shown does not draw it: Back left its page, or the window
/// became too narrow for it. No shortcut would work until a click, so the workspace takes the keyboard back.
pub(crate) fn search_box_gone(shown: &rf_core::Location, window: &Window, cx: &App) -> bool {
    let Some(u) = cx.try_global::<Ui>() else { return false };
    let drawn = matches!(shown, rf_core::Location::Settings) && search_box_shown(nav_is_strip(u.pane_w), u.at.sub);
    !drawn && u.search.as_ref().is_some_and(|s| s.focus_handle(cx).is_focused(window))
}

/// Whether what happened in the search box asks for the results again: Enter, or the box being clicked into (typing does it already:
/// a changed query is no picked one).
fn shows_results_again(ev: &rf_ui::input::InputEvent) -> bool {
    use rf_ui::input::InputEvent;
    matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Focus)
}

/// Whether [`go_up`] has somewhere to go (for the Back button's look).
pub(crate) fn can_go_back(cx: &App) -> bool {
    cx.try_global::<Ui>().is_some_and(|u| back_step(&u.query_now, u.result_for.as_deref(), !u.trail.is_empty()) != BackStep::Leave)
}

/// Back in Settings (the tab's Back, Alt+Left, the mouse's back button): from a page opened from the search back to its results;
/// else to the page before this one, where it was scrolled to. False when the tab's own Back is to go on.
pub fn go_up(cx: &mut App) -> bool {
    let step = { let u = ui(cx); back_step(&u.query_now, u.result_for.as_deref(), !u.trail.is_empty()) };
    match step {
        BackStep::Results => show_results(cx),
        BackStep::Before => {
            let Some((place, y)) = ui(cx).trail.pop() else { return false };
            show_place(place, cx);
            PAGE_SCROLL.with(|s| {
                if let Some(scroll) = s.borrow().as_ref() {
                    scroll.set_offset(point(px(0.), y));
                }
            });
        }
        BackStep::Leave => return false,
    }
    true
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
        rf_ui::a11y::switch(h_flex().id(id), if on { t!("Açık") } else { t!("Kapalı") }, on, true)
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
        // (the box is as wide as the longer of the two words: if it changed with the switch, the words beside the control would wrap
        // anew and the row would jump. The other word is there for its width only: unseen, and no height)
        .child(
            v_flex()
                .items_end()
                .text_sm()
                .text_color(p.text_secondary)
                .whitespace_nowrap()
                .child(if on { t!("Açık") } else { t!("Kapalı") })
                .child(div().h(px(0.)).overflow_hidden().invisible().child(if on { t!("Kapalı") } else { t!("Açık") })),
        )
        .child(track)
        .into_any_element()
}

/// Switch bound to a boolean setting.
pub(crate) fn sw(id: &'static str, p: &Palette, on: bool, set: fn(&mut Settings, bool)) -> AnyElement {
    let drawn = settings::changes();
    switch(id, p, on, move |_, cx| settings::flip(cx, drawn, on, set))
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

/// [`dropdown`] that also runs `then` with the value picked, before it is written: a list that heads an expander opens the card
/// with it, as [`toggle_expander`]'s switch does (the new tab's "Seçtiğim klasör" brings up its folder row).
pub(crate) fn dropdown_then<T: Copy + PartialEq + 'static>(id: &'static str, p: &Palette, current: T, options: Vec<(T, String)>, set: fn(&mut Settings, T), then: impl Fn(T, &mut App) + Copy + 'static) -> AnyElement {
    note_choices(options.iter().map(|(_, l)| l.as_str()));
    let label = options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_default();
    select_box(id, p, label, move |_| {
        options
            .iter()
            .map(|(v, l)| {
                let v = *v;
                Choice::new(l.clone(), v == current, move |_, cx| {
                    then(v, cx);
                    settings::update(cx, |s| set(s, v));
                })
            })
            .collect()
    })
}

pub(crate) fn dropdown_with_disabled<T: Copy + PartialEq + 'static>(
    id: &'static str,
    p: &Palette,
    current: T,
    options: Vec<(T, String)>,
    is_disabled: impl Fn(T) -> bool + Copy + 'static,
    set: fn(&mut Settings, T),
) -> AnyElement {
    note_choices(options.iter().map(|(_, l)| l.as_str()));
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
    let label: SharedString = label.into();
    rf_ui::a11y::button(div().id(id), label.clone())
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
        .child(label)
        .on_click(move |_, window, cx| run(window, cx))
        .into_any_element()
}

pub(crate) fn icon_button(id: impl Into<ElementId>, p: &Palette, icon: L, tip: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let tip: SharedString = tip.into();
    let dark = p.dark;
    let base = rf_ui::a11y::button(div().id(id), tip.clone())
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

/// The words of a row that leads to another page, and where that page is: the place stands at the right end, and goes under the words
/// when the row is too narrow for both.
///
/// WHY: the place kept its width and the words were what gave way, so in a narrow window a title stood letter under letter, as the
/// cards' titles did ([`WORDS_MIN`]). The place is never wider than the row: in some languages it alone is longer than that.
fn words_and_place(p: &Palette, words: Div, to: Sub) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .gap_x_4()
        .gap_y(space::XXS)
        .items_center()
        .child(words.flex_1().min_w(px(WORDS_MIN)))
        .child(div().flex_shrink_0().max_w_full().text_xs().text_color(p.text_secondary).child(path_text(to)))
}

pub(crate) fn card_body(p: &Palette, icon: L, title: SharedString, desc: Option<SharedString>, control: Option<AnyElement>) -> Div {
    card_body_marked(p, icon, title, false, desc, control)
}

/// [`card_body`], with the "Experimental" pill after the title when `experimental` (an add-on that says so in `addons.json`).
pub(crate) fn card_body_marked(p: &Palette, icon: L, title: SharedString, experimental: bool, desc: Option<SharedString>, control: Option<AnyElement>) -> Div {
    note_setting_marked(&title, desc.as_deref(), experimental, String::new());
    card_body_linked(p, icon, title.clone(), title, Vec::new(), experimental, desc, control)
}

/// [`card_body_marked`] with the title written as `shown` and `links` after it (`key_card`, which notes the setting for the search
/// itself). The row is marked by `title`.
#[allow(clippy::too_many_arguments)]
fn card_body_linked(p: &Palette, icon: L, title: SharedString, shown: SharedString, links: Vec<AnyElement>, experimental: bool, desc: Option<SharedString>, control: Option<AnyElement>) -> Div {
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
                                // (links that do not fit beside the title go under it, together, rather than press it into a column)
                                .when(!links.is_empty(), |r| r.flex_wrap())
                                // (the title wraps inside the words' room: a long one, as the dock's ignored-apps row has, otherwise
                                // stands on one line under the control and off the card, issue 3554)
                                // (a link stands right after the words: there the title takes only the room it needs)
                                .child(typography::BODY.apply(div()).when(!crate::i18n::active().is_rtl() && links.is_empty(), |d| d.flex_1()).when(!links.is_empty(), |d| d.max_w_full()).min_w_0().whitespace_normal().child(shown))
                                .when(!links.is_empty(), |r| r.child(h_flex().gap_2().flex_wrap().max_w_full().children(links)))
                                // (a setting the running version added or renamed, design 4.3, M31: the Overview lists them)
                                .when(crate::settings_overview::is_new_title(&title), |r| r.child(div().flex_shrink_0().size(px(6.)).rounded_full().bg(p.accent)))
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

/// A [`card`] whose text is steps to follow: all of it stands under the row, none of it behind "More" (Discord 2026-12-28: someone
/// pressed the browser's button and never saw what to do next). A line break begins a new line.
pub(crate) fn steps_card(p: &Palette, icon: L, title: &str, steps: &str, control: AnyElement) -> AnyElement {
    note_setting(title, Some(steps));
    let title = SharedString::from(title.to_string());
    let lines = steps.lines().map(|l| div().whitespace_normal().child(l.to_string()));
    shell(p)
        .child(card_body_linked(p, icon, title.clone(), title, Vec::new(), false, None, Some(control)))
        .child(v_flex().px(space::LG).pb(space::MD).gap(space::XXS).text_sm().text_color(p.text_secondary).children(lines))
        .into_any_element()
}

/// The row of a setting whose text names the key of a command (`settings_keys`, issue 6326): the key the command has now stands
/// after the title and leads to the command's row on the Shortcuts page.
fn key_card(p: &Palette, s: &Settings, icon: L, title: &str, desc: Option<&str>, control: AnyElement) -> AnyElement {
    use crate::settings_keys::{desc_now, links_of, title_now, without_bracket};
    let links = links_of(title, s);
    // (the search has the texts as they are written, since their English is looked up by them, and the keys of now beside them)
    let keys: Vec<&str> = links.iter().filter_map(|l| l.keys.as_deref()).collect();
    note_setting_marked(title, desc, false, keys.join(" "));
    // (a title that ends with the key in brackets has the link in their place)
    let shown = without_bracket(title).map_or_else(|| title_now(title, s), str::to_string);
    let desc = desc.map(|d| desc_now(title, d, s));
    let links = links.into_iter().map(|l| key_link(p, title, l)).collect();
    shell(p)
        .child(card_body_linked(p, icon, title.to_string().into(), shown.into(), links, false, desc.map(Into::into), Some(control)))
        .into_any_element()
}

/// The keys a command has now, as a link: a click opens Shortcuts in rustyfiles with the command's row marked (it does not record).
fn key_link(p: &Palette, title: &str, link: crate::settings_keys::Link) -> AnyElement {
    let label = link.label;
    let shown: SharedString = link.keys.map_or_else(|| t!("Kısayol yok").into(), Into::into);
    let tip = format!("{}: {label}", path_text(Sub::Shortcuts));
    rf_ui::a11y::link(div().id(SharedString::from(format!("set-key-{}-{title}", link.action))), shown.clone())
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py_0p5()
        .rounded(px(4.))
        .border_1()
        .border_color(p.border)
        .text_xs()
        .text_color(if link.own { p.accent } else { p.text_secondary })
        .cursor_pointer()
        .tab_index(0)
        .hover(|d| d.bg(p.pressed))
        .child(shown)
        .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
        .on_click(move |_, window, cx| {
            open_place(Place::sub(Sub::Shortcuts), cx);
            mark_found(label.to_string(), window, cx);
            window.refresh();
        })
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
    let body = expander_head(key, p, icon, title, desc, control, open);
    // (a search looks inside closed expanders too)
    let kids = if open || collecting() { Some(expander_kids(key, children)) } else { None };
    shell(p).child(body).when_some(kids.filter(|_| open), |d, kids| d.child(div().h(px(1.)).bg(p.divider)).child(v_flex().py_1().children(kids))).into_any_element()
}

/// The header of an expander: its row, with the control (if any) and the chevron at the right.
fn expander_head(key: &'static str, p: &Palette, icon: L, title: &str, desc: Option<&str>, control: Option<AnyElement>, open: bool) -> Stateful<Div> {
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
    rf_ui::a11y::toggle_button(div().id(SharedString::from(format!("exp-head-{key}"))), title.to_string(), open)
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
        .child(card_body(p, icon, title.to_string().into(), desc.map(|d| d.to_string().into()), Some(header_control)))
}

/// An expander's children, made with the search noting them as inside it (a pick opens it).
fn expander_kids<T>(key: &'static str, children: impl FnOnce() -> T) -> T {
    let at = COLLECT_AT.with(|a| a.get());
    COLLECT_AT.with(|a| a.set((at.0, Some(key))));
    let kids = children();
    COLLECT_AT.with(|a| a.set(at));
    kids
}

/// "How it works" under the row it is about, as at the Dock switch: closed until someone asks, then the steps to try, in their order. `open` is
/// `ui(cx).open.contains(key)`, read by the caller (an expander's rows are made without `cx`).
fn how_it_works(p: &Palette, key: &'static str, open: bool, steps: Vec<SharedString>) -> AnyElement {
    let head = rf_ui::a11y::toggle_button(h_flex().id(SharedString::from(format!("how-{key}"))), t!("Nasıl çalışır?"), open)
        .gap_1()
        .items_center()
        .cursor_pointer()
        .text_color(p.accent)
        .hover(|d| d.opacity(0.8))
        .child(typography::CAPTION.apply(div()).child(t!("Nasıl çalışır?")))
        .child(Icon::new(if open { L::ChevronUp } else { L::ChevronDown }).size(icon::XS))
        .on_click(move |_, window, cx| {
            let u = ui(cx);
            if !u.open.remove(key) {
                u.open.insert(key);
            }
            window.refresh();
        });
    let lines = steps.into_iter().enumerate().map(|(i, step)| {
        let line = typography::CAPTION.apply(h_flex()).gap_2().items_start().text_color(p.text_secondary);
        line.child(div().w(px(16.)).flex_shrink_0().child(format!("{}.", i + 1))).child(div().flex_1().min_w_0().whitespace_normal().child(step))
    });
    v_flex().pl(px(56.)).pr_4().pb_3().gap_1().child(h_flex().child(head)).when(open, |d| d.children(lines)).into_any_element()
}

/// A child row of a [`toggle_expander`] or a [`need_expander`].
pub(crate) struct Kid {
    row: AnyElement,
    /// Whether it does anything only while the parent is on: dimmed and closed to clicks while the parent is off. False for a row
    /// that works either way, and for the one that works the other way round ("Files that start with a dot" only matters while
    /// hidden items are not shown: it dims itself, [`inert_with_line`]).
    needs_parent: bool,
}

impl Kid {
    /// A child that does something only while its parent is on (most of them).
    pub(crate) fn of(row: AnyElement) -> Self {
        Self { row, needs_parent: true }
    }

    /// A child that works whatever the parent says.
    pub(crate) fn free(row: AnyElement) -> Self {
        Self { row, needs_parent: false }
    }
}

/// A row that does nothing with the current settings, drawn so (design 4.4 and 4.5): at the Dock page's 0.55, under a cover that
/// takes its clicks. It is still on the page, where the search sends people and where its reset reaches it; it only cannot be
/// changed by mistake while it would not do anything.
pub(crate) fn inert_row(row: AnyElement) -> AnyElement {
    div()
        .relative()
        // The cover stops the mouse only: Tab still reaches a control under it (GPUI has no way for a parent to take its children
        // out of the tab order), and Enter / Space would flip it. So the keys a control takes are kept from it here, in the capture
        // phase, before the control's own listeners run. Tab and the shortcuts are actions, matched before these listeners, so
        // focus can still move on and away.
        .capture_key_down(|e, _, cx| {
            if control_key(&e.keystroke) {
                cx.stop_propagation();
            }
        })
        .capture_key_up(|e, _, cx| {
            if control_key(&e.keystroke) {
                cx.stop_propagation();
            }
        })
        .child(div().opacity(0.55).child(row))
        // (the wheel goes through it: the page stopped scrolling while the pointer was over such a row, issue 7480)
        .child(div().absolute().top_0().left_0().size_full().block_mouse_except_scroll())
        .into_any_element()
}

/// The keys that change a focused control of a row: Enter and Space click it, the arrows and Home / End / Page Up / Down step a
/// slider or a list.
fn control_key(k: &Keystroke) -> bool {
    matches!(k.key.as_str(), "enter" | "space" | "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown")
}

/// The line that says what a row (or the rows under it) waits for, with a button that turns it on (design 4.4 and 4.5): `label`
/// is the button's ("Turn on", or "Select" for a choice). `indent` lines it up with the texts of the rows it is about: 56 px in an
/// expander, 50 under a card.
pub(crate) fn turn_on_line(p: &Palette, id: impl Into<ElementId>, indent: f32, text: impl Into<SharedString>, label: &str, turn_on: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    h_flex()
        .pl(px(indent))
        .pr_4()
        .py_2()
        .gap_x_3()
        .gap_y_1()
        .items_center()
        .flex_wrap()
        .child(typography::CAPTION.apply(div()).flex_1().min_w(px(WORDS_MIN)).whitespace_normal().text_color(p.text_secondary).child(text.into()))
        .child(button(id, p, label.to_string(), turn_on))
        .into_any_element()
}

/// A row that waits for the switch `title` names: as it is while that one is on; else dimmed and closed to clicks, with the line
/// "Turn on ‘title’ to use this." and a button that does it, under it (a page hero's rows, and the lists that were an expander's
/// children: one level only; design 1.0, F9).
pub(crate) fn needs_on(p: &Palette, id: impl Into<ElementId>, met: bool, title: &str, row: AnyElement, turn_on: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    if met {
        return row;
    }
    let text = t!("Bunu kullanmak için önce “{x}” ayarını açın.").replace("{x}", title);
    v_flex().child(inert_row(row)).child(turn_on_line(p, id, 50., text, t!("Şimdi aç"), turn_on)).into_any_element()
}

/// A row that does nothing for another reason than a switch to turn on, with the one line that says why under it (no button).
/// `indent` as [`turn_on_line`]'s.
pub(crate) fn inert_with_line(p: &Palette, indent: f32, text: impl Into<SharedString>, row: AnyElement) -> AnyElement {
    v_flex().child(inert_row(row)).child(div().pl(px(indent)).pr_4().pb_2().child(typography::CAPTION.apply(div()).whitespace_normal().text_color(p.text_secondary).child(text.into()))).into_any_element()
}

/// The line over the children of an expander whose switch is off: "Turn on ‘X’ to use these."
fn turn_on_to_use(title: &str) -> String {
    t!("Bunları kullanmak için önce “{x}” ayarını açın.").replace("{x}", title)
}

/// Opens the expander `key` the first time in this session that its switch is turned on (design 4.4), so the person sees what came
/// with it; turning it off leaves the card as it is.
fn open_once(key: &'static str, cx: &mut App) {
    let u = ui(cx);
    if u.opened_by_switch.insert(key) {
        u.open.insert(key);
    }
}

/// An expander whose header holds the switch of the setting its children belong to (design 4.4, pattern B). The switch writes
/// `set`; the rest of the header opens and closes the card (issue 392). The children are always built: the search finds them and
/// the page shows them whatever the switch says (they were left out while it was off, so a person looking for one did not find
/// it). With the switch off and the card opened by hand, the children that need it are dimmed under one line that says so, with a
/// button that turns it on. Turning the switch on opens the card once in a session.
#[allow(clippy::too_many_arguments)]
pub(crate) fn toggle_expander(key: &'static str, p: &Palette, icon: L, title: &str, desc: Option<&str>, on: bool, set: fn(&mut Settings, bool), children: impl FnOnce() -> Vec<Kid>, cx: &mut App) -> AnyElement {
    let drawn = settings::changes();
    let control = switch(SharedString::from(format!("exp-sw-{key}")), p, on, move |_, cx| {
        if !on {
            open_once(key, cx);
        }
        settings::flip(cx, drawn, on, set);
    });
    let line = turn_on_to_use(title);
    need_expander(key, p, icon, title, desc, control, on, line, t!("Şimdi aç"), move |_, cx| settings::update(cx, |s| set(s, true)), children, cx)
}

/// [`toggle_expander`] for a parent that is not a switch: `control` is the header's control (a list), `met` whether the children
/// apply with its value, `line` what to choose for them, and `turn_on` what the line's button (`label`) sets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn need_expander(
    key: &'static str,
    p: &Palette,
    icon: L,
    title: &str,
    desc: Option<&str>,
    control: AnyElement,
    met: bool,
    line: String,
    label: &str,
    turn_on: impl Fn(&mut Window, &mut App) + 'static,
    children: impl FnOnce() -> Vec<Kid>,
    cx: &mut App,
) -> AnyElement {
    let open = ui(cx).open.contains(key);
    let body = expander_head(key, p, icon, title, desc, Some(control), open);
    let kids = expander_kids(key, children);
    if !open {
        return shell(p).child(body).into_any_element();
    }
    let mut rows = Vec::with_capacity(kids.len() + 1);
    if !met && kids.iter().any(|k| k.needs_parent) {
        rows.push(turn_on_line(p, SharedString::from(format!("exp-on-{key}")), 56., line, label, turn_on));
    }
    rows.extend(kids.into_iter().map(|k| if !met && k.needs_parent { inert_row(k.row) } else { k.row }));
    shell(p).child(body).child(div().h(px(1.)).bg(p.divider)).child(v_flex().py_1().children(rows)).into_any_element()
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
        "rotateleft" => L::RotateCcwSquare,
        "rotateright" => L::RotateCwSquare,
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
        "organize" => L::WandSparkles,
        // (as in the View menu, `ctx_menu::layout_items`)
        "viewdetails" => L::List,
        "viewlist" => L::TextAlignJustify,
        "viewcards" => L::LayoutList,
        "viewgrid" => L::LayoutGrid,
        "viewphotos" => L::Images,
        "viewcolumns" => L::Columns3,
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
    group_heading(p, title)
}

/// A group's heading, drawn whatever the page is called ([`section`] leaves out one that repeats the page's name).
fn group_heading(p: &Palette, title: &str) -> AnyElement {
    typography::LABEL.apply(div()).pt_5().pb(space::XS).text_color(p.text).child(title.to_string()).into_any_element()
}

fn link_row(p: &Palette, id: &'static str, icon: L, title: &str, desc: Option<&str>, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    rf_ui::a11y::list_item(shell(p).id(id), title.to_string(), false)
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

/// The title of a page, with "(experimental)" after it where the whole page is.
fn shown_title(sub: Sub) -> String {
    let name = crate::i18n::t(nav::info(sub).shown_name());
    if experimental_sub(sub) { format!("{name} ({})", t!("deneysel")) } else { name.to_string() }
}

/// The one line under a page's title that says what is on it.
fn page_blurb(p: &Palette, text: &'static str) -> AnyElement {
    div()
        .min_w_0()
        .pb(space::SM)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_sm()
        .text_color(p.text_secondary)
        .child(crate::i18n::t(text))
        .into_any_element()
}

/// `lens_owner`: this page owns the window's settings lens (see `FolderView::lens_owner`); only then is the selected entry glass.
pub fn render(p: &Palette, window: &mut Window, cx: &mut App, lens_owner: bool, scroll: &ScrollHandle) -> AnyElement {
    use rf_ui::input::InputState;
    mark_link(p, window, cx);
    // (which add-ons have a page: read again off this thread when one was installed or removed)
    crate::addons_page::watch_pages(cx);
    // (an add-on's page kept until that was read, or one whose add-on was removed meanwhile: the category, as `open_place` does
    // with a page this system leaves out)
    if let Some(sub) = ui(cx).at.sub.filter(|&sub| crate::addons_page::id_of_page(sub).is_some()) {
        if crate::addons_page::pages_known() && !nav::on_this_system(sub) {
            let cat = ui(cx).at.cat;
            open_place(Place::cat(cat), cx);
        }
    }
    let at = ui(cx).at;
    let page = at.sub.and_then(old_page_of);
    PAGE_SCROLL.with(|h| *h.borrow_mut() = Some(scroll.clone()));
    if page == Some(Page::Addons) {
        // (the store's theme search is an input, which needs the window)
        crate::addons_page::ensure_search(window, cx);
    }
    if at.sub == Some(Sub::Shortcuts) && ui(cx).shortcut_box.is_none() {
        // (the shortcut list's filter box is an input too)
        let e = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ada veya tuşa göre filtrele")));
        cx.observe(&e, |_, cx| cx.refresh_windows()).detach();
        ui(cx).shortcut_box = Some(e);
    }
    let s = cx.global::<Settings>().clone();
    // (what changed since the last draw goes into the Overview's "Recently changed")
    crate::settings_overview::note_changes(&s, cx);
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
    if std::mem::take(&mut ui(cx).focus_search) {
        search.update(cx, |st, cx| st.focus(window, cx));
    }
    let query = search.read(cx).value().trim().to_string();
    // where the box stands is settled before the list of pages is drawn: while results are shown, the list says how many each
    // category holds and dims the others (design 3.7)
    {
        let u = ui(cx);
        u.result_for = result_for_now(&query, u.result_for.as_deref());
        u.query_now = query.clone();
    }
    // (a filter chip with an empty box is a list of its own, M29: the Changed view, or every new, experimental or admin setting)
    let (filter, filter_page) = (ui(cx).filter, ui(cx).filter_page);
    let page_shown = shows_page(&query, ui(cx).result_for.as_deref()) && !(query.is_empty() && filter.is_some());
    // a query of one letter, or of little words and verbs only ("how do i", "turn off"), shows nothing (design 3.2, 3.7): no
    // results, no "no setting matches", and no category dimmed from the first key pressed
    let searchable = crate::settings_search::is_searchable(&query);
    let results = (!page_shown && (searchable || filter.is_some())).then(|| {
        let all = collect_cached(p, &s, cx);
        let found = if searchable { ranked_kept(&all, &query, cx) } else { kept(&all).into_iter().enumerate().map(|(i, f)| (f, crate::settings_search::Hit::listed(i))).collect() };
        let found = match filter {
            Some(f) => {
                let titled = crate::settings_changed::titled(f, &s, &crate::look::config::get(cx).clone(), filter_page);
                found.into_iter().filter(|(x, _)| crate::settings_changed::keeps(f, x.sub, &x.title, x.experimental || experimental_sub(x.sub), titled.as_ref())).collect()
            }
            None => found,
        };
        (all, found)
    });
    // (one page's own Changed list says nothing about the other categories: none is counted or dimmed for it, issue 6083)
    let page_changed = filter_page.filter(|_| !page_shown && !searchable && filter == Some(crate::settings_changed::Filter::Changed));
    let counts: Option<HashMap<nav::Cat, usize>> = results.as_ref().filter(|_| page_changed.is_none()).map(|(_, found)| {
        let mut m = HashMap::new();
        for (f, _) in found {
            *m.entry(nav::cat_of(f.sub)).or_insert(0) += 1;
        }
        m
    });
    // In a narrow pane the list of pages is a strip of icons (each with its name as a tip), so that the settings keep a readable
    // width; the title and the search box are the full list's.
    let strip = nav_is_strip(ui(cx).pane_w);
    let pane_w = ui(cx).pane_w;
    crate::settings_cards::set_page_width(if pane_w <= 0. { 0. } else { (pane_w - if strip { NAV_STRIP_W } else { NAV_W }).min(980.) });
    let nav_scroll = window.use_keyed_state("settings-nav-scroll", cx, |_, _| ScrollHandle::new()).read(cx).clone();
    if NAV_TO_TOP.with(|w| w.get()) == Some(window.window_handle().window_id()) {
        NAV_TO_TOP.with(|w| w.set(None));
        nav_scroll.set_offset(Point::default());
    }
    // (scrolls: the 13 entries need more than the 420 px the window may be as low as)
    let mut nav = v_flex().id("settings-nav").w(px(if strip { NAV_STRIP_W } else { NAV_W })).flex_shrink_0().h_full().overflow_y_scroll().track_scroll(&nav_scroll).px_3();
    // (no gap between the rows, or the pointer moving from one to the next is over neither: each row's hit area takes half of the
    // 2 px on either side. What stands above them gives the first row's half back, so that nothing moves)
    nav = if strip { nav.pt(rems(1.1875)) } else { nav.pt_5() };
    let (box_in_nav, box_in_page) = search_box_places(strip, at.sub);
    // (none of what stands in the list shrinks: the list scrolls instead. A category that unfolds many pages, Files, made the list
    // taller than the window, and the search box and the rows were pressed lower; the owner, 2026-12-25)
    if !strip {
        nav = nav.child(typography::TITLE.apply(div()).flex_shrink_0().px(space::SM).pb(space::MD).child(t!("Ayarlar")));
    }
    if box_in_nav {
        nav = nav.child(crate::text_menu::search(&search, p).flex_shrink_0().mt_0p5().mb(rems(0.5625)));
    }
    // Over glass the selected entry is a lens the engine draws behind the scene (slot 1): no fill and no accent bar, a probe that
    // reports the row's place on every paint instead. The page is only built for the active tab; the workspace names the one pane that
    // owns the lens and takes the lens out when no pane does.
    let lens = lens_owner && crate::glass::shown(crate::look::window::hwnd_of(window));
    let lens_moving = lens && crate::glass::lens_phase(crate::look::window::hwnd_of(window), crate::glass::SLOT_SETTINGS) != crate::glass::LensPhase::Rest;
    // (the row is drawn inside its hit area, so its hover comes from the area: the nearest group of this name is its own)
    let nav_row = |selected: bool, key: u64, h: f32| {
        h_flex()
            .h(px(h))
            .flex_shrink_0()
            .gap_3()
            .items_center()
            .relative()
            .rounded(if lens { crate::glass::row_radius(h) } else { theme::RADIUS_SM })
            .text_sm()
            .when(selected && !lens, |d| d.bg(p.selection).child(theme::selection_pill(p)))
            .when(selected && lens_moving, |d| d.child(crate::glass::lens_stand_in(p.dark, h)))
            .when(selected && lens, |d| d.child(crate::glass::lens_probe(crate::glass::SLOT_SETTINGS, key)))
            .when(!selected, |d| d.group_hover("set-nav-row", |s| s.bg(p.hover)))
    };
    // The list is a tree (design 4.2, decided 6.5): the open category unfolds its pages under it, so a page is one click from the
    // list and the category's list of cards is no longer a level of its own to go through. A category of one page has no pages
    // under it, and the strip of icons has no room for them (its pages are pills under the page's title instead).
    enum NavRow {
        Cat(usize, Cat, L, &'static str),
        Page(&'static nav::SubInfo),
    }
    // (a category with no sub-page ready yet is not listed: the pages are moved into their places one by one)
    let open_cats = ui(cx).open_cats.clone();
    let cats: Vec<_> = nav::CATS.iter().copied().filter(|c| !nav::subs(c.0).is_empty()).collect();
    let mut rows: Vec<NavRow> = Vec::new();
    for (i, (cat, icon, label)) in cats.into_iter().enumerate() {
        rows.push(NavRow::Cat(i, cat, icon, label));
        let pages = nav::subs(cat);
        if open_cats.contains(&cat) && !strip && pages.len() > 1 {
            rows.extend(pages.into_iter().map(NavRow::Page));
        }
    }
    let count = rows.len();
    for (k, entry) in rows.into_iter().enumerate() {
        let (row, place, tip, nav_name, nav_selected, nav_expanded) = match entry {
            NavRow::Cat(i, cat, icon, label) => {
                let open = cat == at.cat;
                let has_pages = nav::subs(cat).len() > 1;
                let unfolded = open_cats.contains(&cat);
                // (selected itself when no page of it is visible under it to carry the selection)
                let selected = open && (strip || !has_pages || !unfolded);
                // (while results are shown: how many are in this category, and a category with none dimmed, still a click away)
                let hits = counts.as_ref().map(|c| c.get(&cat).copied().unwrap_or(0));
                let dim = hits == Some(0);
                // (each kind of row its own key: a bare index hashes like the `Sub` of that discriminant, and the lens took a
                // category row and a page row with the same key for one row scrolled, showing its stand-in instead of sliding)
                let row = nav_row(selected, crate::glass::key_of(&("cat", i)), 36.)
                    .when(!strip, |d| d.px_3())
                    .when(strip, |d| d.justify_center())
                    .child(Icon::new(icon).size(icon::MD).text_color(if open { p.accent } else if dim { p.text_tertiary } else { p.text_secondary }))
                    .when(!strip, |d| {
                        // (the pill never shrinks; a long page name gives way, with "…": the Russian pill was cut, a Discord report)
                        d.child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().when(dim, |d| d.text_color(p.text_tertiary)).child(crate::i18n::t(label)))
                                .when_some(hits.filter(|n| *n > 0), |d, n| d.child(count_pill(p, n))),
                        )
                        .when(has_pages, |d| {
                            let chevron_hover = p.pressed;
                            d.child(
                                rf_ui::a11y::toggle_button(div().id(("set-nav-fold", i)), crate::i18n::t(label), unfolded)
                                    .flex_shrink_0()
                                    // (nearer to the name and to the edge than the row's own spacing: "rustyfiles and Windows" was cut)
                                    .ml(px(-8.))
                                    .mr(px(-6.))
                                    .size(px(22.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(theme::RADIUS_SM)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(chevron_hover))
                                    .child(Icon::new(if unfolded { L::ChevronDown } else { L::ChevronRight }).size(icon::XS).text_color(p.text_tertiary))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        let cats = &mut ui(cx).open_cats;
                                        if !cats.remove(&cat) {
                                            cats.insert(cat);
                                        }
                                        window.refresh();
                                    }),
                            )
                        })
                    });
                (row, Place::cat(cat), strip.then_some(label), crate::i18n::t(label), selected, has_pages.then_some(unfolded))
            }
            NavRow::Page(info) => {
                let sub = info.sub;
                // (indented 28 px past the category's own padding, no icon: design 4.2)
                let row = nav_row(at.sub == Some(sub), crate::glass::key_of(&("page", sub)), 32.)
                    .pl(px(40.))
                    .pr_3()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(if at.sub == Some(sub) { p.text } else { p.text_secondary }).child(crate::i18n::t(info.shown_name())))
                            .when(experimental_sub(sub), |d| d.child(experimental_pill(p))),
                    );
                (row, Place::sub(sub), None, crate::i18n::t(info.shown_name()), at.sub == Some(sub), None)
            }
        };
        nav = nav.child(
            rf_ui::a11y::tree_item(v_flex().id(("set-nav", k)), nav_name, nav_selected, nav_expanded)
                .flex_shrink_0()
                .group("set-nav-row")
                // (none under the last row: the list would scroll 1 px further)
                .pt(rems(0.0625))
                .when(k + 1 < count, |d| d.pb(rems(0.0625)))
                .when_some(tip, |d, label| {
                    d.tooltip(move |_, cx| rf_ui::tooltip::label(crate::i18n::t(label), cx))
                })
                .on_click({
                    let search = search.clone();
                    move |_, window, cx| {
                        open_place(place, cx);
                        ui(cx).result_for = None;
                        // (a page picked by hand ends the search)
                        search.update(cx, |s, cx| s.set_value("", window, cx));
                        window.refresh();
                    }
                })
                .child(row),
        );
    }
    // (Ferry's page on screen shows this PC to everyone while it is: `ferry::page_seen`)
    if page_shown && page == Some(Page::Ferry) {
        crate::ferry::page_seen(window.window_handle(), cx);
    }
    let cat_name = nav::CATS.iter().find(|c| c.0 == at.cat).map(|c| crate::i18n::t(c.2)).unwrap_or_default();
    let mut path: Option<AnyElement> = None;
    let mut blurb: Option<AnyElement> = None;
    let mut title_chip: Option<AnyElement> = None;
    let (title, body): (String, Vec<AnyElement>) = if page_shown {
        match at.sub {
            // (a category with no sub-page on this system: the list does not show it, so nothing asks for it but an old link)
            None => (cat_name.to_string(), Vec::new()),
            Some(sub) => {
                let info = nav::info(sub);
                // the path on top, when the category has several pages (design 4.2: a click opens its first page)
                if nav::subs(at.cat).len() > 1 {
                    path = Some(path_row(p, at.cat, cat_name));
                }
                let title = shown_title(sub);
                // the one line of what is on the page, under its title (design 4.2): the card that showed it went with the card lists
                blurb = Some(page_blurb(p, info.shown_blurb()));
                let mut body = Vec::new();
                // the strip of icons lists no pages: the open category's are pills under the title instead (design 4.2)
                if strip && nav::subs(at.cat).len() > 1 {
                    body.push(page_pills(p, at));
                }
                // (where the page's settings stood before, for one version, design 4.14, M31)
                if let Some(line) = crate::settings_spec::moved_line(sub) {
                    body.push(typography::CAPTION.apply(div()).pb(space::SM).text_color(p.text_secondary).child(line).into_any_element());
                }
                // (the page's own "Changed N" sits at the right of its title so it never pushes rows down, issue 6083)
                if sub != Sub::Overview {
                    title_chip = crate::settings_changed::page_chip(p, &s, &crate::look::config::get(cx).clone(), sub, false);
                }
                if sub == Sub::Overview {
                    // (no setting of its own: nothing to relate or to reset, design 4.10)
                    if box_in_page {
                        body.push(crate::text_menu::search(&search, p).w_full().into_any_element());
                    }
                    // (the search's filter chips, M29: here too, so the lists they make are a click away without typing)
                    body.push(crate::settings_changed::chips(p, None, None));
                    body.extend(crate::settings_overview::page(p, &s, cx));
                } else {
                    body.extend(build_sub(sub, p, &s, cx));
                    body.extend(related_rows(p, sub));
                    // every sub-page carries its own reset (issue 2143); a page with nothing of its own (tags, organizer,
                    // speed) still gets it, and the confirmation says there is nothing to do
                    body.push(reset_card(p, sub));
                }
                (title, body)
            }
        }
    } else {
        let (all, found) = results.unwrap_or_default();
        let mut rows: Vec<AnyElement> = if box_in_page { vec![crate::text_menu::search(&search, p).w_full().into_any_element()] } else { Vec::new() };
        if let Some(sub) = page_changed {
            // The page filtered in place: its path, title and line stay, so its chip stays under the pointer that clicked it, and
            // the Overview's filter bar does not take its place (issue 6083).
            let cat = nav::cat_of(sub);
            if nav::subs(cat).len() > 1 {
                let name = nav::CATS.iter().find(|c| c.0 == cat).map(|c| crate::i18n::t(c.2)).unwrap_or_default();
                path = Some(path_row(p, cat, name));
            }
            blurb = Some(page_blurb(p, nav::info(sub).shown_blurb()));
            title_chip = crate::settings_changed::page_chip(p, &s, &crate::look::config::get(cx).clone(), sub, true);
        } else if searchable || filter.is_some() {
            rows.push(crate::settings_changed::chips(p, filter, filter_page));
        }
        rows.extend(if !searchable && filter == Some(crate::settings_changed::Filter::Changed) {
            // (the Changed view, design 4.6: each row with its value, its default and its own reset)
            crate::settings_changed::view(p, &s, &crate::look::config::get(cx).clone(), filter_page)
        } else if !searchable && filter.is_none() {
            Vec::new()
        } else if found.is_empty() && searchable {
            no_results(p, &s, &all, &query)
        } else if found.is_empty() {
            vec![div().pt_4().px_1().text_sm().text_color(p.text_secondary).child(t!("Burada gösterilecek ayar yok.")).into_any_element()]
        } else {
            result_rows(p, &s, found, &query)
        });
        let title = match (page_changed, filter) {
            (Some(sub), _) => shown_title(sub),
            (None, Some(f)) if !searchable => f.heading_on(filter_page),
            _ => t!("Arama sonuçları").to_string(),
        };
        (title, rows)
    };
    h_flex()
        .size_full()
        .relative()
        // (the pane's own width, measured at paint: the form of the list and the choice cards go by it)
        .child(
            canvas(
                move |bounds, _, cx| {
                    let w = f32::from(bounds.size.width);
                    let u = ui(cx);
                    if (u.pane_w - w).abs() > 0.5 {
                        u.pane_w = w;
                        // (the choice cards share the page's width too, so every change of it draws the pane once more. After this
                        // paint: a window that is being drawn does not take a request to be drawn again)
                        cx.defer(|cx| cx.refresh_windows());
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .child(
            // (the same scrollbar as the page's: with no wheel to turn, nothing showed that the list goes on)
            div().relative().flex_shrink_0().h_full().child(nav).child(Scrollbar::vertical("settings-nav-scrollbar", &nav_scroll, ScrollbarMode::Always)),
        )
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
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .pb(space::SM)
                                        .child(typography::TITLE.apply(div()).min_w_0().when(crate::i18n::active().is_rtl(), |d| d.flex()).child(title))
                                        .children(title_chip),
                                )
                                .children(blurb)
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
            rf_ui::a11y::list_item(shell(p).id(("settings-related", i)), shown, false)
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
                        .child(words_and_place(p, div().text_sm().child(shown), to))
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
    // DirectLook's pages reset its own file too (design 1.7, M19); read now, as its page does: DirectLook may have written it
    let look_changed = if crate::settings_reset::look_fields_on(sub).is_empty() { Vec::new() } else { crate::settings_reset::look_changed_on(&LookSettings::load(), sub) };
    let count = changed.len() + look_changed.len();
    let message = if count == 0 {
        format!(
            "{}\n\n{}",
            t!("Bu sayfada varsayılanından farklı bir ayar yok; yapılacak bir şey yok."),
            t!("Dönüş dilinize, etiketlerinize, sık kullanılanlarınıza ve sekmelerinize dokunmaz.")
        )
    } else {
        // (the changed rows by their labels, "now → default", design 4.6: the count alone did not say what a reset would undo)
        let page = crate::i18n::t(nav::info(sub).shown_name());
        let all: Vec<&'static str> = changed.iter().chain(look_changed.iter()).copied().collect();
        let lines: Vec<String> = crate::settings_spec::reset_lines(&s, &all, page).into_iter().map(|l| format!("• {l}")).collect();
        format!(
            "{}\n{}\n\n{}",
            t!("Şunlar varsayılanlarına dönecek:"),
            lines.join("\n"),
            t!("Diğer sayfaların ayarları, diliniz, etiketleriniz, sık kullanılanlarınız ve sekmeleriniz aynen kalır. Birkaç ayar ancak yeniden başlatılınca etkili olur; rustyfiles bunu sorar.")
        )
    };
    crate::prompt::show(
        t!("Bu sayfayı sıfırla"),
        Some(message),
        None,
        vec![
            Button::new(t!("Sıfırla"), if count == 0 { Kind::Normal } else { Kind::Danger }, move |_, window, cx| {
                let was = crate::settings_risky::win_key_on(cx);
                if count > 0 {
                    crate::settings::update(cx, |s| crate::settings_reset::reset_fields(s, sub));
                }
                // (the Windows key's default is on: a reset that brings it back asks as its switch does, design 4.9; deferred, it
                // opens once this dialog has gone)
                crate::settings_risky::ask_if_win_key_turned_on(was, window, cx);
                if !look_changed.is_empty() {
                    reset_look_page(sub, cx);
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

/// The pages whose settings are in DirectLook's own file.
const LOOK_PAGES: [Sub; 2] = [Sub::LookWindow, Sub::LookContent];

/// A DirectLook page's reset of `directlook.toml`, the way its switches write it (DirectLook reloads). The system-wide switch also
/// keeps DirectLook's start with Windows: a reset that turns it off takes that away too, as the switch does.
fn reset_look_page(sub: Sub, cx: &mut App) {
    reset_look_rows(&crate::settings_reset::look_fields_on(sub), cx);
}

/// The same for some of DirectLook's fields: a row of the Changed list puts back its own (issue 6082).
pub(crate) fn reset_look_rows(fields: &[&str], cx: &mut App) {
    let was_wide = LookSettings::load().look_system_wide;
    look_update(cx, |l| crate::settings_reset::reset_look_fields(l, fields));
    if was_wide && !LookSettings::load().look_system_wide {
        look_starts_with_windows(false);
        crate::look::ipc::send(crate::look::ipc::Msg::Wake, true);
    }
}

fn confirm_reset_all(window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let s = cx.global::<Settings>().clone();
    // (DirectLook's own file too: its two pages' fields)
    let look = LookSettings::load();
    let count = crate::settings_reset::changed_all(&s).len() + LOOK_PAGES.iter().map(|&sub| crate::settings_reset::look_changed_on(&look, sub).len()).sum::<usize>();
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
                let was = crate::settings_risky::win_key_on(cx);
                if count > 0 {
                    crate::settings::update(cx, |s| crate::settings_reset::reset_all_fields(s));
                    for sub in LOOK_PAGES {
                        if !crate::settings_reset::look_changed_on(&LookSettings::load(), sub).is_empty() {
                            reset_look_page(sub, cx);
                        }
                    }
                }
                crate::settings_risky::ask_if_win_key_turned_on(was, window, cx);
                window.refresh();
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// The Turkish sources of where a sub-page is: its category and, when the category has more than one page, the page's name (as
/// [`path_text`] shows them), for a row's "Copy path", which also gives them in English.
pub(crate) fn path_sources(sub: Sub) -> Vec<&'static str> {
    let info = nav::info(sub);
    let mut out: Vec<&'static str> = nav::CATS.iter().find(|c| c.0 == info.cat).map(|c| c.2).into_iter().collect();
    if nav::subs(info.cat).len() > 1 {
        out.push(info.shown_name());
    }
    out
}

/// "Dosyalar › Arşivler": where a sub-page is, for a search result.
pub(crate) fn path_text(sub: Sub) -> String {
    let info = nav::info(sub);
    let cat = nav::CATS.iter().find(|c| c.0 == info.cat).map(|c| crate::i18n::t(c.2)).unwrap_or_default();
    if nav::subs(info.cat).len() > 1 { format!("{cat} › {}", crate::i18n::t(info.shown_name())) } else { cat.to_string() }
}

/// The path above a sub-page's title: "Category ›", a click away from the category's first page (design 4.2). It reads as a path,
/// not as a Back arrow: on the first page itself there is nothing to go back to.
fn path_row(p: &Palette, cat: Cat, cat_name: &str) -> AnyElement {
    rf_ui::a11y::link(h_flex().id("settings-path"), cat_name.to_string())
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
        .child(cat_name.to_string())
        .child(Icon::new(L::ChevronRight).size(icon::SM))
        .into_any_element()
}

/// The pages of the category Settings stands in, as a row of pills under the page's title: what the left list shows under the open
/// category when the list is a strip of icons and has no room for them (design 4.2).
fn page_pills(p: &Palette, at: Place) -> AnyElement {
    h_flex()
        .flex_wrap()
        .gap_1()
        .pb(space::SM)
        .children(nav::subs(at.cat).into_iter().enumerate().map(|(j, info)| {
            let sub = info.sub;
            let on = at.sub == Some(sub);
            rf_ui::a11y::tab(div().id(("set-nav-pill", j)), crate::i18n::t(info.shown_name()), on)
                .px_3()
                .py_1()
                .rounded_full()
                .text_sm()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text))
                .when(!on, |d| d.border_1().border_color(p.border).text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(move |_, window, cx| {
                    open_place(Place::sub(sub), cx);
                    window.refresh();
                })
                .child(crate::i18n::t(info.shown_name()))
        }))
        .into_any_element()
}

/// Quick search: on/off, its shortcut (recorded like the keyboard shortcuts), web engine,
/// bookmarks.
fn quick_search_cards(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let pp = *p;
    let capture = crate::quick_search::CAPTURE_ACTION;
    let waiting = crate::keymap_editor::capturing(cx).as_deref() == Some(capture);
    let shown: SharedString = if waiting { t!("Tuşlara basın…").into() } else { crate::keymap_editor::pretty(&s.quick_search_keys).into() };
    let keys_desc = match crate::quick_search::problem() {
        Some(rf_win::hotkey::HotkeyError::Taken) if s.quick_search => t!("Bu kısayolu başka bir uygulama kullanıyor (ChatGPT, Gemini, PowerToys…): başka bir kısayol seçin"),
        Some(rf_win::hotkey::HotkeyError::Invalid) if s.quick_search => t!("Bu kısayol kullanılamıyor: Ctrl, Alt, Shift ya da Win ile bir tuş seçin"),
        _ if cfg!(windows) => t!("Değiştirmek için tıklayıp yeni tuşlara basın; art arda iki kez Ctrl de olur"),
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
    let pill = rf_ui::a11y::button(div().id("qs-keys"), shown.clone())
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
    let preview_waiting = crate::keymap_editor::capturing(cx).as_deref() == Some(crate::quick_search::PREVIEW_CAPTURE);
    let preview_shown: SharedString = if preview_waiting {
        t!("Tuşlara basın…").into()
    } else if s.quick_search_preview_keys.is_empty() {
        t!("Kısayol seçin").into()
    } else {
        crate::keymap_editor::pretty(&s.quick_search_preview_keys).into()
    };
    let preview_pill = rf_ui::a11y::button(div().id("qs-preview-keys"), preview_shown.clone())
        .px_3()
        .py_1()
        .rounded(px(4.))
        .border_1()
        .border_color(p.border)
        .text_sm()
        .cursor_pointer()
        .text_color(if preview_waiting { p.accent } else { p.text })
        .hover(|d| d.bg(p.pressed))
        .when(preview_waiting, |d| d.bg(p.selection))
        .child(preview_shown)
        .on_click(move |_, window, cx| {
            crate::keymap_editor::start(crate::quick_search::PREVIEW_CAPTURE.to_string(), cx);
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
            rf_ui::a11y::button(d, t!("Sıfırla")).cursor_pointer().hover(|d| d.bg(p.pressed)).on_click(|_, window, cx| {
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
            // (a brand name alone said nothing of what the switch does: design 2.1 rule 3)
            t!("HyperSearch: tek kısayolla her şeyi ara"),
            Some(if s.run_in_background {
                t!("Her yerden uygulamalar, dosyalar, klasörler, yer imleri ve web.")
            } else {
                t!("Her yerden uygulamalar, dosyalar, klasörler, yer imleri ve web. Pencere kapalıyken “Pencere kapatılınca arka planda çalışmaya devam et” gerekir.")
            }),
            sw("quick-search", p, s.quick_search, |s, v| s.quick_search = v),
        ),
        // (named: the page has two shortcut rows, and both read "Shortcut"; a reader took the second for a duplicate of the first)
        card(p, L::Keyboard, t!("HyperSearch kısayolu"), Some(keys_desc), pill),
    ];
    // (the keyboard hook is Windows' only, and with HyperSearch off there is nothing to open)
    if cfg!(windows) && s.quick_search {
        cards.push(card(
            p,
            L::Command,
            t!("Windows tuşu HyperSearch'ü açsın"),
            Some(t!("Windows tuşuna tek başına basmak Başlat yerine HyperSearch'ü açar. Win+E gibi kısayollar aynı kalır. rustyfiles çalışırken geçerlidir; tam ekran bir oyun ya da video öndeyken tuş Başlat'ı açar.")),
            sw("qs-win-key", p, s.quick_search_win_key, |s, v| s.quick_search_win_key = v),
        ));
    }
    cards.extend([
        card(
            p,
            L::FolderSearch,
            t!("Gösterilen dosya ve klasör sayısı"),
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
            L::TextCursorInput,
            t!("Yanlış ya da eksik yazılan adları da bul"),
            Some(t!("“projrep” project-report.md dosyasını, “hanbook” handbook.pdf dosyasını bulur. Başlat menüsündeki aramada da geçerlidir. Yazılanı aynen içeren adlar her zaman üstte kalır; benzer adlar yalnızca boş kalan satırlara gelir.")),
            sw("qs-typos", p, s.quick_search_typos, |s, v| s.quick_search_typos = v),
        ),
        card(
            p,
            L::Pin,
            t!("Sonuç açılınca pencere açık kalsın"),
            Some(t!("Açılan dosya aradığınız değilse aynı listeden başka birini açarsınız. Pencere, Esc ya da kısayolu ile kapatılana kadar üstte kalır.")),
            sw("qs-stay-open", p, s.quick_search_stay_open, |s, v| s.quick_search_stay_open = v),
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
                    (crate::settings::WebSearch::Off, t!("Kapalı").into()),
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
            L::FolderOpen,
            t!("Önce açık klasördekileri göster"),
            Some(t!("Bir rustyfiles penceresinden açılınca HyperSearch, o pencerede açık klasörün ve alt klasörlerinin içindekileri en üstte listeler.")),
            sw("qs-here", p, s.quick_search_here, |s, v| s.quick_search_here = v),
        ),
        expander(
            "qs-commands",
            p,
            L::SquareTerminal,
            t!("Açık klasör için komutlar"),
            Some(t!("HyperSearch açıldığında önde olan klasör için: bir rustyfiles ya da Explorer penceresindeki klasör veya masaüstü. “mkdir ad” orada yeni klasör açar, “?” hepsini listeler. Aynı harflerle başlayan bir öğe varsa önce o gelir.")),
            Some(sw("qs-commands-on", p, s.quick_search_commands, |s, v| s.quick_search_commands = v)),
            move || crate::quick_search::command_list().into_iter().map(|(word, follows, says)| sub(&pp, format!("{word} {follows}").trim(), Some(says), div().into_any_element())).collect(),
            cx,
        ),
        card(
            p,
            L::Eye,
            t!("HyperSearch'te önizleme kısayolu"),
            Some(t!("Shift+Enter'ın yanında, örneğin Shift+Boşluk: seçili dosyanın önizlemesini açar ve kapatır, önizleme oklarla seçilen dosyayı izler, Esc önce önizlemeyi kapatır. Kaydederken Delete kısayolu kaldırır.")),
            preview_pill,
        ),
        card(
            p,
            L::Sparkles,
            t!("Çubuk görünümü"),
            Some(t!("HyperSearch, ekranın üst kısmında açılan, yuvarlak köşeli dar bir çubuk olur")),
            sw("qs-bar", p, s.quick_search_bar, |s, v| s.quick_search_bar = v),
        ),
        card(
            p,
            L::Maximize,
            t!("Tam ekran uygulamaların üzerinde aç"),
            Some(t!("Açıkken HyperSearch, tam ekran video oynatıcılar veya tarayıcılar üzerindeyken de açılır")),
            sw("qs-allow-fullscreen", p, s.quick_search_allow_fullscreen, |s, v| s.quick_search_allow_fullscreen = v),
        ),
    ]);
    if s.quick_search_bar {
        cards.push(card(p, L::Move, t!("Çubuğun yeri"), Some(t!("Çubuğu simgesinden sürükleyin; simgeye çift tıklamak onu kendi yerine döndürür")), bar_place));
    }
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

/// Where a folder opened from outside goes (`launch_in_new_window`), first on Tabs and windows › Opening folders and windows (design
/// 1.5.1). It was a switch in the Tabs part ("Open folders from other programs in a new window") that people asking on Discord and
/// GitHub could not find, then a card at the top of General.
fn launch_window_card(p: &Palette, s: &Settings) -> AnyElement {
    card(
        p,
        L::AppWindow,
        t!("Başka programlardan açılan klasörler şurada açılsın"),
        Some(t!("Win+E, masaüstü, bağlantılar ve diğer programlar. Yeni sekme tek pencerede tutar; yeni pencere her klasöre kendi penceresini verir.")),
        launch_window_control(p, s),
    )
}

/// The list of [`launch_window_card`], also the Overview's tile for it (design 4.10).
pub(crate) fn launch_window_control(p: &Palette, s: &Settings) -> AnyElement {
    dropdown("launch-newwin", p, s.launch_in_new_window, launch_window_choices(), |s, v| s.launch_in_new_window = v)
}

pub(crate) fn launch_window_choices() -> Vec<(bool, String)> {
    vec![(false, t!("Yeni sekmede").to_string()), (true, t!("Yeni pencerede").to_string())]
}

/// Starting rustyfiles again with no folder (`reuse_window_on_launch`): the open window comes to the front instead of getting a Home tab.
fn reuse_window_card(p: &Palette, s: &Settings) -> AnyElement {
    key_card(
        p,
        s,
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
    use crate::run_mode::Mode;
    let (now, facts, guard) = run_mode_now(s);
    let desc = match now {
        Some(Mode::Beside) => t!("rustyfiles bir uygulama gibi açılır; klasörler, Win+E ve Windows'un görev çubuğu Explorer'da kalır."),
        Some(Mode::Instead) => t!("Klasörler ve Win+E rustyfiles'ta açılır; Windows'un görev çubuğu ve masaüstü kalır. rustyfiles Windows'la başlar ve arka planda bekler."),
        Some(Mode::WithDock) => t!("Klasörler ve Win+E rustyfiles'ta açılır; Windows'un görev çubuğu yerine rustyfiles'ın Dock'u, Başlat'ı ve masaüstü gelir. Explorer arkada çalışmaya devam eder."),
        Some(Mode::Shell) => t!("Oturum açınca Explorer hiç başlamaz; masaüstü, Dock, Başlat ve klasörler rustyfiles'tan gelir."),
        None => t!("Şu anki anahtarlarınız bu modlardan birine uymuyor. Bir mod seçmek onları birlikte değiştirir."),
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
        // (greyed: the row below, "Folders, Win+E and File Explorer open in rustyfiles", says why)
        if !selected && !crate::run_mode::can_choose(m, &facts, rf_win::portable::can_go_away()) {
            tiles.push(inert_row(tile(id, icon, run_mode_name(m), line, false).into_any_element()));
            continue;
        }
        tiles.push(
            rf_ui::a11y::radio(tile(id, icon, run_mode_name(m), line, selected), run_mode_name(m), selected)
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
    note_choices(Mode::ALL.into_iter().filter(|m| *m != Mode::Shell || guard.is_some()).map(run_mode_name));
    shell(p)
        .child(card_body(p, L::AppWindow, t!("rustyfiles nasıl çalışsın").into(), Some(desc.into()), None))
        // (equal columns, so the boxes line up: two of them a row for the four modes, three when "Custom" is a fifth)
        .child(div().grid().grid_cols(if tiles.len() > 4 { 3 } else { 2 }).gap_2().px_4().pb_4().children(tiles))
        .into_any_element()
}

/// The mode the switches make now (`None`: none of them, "Custom"), the facts it was read from and the shell switch's guard (`None`:
/// no guard beside the exe, or the Store's copy, which has no shell mode).
fn run_mode_now(s: &Settings) -> (Option<crate::run_mode::Mode>, crate::run_mode::Facts, Option<std::path::PathBuf>) {
    let guard = std::env::current_exe().ok().and_then(|e| rf_win::shell_switch::guard_next_to(&e)).filter(|_| !rf_win::package::is_packaged());
    let facts = crate::run_mode::facts(
        s,
        crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed),
        rf_win::dialogs::starts_with_windows(),
        guard.as_ref().map(|g| rf_win::shell_switch::is_on(g)),
    );
    (crate::run_mode::mode_of(&facts), facts, guard)
}

/// How rustyfiles runs, in the words of [`run_mode_card`]'s boxes ("Custom" when the switches make no mode): the Overview's tile.
/// `None` until the Windows half of it was read once. That half (the start-at-sign-in key and the shell switch in the registry, the
/// guard beside the exe on the disk) is read off the interface thread here, unlike the run mode's own page: the Overview is the page
/// Settings opens on and is drawn at every change. A draw reads it again when the last read is over two seconds old, so a change made
/// elsewhere (the Startup page's switch) shows soon after.
pub(crate) fn run_mode_words_now(s: &Settings, cx: &mut App) -> Option<&'static str> {
    struct Read {
        at: std::time::Instant,
        starts_with_windows: bool,
        shell: Option<bool>,
    }
    thread_local! {
        static READ: std::cell::RefCell<Option<Read>> = const { std::cell::RefCell::new(None) };
        static READING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let stale = READ.with(|r| r.borrow().as_ref().is_none_or(|r| r.at.elapsed() > std::time::Duration::from_secs(2)));
    if stale && !READING.with(|r| r.replace(true)) {
        cx.spawn(async move |cx| {
            let (starts_with_windows, shell) = cx
                .background_executor()
                .spawn(async {
                    let guard = std::env::current_exe().ok().and_then(|e| rf_win::shell_switch::guard_next_to(&e)).filter(|_| !rf_win::package::is_packaged());
                    (rf_win::dialogs::starts_with_windows(), guard.as_ref().map(|g| rf_win::shell_switch::is_on(g)))
                })
                .await;
            READING.with(|r| r.set(false));
            let changed = READ.with(|r| {
                let mut r = r.borrow_mut();
                let changed = r.as_ref().is_none_or(|r| (r.starts_with_windows, r.shell) != (starts_with_windows, shell));
                *r = Some(Read { at: std::time::Instant::now(), starts_with_windows, shell });
                changed
            });
            if changed {
                let _ = cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }
    let (starts_with_windows, shell) = READ.with(|r| r.borrow().as_ref().map(|r| (r.starts_with_windows, r.shell)))?;
    let facts = crate::run_mode::facts(s, crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed), starts_with_windows, shell);
    Some(crate::run_mode::mode_of(&facts).map_or_else(|| t!("Özel"), run_mode_name))
}

/// Sets what a mode of [`run_mode_card`] changes: the plain settings at once, what lives in Windows' registry off this thread, the
/// shell switch through its own question.
fn choose_run_mode(to: crate::run_mode::Mode, now: crate::run_mode::Facts, guard: Option<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
    let running_as_shell = rf_win::shellhost::mode::detect() == rf_win::shellhost::ShellMode::Shell;
    let plan = crate::run_mode::plan(to, &now, running_as_shell);
    let apply = move |cx: &mut App| {
        settings::update(cx, |s| crate::run_mode::apply_settings(s, &plan));
        let (fm, start) = (plan.default_fm, plan.start_with_windows);
        // (the default file manager on the one worker of its writes, so the keep-or-undo's Undo runs after it)
        if let Some(on) = fm {
            let done = crate::settings_risky::default_fm(if on { crate::settings_risky::Fm::On } else { crate::settings_risky::Fm::Off });
            crate::settings_risky::refresh_after(done, cx);
        }
        if let (true, Ok(exe)) = (start.is_some(), std::env::current_exe().map(|e| rf_win::package::launch_path(&e))) {
            std::thread::spawn(move || {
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
    // (a mode that turns the default file manager on asks to keep it, as its switch does, design 4.9; the undo takes back only that,
    // the rest of the mode stays. Not when the mode makes rustyfiles the shell: that has its own question and sign-out offer, which
    // design 4.9 keeps instead, and rf-shellguard brings Explorer back if the shell fails. Nor while this sign-in has rustyfiles as
    // the shell, `dock_kept_for_now`: the notice below says so, and a second dialog would take its place)
    if plan.default_fm == Some(true) && plan.shell != Some(true) && !plan.dock_kept_for_now {
        crate::settings_risky::ask_default_fm(false, window, cx);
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
    let (date_help, date_system) = (t!("Göreli: yakın zamanlar “5 dakika önce”, eskileri Windows'un biçiminde."), t!("Windows'unki"));
    // (on Linux "System" is the date and time format of the user's locale: rf_linux::datefmt)
    #[cfg(target_os = "linux")]
    let (date_help, date_system) = (t!("Göreli: yakın zamanlar “5 dakika önce”, eskileri sistemin biçiminde."), t!("Sistemin"));
    // (the note is about the mirrored layout, so it stands under the layout's own row and shows whenever the layout is mirrored,
    // whatever the language: issue 4866)
    let layout_help = s.layout_direction.is_rtl(s.language).then(|| {
        t!("Sağdan sola yerleşim yeni: bazı yerler henüz soldan sağa okunabilir.")
    });
    let mut v = vec![
        card(
            p,
            L::Languages,
            t!("Dil"),
            None,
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
        // Which side the windows are laid out from, apart from the language (issue 4866: Persian menus with the sidebar on the
        // left, as in English). Automatic is the language's own direction.
        card(
            p,
            L::ArrowLeftRight,
            t!("Yerleşim yönü"),
            layout_help,
            dropdown(
                "layoutdir",
                p,
                s.layout_direction,
                vec![
                    (LayoutDirection::Auto, t!("Otomatik").into()),
                    (LayoutDirection::Ltr, t!("Soldan sağa").into()),
                    (LayoutDirection::Rtl, t!("Sağdan sola").into()),
                ],
                |s, v| s.layout_direction = v,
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
                    // ("Application" made sense only after the long line under it: the choices say what they give, design 2.3)
                    (DatePref::Application, t!("Göreli (“5 dakika önce”)").into()),
                    (DatePref::System, date_system.into()),
                    (DatePref::Universal, t!("Evrensel (2026-11-05 13:45)").into()),
                ],
                |s, v| s.date_format = v,
            ),
        ),
    ];
    let pages = s.startup_pages.clone();
    let pp = *p;
    // Tabs and windows › Opening folders and windows (design 1.5.1, M18): new tab or new window, and what opens at the start. FAQ #13
    // (about fifteen people: "disable tabs", "separate windows"); the rows were on General's startup page, Behaviour and Tabs, and the
    // window rows were drawn twice.
    part_at(v.len(), Sub::TabsOpening);
    v.push(launch_window_card(p, s));
    v.push(reuse_window_card(p, s));
    v.push(card(
        p,
        L::ArrowRight,
        t!("Klasör zaten bir sekmede açıksa yenisini açmak yerine o sekmeye geç"),
        None,
        sw("reuse-tab", p, s.reuse_existing_tab, |s, v| s.reuse_existing_tab = v),
    ));
    v.push(card(p, L::SquarePlus, t!("Listeden açılan klasörler yeni sekmede açılsın"), None, sw("dir-newtab", p, s.open_folders_in_new_tab, |s, v| s.open_folders_in_new_tab = v)));
    v.push(card(
        p,
        L::Bookmark,
        t!("Yer imlerini yeni sekmede aç"),
        Some(t!("Yer imleri çubuğundaki bir klasöre tıklamak onu öndeki sekmenin yerine yeni bir sekmede açar.")),
        sw("bookmarks-newtab", p, s.bookmarks_in_new_tab, |s, v| s.bookmarks_in_new_tab = v),
    ));
    v.push(card(
        p,
        L::PanelLeft,
        t!("Kenar çubuğundakileri yeni sekmede aç"),
        Some(t!("Kenar çubuğundaki bir yere ya da klasör ağacındaki bir klasöre tıklamak onu öndeki sekmenin yerine yeni bir sekmede açar.")),
        sw("sidebar-newtab", p, s.sidebar_in_new_tab, |s, v| s.sidebar_in_new_tab = v),
    ));
    v.push(card(
        p,
        L::Settings,
        t!("Ayarlar, Geri Dönüşüm Kutusu ve hyperdownload yeni sekmede açılsın"),
        Some(t!("Açık klasör yerinde kalır. Giriş sayfasından ya da bu sayfalardan birinden açılınca aynı sekmede açılırlar.")),
        sw("pages-new-tab", p, s.pages_in_new_tab, |s, v| s.pages_in_new_tab = v),
    ));
    v.push(card(
        p,
        L::ListTree,
        t!("Ayarlar listesindeki bölümler"),
        Some(t!("Ayarlar her açıldığında soldaki listenin bölümleri. Açık sayfanın bölümü her zaman açıktır.")),
        dropdown(
            "settings-sections",
            p,
            s.settings_sections,
            vec![
                (crate::settings::SettingsSections::Remember, t!("Bırakıldığı gibi").to_string()),
                (crate::settings::SettingsSections::Collapsed, t!("Hep kapalı").to_string()),
                (crate::settings::SettingsSections::Expanded, t!("Hep açık").to_string()),
            ],
            |s, v| s.settings_sections = v,
        ),
    ));
    v.push(key_card(
        p,
        s,
        L::Save,
        t!("Kayıtlı oturumlar bu pencerede açılsın"),
        Some(t!("Sekme menüsünden açılan oturum, yeni pencere yerine bu penceredeki sekmelerin yerini alır (kapanan sekmeler Ctrl+Shift+T ile geri gelir).")),
        sw("session-here", p, s.sessions_in_this_window, |s, v| s.sessions_in_this_window = v),
    ));
    v.push(section(p, t!("Açılışta")));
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
    v.push(expander(
        "startup",
        p,
        L::Power,
        t!("rustyfiles açılınca"),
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
    // the suggestions (suggest.rs): Quick setup on Home, the tips' strip (Help and tips, at M21)
    part_at(v.len(), Sub::GeneralStartup);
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
    // The new tab's folder is the list's own row now, there whatever the list says (it was left out unless "Seçtiğim klasör" was
    // chosen, and the search did not find it): dimmed until it is, with a button that chooses it (design 1.5.2).
    let pp = *p;
    let folder = s.new_tab_folder.clone();
    v.push(need_expander(
        "new-tab-opens",
        p,
        L::Plus,
        t!("Yeni sekme şunu açar"),
        Some(t!("Ctrl+T, + düğmesi ve sekme menüsü. Sekmeyi çoğalt (Ctrl+Shift+K) her zaman aynı klasörü açar.")),
        // (choosing the folder opens the card once, so its folder row and the "not chosen yet" line come up with it, as they did
        // when the row was left out until then)
        dropdown_then(
            "new-tab-opens",
            p,
            s.new_tab_opens,
            vec![
                (crate::settings::NewTabOpens::Home, t!("Ana sayfa").to_string()),
                (crate::settings::NewTabOpens::Current, t!("Açık olan klasör").to_string()),
                (crate::settings::NewTabOpens::Folder, t!("Seçtiğim klasör").to_string()),
            ],
            |s, v| s.new_tab_opens = v,
            |v, cx| {
                if v == crate::settings::NewTabOpens::Folder {
                    open_once("new-tab-opens", cx);
                }
            },
        ),
        s.new_tab_opens == crate::settings::NewTabOpens::Folder,
        t!("Yalnızca yeni sekmeler “{x}” açarken kullanılır.").replace("{x}", t!("Seçtiğim klasör")),
        t!("Seç"),
        |_, cx| settings::update(cx, |s| s.new_tab_opens = crate::settings::NewTabOpens::Folder),
        move || {
            // the folder of "Seçtiğim klasör" (D532 on GitHub Discussions)
            let shown = if folder.is_empty() { t!("Henüz seçilmedi: yeni sekmeler Ana sayfayı açar").to_string() } else { folder.clone() };
            vec![Kid::of(sub(
                &pp,
                t!("Yeni sekmenin klasörü"),
                Some(&shown),
                button("new-tab-folder", &pp, t!("Klasör seç…"), |_, cx| {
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
            ))]
        },
        cx,
    ));
    let reuse = card(
        p,
        L::ArrowRight,
        t!("Yeni sekme zaten açıksa ona geç"),
        Some(t!("Ctrl+T, + düğmesi ve sekme menüsü, yeni sekmenin açtığı yeri hâlâ gösteren bir sekme varsa bir tane daha açmak yerine o sekmeye geçer")),
        sw("reuse-new-tab", p, s.reuse_new_tab, |s, v| s.reuse_new_tab = v),
    );
    // (with "the folder that is open" the tab in front always shows what a new tab opens, so no tab would ever open: main leaves
    // the row out there, the redesign says why)
    v.push(if s.new_tab_opens == crate::settings::NewTabOpens::Current { inert_with_line(p, 50., t!("Yeni sekmeler açık olan klasörü açarken kullanılmaz."), reuse) } else { reuse });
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
        L::MoveHorizontal,
        t!("Sekmenin simgesi ve adı ortada"),
        Some(t!("Kapalıyken solda dururlar. Dikey sekmelerde her zaman soldadırlar.")),
        sw("tab-title-centered", p, s.tab_title_centered, |s, v| s.tab_title_centered = v),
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
        L::Plus,
        t!("Sekme çubuğunda orta tıkla yeni sekme aç"),
        Some(t!("Sekme çubuğunun boş alanına veya + düğmesine orta tıklamak yeni bir sekme açar.")),
        sw("tab-midclick-open", p, s.middle_click_opens_tab, |s, v| s.middle_click_opens_tab = v),
    ));
    v.push(key_card(
        p,
        s,
        L::Eraser,
        t!("Kullanılmayan sekmeleri kapat"),
        Some(t!("Bu kadar süre öne gelmeyen sekme kendiliğinden kapanır; Ctrl+Shift+T geri açar. Sabitlenmiş sekmeler kapanmaz.")),
        dropdown(
            "close-unused-tabs",
            p,
            s.close_unused_tabs_hours,
            vec![(0, t!("Hiçbir zaman").into()), (1, t!("1 saat sonra").into()), (24, t!("1 gün sonra").into()), (168, t!("1 hafta sonra").into())],
            |s, v| s.close_unused_tabs_hours = v,
        ),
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
        L::MousePointer,
        t!("Geniş pencerelerde fare tekerleğiyle sekme değiştir"),
        Some(t!("Geniş ve ekranı kaplayan pencerelerde sekme çubuğu üzerinde tekerleği çevirmek çubuğu kaydırmak yerine sekmeler arasında geçer. Dar pencerelerde tekerlek her zaman sekmeler arasında geçer.")),
        sw("tab-wheel-switch", p, s.tab_wheel_switch, |s, v| s.tab_wheel_switch = v),
    ));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("Yeni sekmede adres çubuğuna yaz"),
        Some(t!("Ctrl+T ve + düğmesi: bir yolu hemen yazabilir ya da yapıştırabilirsiniz")),
        sw("new-tab-address", p, s.new_tab_address, |s, v| s.new_tab_address = v),
    ));
    // (Ctrl+9's row was left out while the keys were off)
    let last9 = s.ctrl_9_last_tab;
    v.push(toggle_expander(
        "ctrl-number-tabs",
        p,
        L::Keyboard,
        t!("Ctrl+1–9 ile sekmeler arasında geç"),
        Some(t!("Ctrl+1–8 ilgili sekmeye geçer; Ctrl+9 son ya da 9. sekmeye geçer.")),
        s.ctrl_number_tabs,
        |s, v| s.ctrl_number_tabs = v,
        move || {
            vec![Kid::of(sub(
                &pp,
                t!("Ctrl+9 son sekmeye geçsin"),
                Some(t!("Kapalıyken Ctrl+9, 9. sekmeye geçer.")),
                switch("ctrl-9-last-tab", &pp, last9, move |_, cx| settings::update(cx, |s| s.ctrl_9_last_tab = !last9)),
            ))]
        },
        cx,
    ));

    part_at(v.len(), Sub::TwinPane);
    v.push(section(p, t!("Çift bölme")));
    // ("Show in folder" in one pane is the switch's own row now: it was left out while new tabs opened in one pane anyway)
    let (pp, single) = (*p, s.reveal_single_pane);
    v.push(toggle_expander(
        "dual-new",
        p,
        L::Columns2,
        t!("Yeni sekmeleri çift bölmeyle aç"),
        None,
        s.dual_pane_new_tabs,
        |s, v| s.dual_pane_new_tabs = v,
        move || {
            vec![Kid::of(sub(
                &pp,
                t!("\"Klasörde göster\" istekleri tek bölmede açılsın"),
                Some(t!("Başka bir program (örneğin tarayıcının indirilenleri) bir dosyayı klasöründe göstermek istediğinde sekme tek bölmeyle açılır, seçili dosya kolayca görünür")),
                switch("reveal-single", &pp, single, move |_, cx| settings::update(cx, |s| s.reveal_single_pane = !single)),
            ))]
        },
        cx,
    ));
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
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmede adres çubuğu"),
        Some(t!("Adres ve arama kutusu: iki bölme için tek bir ortak çubuk ya da her bölmenin üstünde düğmeleri ve aramasıyla kendi çubuğu. Ctrl+L ve Ctrl+F her zaman bulunduğunuz bölme içindir.")),
        dropdown(
            "dual-address",
            p,
            s.dual_pane_own_address,
            vec![(false, t!("İki bölme için ortak").into()), (true, t!("Her bölmenin kendi çubuğu").into())],
            |s, v| s.dual_pane_own_address = v,
        ),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmede araç çubuğu"),
        Some(t!("Yeni, Kes, Kopyala, Yapıştır ve öbür düğmeler: iki bölme için tek bir ortak çubuk ya da her bölmenin üstünde yalnızca o bölmede çalışan kendi çubuğu.")),
        dropdown(
            "dual-toolbar",
            p,
            s.dual_pane_own_toolbar,
            vec![(false, t!("İki bölme için ortak").into()), (true, t!("Her bölmenin kendi çubuğu").into())],
            |s, v| s.dual_pane_own_toolbar = v,
        ),
    ));
    // The own address bar of each pane stands where these two draw their line: with it on they do nothing, and say so.
    let own_bar = |row: AnyElement| {
        if s.dual_pane_own_address {
            inert_with_line(p, 50., t!("Her bölmenin kendi adres çubuğu varken kullanılmaz."), row)
        } else {
            row
        }
    };
    v.push(own_bar(card(
        p,
        L::FolderOpen,
        t!("Çift bölmede her bölmenin yolu"),
        Some(t!("Her bölmenin üstünde kendi klasörünün yolu durur; adres çubuğu yalnızca etkin bölmeninkini gösterir")),
        sw("dual-paths", p, s.dual_pane_paths, |s, v| s.dual_pane_paths = v),
    )));
    v.push(own_bar(card(
        p,
        L::ArrowLeft,
        t!("Çift bölmede her bölmenin Geri ve Yukarı düğmeleri"),
        Some(t!("Her bölmenin üstündeki şeritte yalnızca o bölmeyi yöneten küçük Geri ve Yukarı düğmeleri durur; bölme yolları kapalı olsa da şerit görünür.")),
        sw("pane-nav-buttons", p, s.pane_nav_buttons, |s, v| s.pane_nav_buttons = v),
    )));
    v.push(card(
        p,
        L::Columns2,
        t!("Sekme başlığında iki klasör"),
        Some(t!("Çift bölmeli sekme başlığında her iki bölmenin klasörünü gösterir (sol bölme önce); etkin bölmenin kısmı vurgulanır")),
        sw("dual-tab-titles", p, s.dual_pane_tab_titles, |s, v| s.dual_pane_tab_titles = v),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Sekmenin üzerine gelince öbür bölmenin klasörü"),
        Some(t!("İşaretçi çift bölmeli bir sekmenin üzerindeyken, başlıkta görünmeyen bölmenin klasörü sekmenin altında açılan bir kartta yazar")),
        sw("dual-tab-card", p, s.dual_pane_tab_card, |s, v| s.dual_pane_tab_card = v),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmede her bölmenin durum bilgisi"),
        Some(t!("Her bölmenin altında kendi klasör ve dosya sayısı ile seçimi yazar; durum çubuğu yalnızca etkin bölmeninkini göstermez")),
        sw("dual-pane-status", p, s.dual_pane_status, |s, v| s.dual_pane_status = v),
    ));
    v.push(card(
        p,
        L::SquareSplitHorizontal,
        t!("Bölmeler"),
        None,
        dropdown(
            "dual-dir",
            p,
            s.dual_pane_vertical,
            vec![(true, t!("Yan yana").into()), (false, t!("Alt alta").into())],
            |s, v| s.dual_pane_vertical = v,
        ),
    ));

    // Right-click menu (design 1.6, M23): groups by what a person wants to change. The rows stood in the order they were added,
    // two of them in the Tabs part above and Flatten under Advanced, and "Hidden commands" read as ours (FAQ #9)
    part_at(v.len(), Sub::ContextMenu);
    v.push(section(p, t!("Hangi menü açılır")));
    v.push(card(
        p,
        L::Menu,
        t!("Her zaman klasik Windows menüsü"),
        Some(t!("Sağ tık, rustyfiles'ın menüsü yerine Windows'un klasik menüsünü açar")),
        sw("always-classic", p, s.menu.always_classic, |s, v| s.menu.always_classic = v),
    ));
    v.push(card(
        p,
        L::Rows3,
        t!("Her zaman klasik tarzda menü (rustyfiles)"),
        Some(t!("Windows'un klasik menüsünü açmak yerine rustyfiles'ın kendi menüsünü (tema, HyperGlass ve animasyonlarla) çizer. Açıkken şu seçenekleri geçersiz kılar: \"Simge düğmeleri yerine satırlar\" (açık), \"Kabuk uzantılarını alt menüye taşı\" (kapalı), \"Diğer programların komutları şuradan gelsin\" (Yalnızca klasik menü) ve \"Aynı komut iki menüde de varsa klasik olanı göster\" (açık).")),
        sw("classic-style-menu", p, s.menu.classic_style, |s, v| s.menu.classic_style = v),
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
    v.push(section(p, t!("rustyfiles'ın komutları")));
    v.push(card(
        p,
        L::ListPlus,
        t!("Tüm komutları göster"),
        Some(t!("Kapalıyken seyrek kullanılan komutlar (Kısayol oluştur, Yolu kopyala, Disk kullanımı…) Shift+sağ tıkla ya da Shift+F10 ile gelir.")),
        sw("menu-all", p, s.menu_show_all, |s, v| s.menu_show_all = v),
    ));
    // (issue 3017; on Linux .exe files are opened with a program, and the row stays)
    if cfg!(windows) {
        v.push(card(
            p,
            L::LayoutGrid,
            t!("Programlarda \"Şununla aç\" olmasın"),
            Some(t!("Programların (.exe, .com) sağ tık menüsünde \"Şununla aç\" yalnızca Shift ile gelir. .exe için kendi programlarınızı seçtiyseniz satır kalır.")),
            sw("menu-programs-open-with", p, s.menu_programs_no_open_with, |s, v| s.menu_programs_no_open_with = v),
        ));
    }
    let m = s.menu.clone();
    let pp = *p;
    v.push(expander(
        "ctx",
        p,
        L::SquareMenu,
        t!("Menüdeki komutlar"),
        Some(t!("Menüde hangi komutların görüneceği")),
        None,
        move || {
            type Set = fn(&mut Settings, bool);
            let rows: &[(&str, bool, Set)] = &[
                (t!("Yeni sekmede aç"), m.open_in_new_tab, |s, v| s.menu.open_in_new_tab = v),
                (t!("Yeni sekmede arka planda aç"), m.open_in_background_tab, |s, v| s.menu.open_in_background_tab = v),
                (t!("Yeni pencerede aç"), m.open_in_new_window, |s, v| s.menu.open_in_new_window = v),
                (t!("Öğe yolunu kopyala"), m.copy_path, |s, v| s.menu.copy_path = v),
                (t!("Adı kopyala"), m.copy_name, |s, v| s.menu.copy_name = v),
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
                // (Linux has no share sheet and never shows the button)
                #[cfg(not(target_os = "linux"))]
                (t!("Paylaş"), m.share, |s, v| s.menu.share = v),
                (t!("Yenile"), m.refresh, |s, v| s.menu.refresh = v),
                (t!("Gizli öğeleri göster"), m.show_hidden, |s, v| s.menu.show_hidden = v),
                (t!("Sayfa düzeni"), m.layout, |s, v| s.menu.layout = v),
                (t!("Sırala"), m.sort, |s, v| s.menu.sort = v),
                (t!("Gruplandır"), m.group_by, |s, v| s.menu.group_by = v),
                (t!("Disk kullanımını göster"), m.disk_usage, |s, v| s.menu.disk_usage = v),
                (t!("RustyTree ile tara"), m.rustytree, |s, v| s.menu.rustytree = v),
                #[cfg(windows)]
                (t!("Adobe Bridge'de aç"), m.open_in_bridge, |s, v| s.menu.open_in_bridge = v),
            ];
            let drawn = settings::changes();
            rows.iter().copied()
                .enumerate()
                .map(|(i, (label, on, set))| {
                    // (Create shortcut is one of the seldom-used commands, which come with Shift+F10 (Shift+right-click is Windows' classic menu, issue 833): said here, where its switch is, since
                    // a Discord report took the switch for broken)
                    let hint = (label == t!("Kısayol oluştur")).then(|| t!("Shift+sağ tık ya da Shift+F10 ile gelir, ya da \"Sağ tık menüsünde her zaman tüm komutlar\" açıkken"))
                        .or_else(|| (label == t!("Adı kopyala")).then(|| t!("\"Öğe yolunu kopyala\" kapalıyken bu da görünmez")));
                    sub(&pp, label, hint, switch(("ctx-sw", i), &pp, on, move |_, cx| settings::flip(cx, drawn, on, set)))
                })
                .collect()
        },
        cx,
    ));
    v.push(card(
        p,
        L::FolderTree,
        t!("Düzleştirme seçeneğini göster"),
        Some(t!("Klasördeki tüm alt klasörlerin dosyalarını tek seviyeye taşır. Ctrl+Z ile geri alınır.")),
        sw("flatten", p, s.show_flatten, |s, v| s.show_flatten = v),
    ));
    v.push(section(p, t!("Diğer programların komutları")));
    v.push(card(
        p,
        L::Layers,
        t!("Diğer programların komutları şuradan gelsin"),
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
    v.push(card(
        p,
        L::ListFilter,
        t!("Aynı komut iki menüde de varsa klasik olanı göster"),
        Some(t!("Bazı uygulamalar (NanaZip gibi) komutlarını hem Windows 11'in yeni menüsüne hem klasik menüye ekler; menüde yalnızca biri gösterilir. Kapalıyken yeni menüdeki, açıkken klasik menüdeki kalır.")),
        sw("classic-cmds", p, s.menu.prefer_classic_commands, |s, v| s.menu.prefer_classic_commands = v),
    ));
    v.push(card(
        p,
        L::Ellipsis,
        t!("Kabuk uzantılarını alt menüye taşı"),
        Some(t!("Kapalıyken diğer uygulamaların öğeleri menünün sonunda listelenir.")),
        sw("shell-sub", p, s.menu.shell_submenu, |s, v| s.menu.shell_submenu = v),
    ));
    v.push(hidden_commands_card(p, s));
    v.push(section(p, t!("Görünüm")));
    // the icon buttons' row as ordinary rows (2026-12-14)
    v.push(card(
        p,
        L::Rows3,
        t!("Simge düğmeleri yerine satırlar"),
        Some(t!("Menünün üstündeki simge düğmeleri (kes, kopyala, yapıştır, yeniden adlandır, sil…) gösterilmez; bu komutlar menünün başında adları ve kısayollarıyla satır olarak listelenir.")),
        sw("quick-rows", p, s.menu.quick_as_rows, |s, v| s.menu.quick_as_rows = v),
    ));
    // short names under the menu's top icon row (issue 8744)
    v.push(card(
        p,
        L::CaseSensitive,
        t!("Menü simge düğmelerinin altında adlar"),
        Some(t!("Menünün üstündeki simge düğmelerinin (kes, kopyala, yapıştır, yeniden adlandır, sil…) altında kısa adlarını gösterir. \"Simge düğmeleri yerine satırlar\" ya da \"Her zaman klasik tarzda menü (rustyfiles)\" açıkken etkisi yoktur.")),
        sw("quick-labels", p, s.menu.quick_labels, |s, v| s.menu.quick_labels = v),
    ));
    v.push(card(
        p,
        L::SquareArrowOutUpRight,
        t!("Aç satırında sade simge"),
        Some(t!("Dosya Gezgini görünümünde \"Aç\" satırı, dosyanın ya da klasörün kendi simgesi yerine diğer satırlardaki gibi sade bir simge gösterir. rustyfiles'ın kendi görünümünde zaten böyledir.")),
        sw("menu-open-plain-icon", p, s.menu.open_plain_icon, |s, v| s.menu.open_plain_icon = v),
    ));
    v.push(card(
        p,
        L::PanelLeftOpen,
        t!("Benzer komutlar satırın yanında düğme olarak"),
        Some(t!("Sağ tık menüsünde yönetici olarak çalıştırma, yeni sekmede açma, sola döndürme ve diğer panele taşıma, ana komutun satırının solunda küçük bir düğmedir. Kapalıyken her biri ayrı bir satırdır.")),
        sw("menu-side", p, s.menu_side_buttons, |s, v| s.menu_side_buttons = v),
    ));
    v.push(section(p, t!("Ekstralar")));
    let (pp, ring_click) = (*p, s.menu.convert_ring_click);
    v.push(toggle_expander(
        "convert-ring",
        p,
        L::Replace,
        t!("Dönüştürme halkası"),
        Some(t!("Bir dosyaya orta tıklayınca ya da dosyaları sürüklerken geldikleri klasörde bir an durunca biçimler imlecin çevresinde açılır. Bir biçimde uzun durunca dönüştürme ayarları açılır.")),
        s.menu.convert_ring,
        |s, v| s.menu.convert_ring = v,
        move || {
            use crate::settings::RingClick as R;
            vec![Kid::of(sub(
                &pp,
                t!("Halkayı açan tıklama"),
                Some(t!("Bir tuş seçilince tek başına orta tıklama burada da öteki dosyalardaki işini yapar. Sürüklenen dosyalar halkayı her durumda açar.")),
                dropdown(
                    "convert-ring-click",
                    &pp,
                    ring_click,
                    vec![
                        (R::Wheel, t!("Orta tıklama").to_string()),
                        (R::Ctrl, t!("Ctrl+orta tıklama").to_string()),
                        (R::Shift, t!("Shift+orta tıklama").to_string()),
                        (R::Alt, t!("Alt+orta tıklama").to_string()),
                    ],
                    |s, v| s.menu.convert_ring_click = v,
                ),
            ))]
        },
        cx,
    ));
    v.push(card(
        p,
        L::Zap,
        t!("Menüyü önceden hazırla"),
        Some(t!("İşaretçi bir öğenin üzerinde durunca menüsü arka planda hazırlanır; sağ tık onu hemen açar. Windows'un kabuk uzantıları sağ tıklanmayan öğeler için de çalışır.")),
        sw("prepare-menu", p, s.menu.prepare_on_hover, |s, v| s.menu.prepare_on_hover = v),
    ));

    // Mouse and touchpad (design 1.9.3, M20): the scrolling switch, and Ctrl+wheel and the pinch from Layout and sorting, where
    // people did not look for what a mouse does
    part_at(v.len(), Sub::Scrolling);
    v.push(card(p, L::ChevronsUpDown, t!("Akıcı kaydırma"), Some(t!("Satır satır atlamak yerine kısa bir kayışla kaydırır")), sw("smooth", p, s.smooth_scroll, |s, v| s.smooth_scroll = v)));
    v.push(ctrl_wheel_card(p, s));
    v.push(card(
        p,
        L::MousePointer,
        t!("Dokunmatik yüzeyle sıkıştırınca boyut değişsin"),
        Some(t!("Açıkken iki parmakla sıkıştırmak veya açmak öğe boyutunu değiştirir (Ctrl+tekerlek gibi). Kapalıyken hareket yoksayılır.")),
        sw("pinch-zoom", p, s.pinch_zoom, |s, v| s.pinch_zoom = v),
    ));
    v.push(card(
            p,
            L::MousePointer,
            t!("İki parmakla kaydırarak geri veya ileri git"),
            Some(t!("Dosya listesinde sağa kaydırınca geri, sola kaydırınca ileri gider. Yatay kaydırılabilen görünümlerde liste kayar.")),
            sw("swipe-history", p, s.swipe_history, |s, v| s.swipe_history = v),
        ));
    // HyperMouse: the pointer's motion blur and shake to find, both drawn by the `--cursor-blur` helper (cursor_blur)
    part_at(v.len(), Sub::HyperMouse);
    v.push(cursor_blur_card(p, s, cx));
    let (pp, shake_size) = (*p, s.cursor_shake_size);
    v.push(toggle_expander(
        "cursor-shake",
        p,
        L::ScanEye,
        t!("Sallayınca imleci büyüt"),
        Some(t!("Mac'teki gibi: fareyi hızlıca sağa sola sallayınca imleç büyür, kaybolduğunda kolayca bulunur; durunca eski boyutuna döner.")),
        s.cursor_shake,
        |s, v| s.cursor_shake = v,
        move || {
            vec![Kid::of(sub(
                &pp,
                t!("Büyüyen imlecin boyutu"),
                Some(t!("Sallanırken imlecin kendi boyutunun kaç katına büyüyeceği. En büyük boyutta kenarları biraz yumuşak görünebilir.")),
                dropdown("cursor-shake-size", &pp, shake_size, vec![(35, "3.5×".into()), (50, "5×".into()), (80, "8×".into())], |s, v| s.cursor_shake_size = v),
            ))]
        },
        cx,
    ));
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
        t!("Dock'ta süs olmasın"),
        Some(t!("Dock ve Başlat menüsü kar ve buz olmadan kalır; dosya yöneticisinin pencereleri ve HyperSearch süslerini korur.")),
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
    let defaults = Settings::default();
    for knob in SnowKnob::ALL {
        let (lo, hi, step) = knob.range();
        let default = SliderDefault { at: ((knob.get(&defaults) - lo) / step) as u8, words: knob.shown(knob.get(&defaults)), back: None };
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
            .child(slider_with_default(spec, Some(default), p, ((value - lo) / step) as u8, hg_focus(cx, knob.id()), slider_dragged(cx, knob.id())))
            .child(div().w(px(40.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(knob.shown(value)))
            .into_any_element();
        rows.push(sub(p, knob.title(), Some(knob.desc()), control));
    }
    let smooth = sw("seasonal-snow-smooth", p, s.seasonal_snow_smooth, |s, v| s.seasonal_snow_smooth = v);
    let smooth_desc = t!("Kar, ekranın yenileme hızında çizilir. Kapalıyken saniyede yaklaşık 30 kez çizilir ve daha az güç harcar.");
    rows.push(sub(p, t!("Akıcı kar"), Some(smooth_desc), smooth));
    shell(p)
        .child(card_body(
            p,
            L::Snowflake,
            t!("Masaüstüne kar yağsın").into(),
            Some(t!("Mevsim sürdükçe duvar kâğıdının üzerine, simgelerin arkasına kar yağar. Tam ekran bir program masaüstünü kapladığında durur.").into()),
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
            rf_ui::a11y::toggle_button(h_flex().id(("drive-hide", i)), format!("{letter}:"), off || forced)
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
            rf_ui::a11y::toggle_button(h_flex().id(("more-hide", i)), crate::i18n::t(label), off)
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
        if !all.iter().any(|(k, _, _)| crate::ctx_menu::hides(h, k)) {
            all.push((h.clone(), rf_win::ctxmenu::readable_label(h).to_string(), None));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let mut row = h_flex().flex_wrap().gap_2().items_center().justify_end();
    if all.is_empty() {
        row = row.child(div().text_sm().text_color(p.text_tertiary).child(t!("Henüz bir menü açılmadı")));
    }
    for (i, (key, shown, origin)) in all.into_iter().enumerate() {
        let off = s.menu.hidden_commands.iter().any(|h| crate::ctx_menu::hides(h, &key));
        let tip: SharedString = match origin {
            Some(CommandOrigin::NewMenu) => t!("Windows 11'in yeni menüsünden").into(),
            Some(CommandOrigin::Classic) => t!("Klasik menüden").into(),
            None => t!("Gizli").into(),
        };
        row = row.child(
            rf_ui::a11y::toggle_button(h_flex().id(("cmd-hide", i)), shown.clone(), off)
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
                            s.menu.hidden_commands.retain(|h| !crate::ctx_menu::hides(h, &key));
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
        t!("Gizlediğiniz program komutları"),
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
            rf_ui::a11y::toggle_button(h_flex().id(("place-hide", i)), name.clone(), true)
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
        t!("Gizli yerler (bulut ve Linux)"),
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
        rf_ui::a11y::toggle_button(div().id(id), label, on)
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
            rf_ui::a11y::radio(div().id(("accent-choice", i)), rf_win::accent::to_hex(c), on)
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
        // (a colour picked here changed nothing and nobody said why: issue 7583)
        Some(if crate::themes::has_accent(p.dark) {
            t!("Kullandığınız tema kendi vurgu rengini getiriyor, bu yüzden buradaki seçim şu an görünmüyor. Temayı değiştirince geçerli olur.")
        } else {
            t!("Düğmelerin, seçimin ve vurguların rengi: Windows'unki, hazır renklerden biri ya da kendi yazdığınız renk.")
        }),
        row.into_any_element(),
    )
}

/// "HyperGlass (GPU only)": the product name, and that it is drawn by the graphics card only.
fn glass_choice_label() -> String {
    format!("HyperGlass ({})", t!("yalnızca GPU"))
}

/// Whether the glass failed because Desktop Duplication answered DXGI_ERROR_UNSUPPORTED: Windows' answer to a program that runs
/// on another graphics card than the one the screen hangs on (two-card laptops). The bare code said nothing to the reader (issue 7331).
fn screen_is_on_the_other_card(why: &str) -> bool {
    why.contains("0x887A0004")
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
    let control = dropdown_then("backdrop", p, shown, choices, |s, v| s.backdrop = v, |v, cx| {
        if v == BackdropPref::Glass {
            crate::settings::set_glass_no_device(false);
            crate::settings::set_glass_card_slow(false);
            crate::glass::chosen(cx);
        }
    });
    let mut notes: Vec<String> = Vec::new();
    if s.backdrop == BackdropPref::Glass {
        match crate::settings::glass_gpu_block() {
            Some(true) => notes.push(t!("HyperGlass yalnızca ekran kartıyla çizilir. Arayüz işlemciyle çizilirken (Sistem › Performans › Çizim) yerine Akrilik kullanılır.").to_string()),
            Some(false) => notes.push(t!("Bu bilgisayarın ekran kartı HyperGlass'ı çizemiyor (Direct3D 11 gerekir); yerine Akrilik kullanılıyor. HyperGlass'ı yeniden seçmek bir kez daha dener.").to_string()),
            None if crate::settings::glass_card_slow() => notes.push(t!("Ekran kartı HyperGlass'a şu an yetişemiyor; bir süre yerine Akrilik kullanılıyor, sonra cam yeniden denenir. Çizim yöntemi olarak ekran kartını seçerseniz (Sistem › Performans › Çizim) cam hep açık kalır.").to_string()),
            // (the theme keeps every window black, issue 45: someone looked for the glass in three places. Discord, 1.3.4)
            None if s.theme == ThemePref::Black => notes.push(t!("“Siyah (OLED)” temasında pencereler bilerek siyah kalır, HyperGlass çizilmez. Camı görmek için başka bir tema seçin.").to_string()),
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
            notes.push(if screen_is_on_the_other_card(&why) {
                t!("HyperGlass ekranın canlı görüntüsünü alamadı, yerine Akrilik kullanılıyor. İki ekran kartlı dizüstülerde rustyfiles diğer kartta çalışınca böyle olur. Windows Ayarlar › Sistem › Ekran › Grafik bölümünde rustyfiles.exe dosyasını ekleyip “Güç tasarrufu” seçeneğini seçin, sonra oturumu kapatıp açın.").to_string()
            } else {
                t!("Cam başlatılamadı: {reason}. Akrilik kullanılıyor.").replace("{reason}", &why)
            });
        }
    }
    shell(p)
        // (the line about Mica is left out where Windows has no Mica to choose)
        .child(card_body(
            p,
            L::Layers,
            t!("Pencere arka planı").into(),
            crate::settings::materials_available().then(|| t!("Mica duvar kâğıdınızdan ton alır; HyperGlass pencerenin arkasındakini gösterir ve ekran görüntülerinde görünmez.").into()),
            Some(control),
        ))
        .children(notes.into_iter().map(|n| div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_secondary).child(n)))
        // with Solid: ClearType text (opaque windows; Mica under it otherwise, so that a switch back is instant). Always on the page,
        // dimmed with the other materials (it was left out, so the search did not find it: design 1.2.2)
        .child({
            let row = sub(
                p,
                t!("ClearType yazı"),
                Some(t!("Pencereler ve düz menüler opak olur, yazılar Windows'un ClearType yumuşatmasıyla çizilir. Yeniden açılan pencerelerde geçerli olur.")),
                sw("solid-cleartype", p, s.solid_cleartype, |s, v| s.solid_cleartype = v),
            );
            if s.backdrop_in_use() == BackdropPref::Solid { row } else { inert_with_line(p, 56., t!("Yalnızca “{x}” açıkken işe yarar.").replace("{x}", t!("Düz")), row) }
        })
        .into_any_element()
}

// ---------------------------------------------------------------- HyperGlass settings

/// "Glass" (design 1.2.2, M15): three set-ups of where HyperGlass is, side by side like the run mode's (`glass_preset`), "Custom"
/// while the rows below make none. Under it, always, the one thing glass costs that people asked about (FAQ #2: OBS, Discord calls).
fn glass_preset_card(p: &Palette, s: &Settings) -> AnyElement {
    use crate::glass_preset::Preset;
    use crate::settings_cards::{Card, cards, glass_preview, note_line, note_pick};
    let now = crate::glass_preset::of(s);
    let pp = *p;
    // (cards with a window and the Dock in each look, design 4.7, M27; what each sets is the card's tip)
    let mut list: Vec<Card> = Preset::ALL
        .into_iter()
        .map(|preset| {
            let line = match preset {
                Preset::Everywhere => t!("Pencere, menüler, Dock, Alt+Tab ve Aç / Kaydet penceresi"),
                Preset::DockOnly => t!("Pencere Mica kalır; Dock ve Alt+Tab cam"),
                Preset::None => t!("Pencere ve Dock düz ya da Mica; kayıt ve ekran paylaşımı için"),
            };
            Card {
                label: glass_preset_name(Some(preset)).into(),
                tip: Some(line.into()),
                preview: Box::new(move |v| glass_preview(&pp, v, Some(preset))),
                selected: now == Some(preset),
                pick: Some(std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                    let before = cx.global::<Settings>().clone();
                    choose_glass(preset, cx);
                    // (a preset stores nothing of its own: every setting it changed is said under the cards, with an Undo)
                    note_pick("glass-preset", before, &[], window, cx);
                })),
            }
        })
        .collect();
    // "Custom" only while the rows below make none of them: it says where the window stands and is not something to pick
    if now.is_none() {
        list.push(Card { label: t!("Özel").into(), tip: Some(t!("Aşağıdaki ayarlar bunlardan birine uymuyor").into()), preview: Box::new(move |v| glass_preview(&pp, v, None)), selected: true, pick: None });
    }
    let desc = t!("Camın nerede olacağını tek seçimle belirleyin; aşağıdaki ayarlar ince ayar için kalır.");
    shell(p)
        .child(card_body(p, L::Sparkles, t!("Cam").into(), Some(desc.into()), None))
        .child({
            note_choices_above(Preset::ALL.map(|preset| glass_preset_name(Some(preset))));
            cards("glass-preset", p, list, true)
        })
        .children(note_line(p, "glass-preset"))
        .child(div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_secondary).child(t!("HyperGlass ekran görüntülerine, kayıtlara ve ekran paylaşımına (OBS, Discord aramaları) girmez. Bunlar için “Cam yok”u seçin.")))
        .into_any_element()
}

/// Applies a Glass preset, from its box or from the Overview's tile.
fn choose_glass(preset: crate::glass_preset::Preset, cx: &mut App) {
    // (as the material list does when HyperGlass is picked: try the graphics card once more, `rf_settings::glass_gpu`)
    if preset == crate::glass_preset::Preset::Everywhere {
        crate::settings::set_glass_no_device(false);
        crate::settings::set_glass_card_slow(false);
    }
    settings::update(cx, |s| crate::glass_preset::apply(s, preset));
    // (the Dock's glass needs the graphics card too)
    if preset != crate::glass_preset::Preset::None {
        crate::glass::chosen(cx);
    }
}

/// A Glass preset's name as its box shows it.
pub(crate) fn glass_preset_name(preset: Option<crate::glass_preset::Preset>) -> &'static str {
    use crate::glass_preset::Preset;
    match preset {
        Some(Preset::Everywhere) => t!("Her yerde cam"),
        Some(Preset::DockOnly) => t!("Yalnızca Dock'ta cam"),
        Some(Preset::None) => t!("Cam yok"),
        None => t!("Özel"),
    }
}

/// The Glass preset as a list, the Overview's tile for the Glass page's boxes (design 4.10): picking one applies it as its box does.
pub(crate) fn glass_preset_select(p: &Palette, s: &Settings) -> AnyElement {
    use crate::glass_preset::Preset;
    let now = crate::glass_preset::of(s);
    select_box("ov-glass", p, glass_preset_name(now), move |_| {
        Preset::ALL.into_iter().map(|preset| Choice::new(glass_preset_name(Some(preset)), now == Some(preset), move |_, cx| if now != Some(preset) { choose_glass(preset, cx) })).collect()
    })
}

/// The HyperGlass sliders, always on the Glass page (they were made only while the window's material was HyperGlass, so someone
/// with Mica could not tune the Dock's glass at all, which reads them too: design 1.2.2). Dimmed, with a line, only while nothing
/// uses HyperGlass: neither the window nor a running Dock with glass islands.
fn hyperglass_tuning(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let window = s.backdrop_in_use() == BackdropPref::Glass || crate::glass::forced();
    let unused = (!(window || crate::dock_page::draws_glass(s))).then_some(t!("Şu an HyperGlass'ı kullanan bir şey yok: pencerenin arka planı HyperGlass değil, Dock da kapalı ya da düz."));
    hyperglass_card(p, s, unused, cx)
}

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

/// The press that holds the slider now was a double click, which put the default back. The hand often moves a little while it presses
/// twice, and that small drag would set the value under the pointer again.
static SLIDER_PUT_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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

/// Where a press puts a slider: under the pointer, or for the second press of a double click (and any after it) at the default, when
/// the slider knows one; and whether it was that.
fn slider_press(under: u8, clicks: usize, default: Option<u8>) -> (u8, bool) {
    match default {
        Some(at) if clicks >= 2 => (at, true),
        _ => (under, false),
    }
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
fn slider(which: Hg, p: &Palette, value: u8, default: u8, focus: FocusHandle, dragging: bool) -> AnyElement {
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
    slider_with_default(spec, Some(SliderDefault { at: default, words: default.to_string(), back: None }), p, value, focus, dragging)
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

/// Where a slider's default is: its position, and the value as the row says it ("100 ms").
#[derive(Clone)]
pub(crate) struct SliderDefault {
    pub at: u8,
    pub words: String,
    /// What a double click does when the default is more than that position: the Dock's opacity goes back to "not set", which follows
    /// the solid background, and not to the number it shows now. `None`: the slider goes to `at`.
    pub back: Option<SliderEnd>,
}

/// The slider of a [`SliderSpec`], with its box and thumb as the HyperGlass sliders have them. It knows its default: a small mark on the
/// track shows where it is, the tip says it, and a double click puts it back, as a double click on the island's edge or a column's edge
/// gives back their usual width. WHY: a slider that had been moved said nowhere what it was before.
pub(crate) fn slider_with_default(spec: SliderSpec, default: Option<SliderDefault>, p: &Palette, value: u8, focus: FocusHandle, dragging: bool) -> AnyElement {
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
        .key_context(crate::actions::SLIDER_CTX)
        .track_focus(&focus)
        .focus(|s| s.border_color(p.accent))
        // (the probe records where the slider is; the mouse events do not carry the element's box)
        .child(canvas(move |b, _, _| b_probe.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full());
    // The mark stands across the track, 3 px out of it on both sides, in the lane the thumb's centre travels. The thumb is drawn over
    // it, so a slider at its default looks as it did.
    let mark = default.as_ref().map(|d| {
        let middle = if liquid { (crate::liquid::SL_BOX_H - 2.0 * crate::liquid::SL_BORDER) / 2.0 } else { 12.0 };
        div().absolute().left(px(thumb_w / 2.0)).right(px(thumb_w / 2.0)).top(px(middle - 5.0)).h(px(10.)).child(
            div().absolute().top_0().left(relative(f32::from(d.at.min(max)) / f32::from(max))).ml(px(-1.)).w(px(2.)).h_full().rounded_full().bg(p.text_tertiary),
        )
    });
    let root = if let Some(group) = group {
        // a 4 px track and a capsule thumb that turns into a glass lens while it is held (no clip anywhere: it overhangs the box)
        let (track, lane) = crate::liquid::slider_parts(id, group, p, SLIDER_W - 2.0 * crate::liquid::SL_BORDER, frac, dragging);
        root.child(track).children(mark).child(lane)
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
                .child(crate::rtl::from_the_left(div()).h_full().rounded_full().bg(p.accent).w(relative(frac))),
        )
        .children(mark)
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
    let default_at = default.as_ref().map(|d| d.at.min(max));
    let back = default.as_ref().and_then(|d| d.back.clone());
    let root = root
        .when_some(default, |d, default| {
            let tip: SharedString = t!("Varsayılan: {x}. Çift tıklayınca geri gelir.").replace("{x}", &default.words).into();
            d.tooltip(move |_, cx| rf_ui::tooltip::text(tip.clone(), cx))
        })
        .on_mouse_down(MouseButton::Left, move |e, window, cx| {
            window.focus(&f_down, cx);
            SLIDER_HELD.store(id, std::sync::atomic::Ordering::Relaxed);
            let b = b_down.get();
            let under = slider_position_at(f32::from(e.position.x), f32::from(b.left()), f32::from(b.size.width), thumb_w, max);
            let (to, put_back) = slider_press(under, e.click_count, default_at);
            SLIDER_PUT_BACK.store(put_back, std::sync::atomic::Ordering::Relaxed);
            match &back {
                Some(back) if put_back => back(cx),
                _ => apply_down(to, cx),
            }
            cx.stop_propagation();
        })
        .on_drag(SliderDrag(id), |_, _, _, cx| cx.new(|_| SliderGhost))
        .on_drag_move(move |e: &DragMoveEvent<SliderDrag>, window, cx| {
            if e.drag(cx).0 == id && !SLIDER_PUT_BACK.load(std::sync::atomic::Ordering::Relaxed) {
                if liquid && HG_DRAG.swap(id, std::sync::atomic::Ordering::Relaxed) != id {
                    // the thumb turns into the held lens at the first step of the drag, even when the value did not change
                    window.refresh();
                }
                // the same box as a click uses (the probe's), so a click and a drag agree on the value under the pointer
                let b = b_drag.get();
                apply_drag(slider_position_at(f32::from(e.event.position.x), f32::from(b.left()), f32::from(b.size.width), thumb_w, max), cx);
            }
        })
        // (the arrows get here only because `actions::SLIDER_CTX` keeps them from the file list's shortcuts)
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

/// A non-interactive visual-only slider (same track & thumb as [`slider_with_default`], dimmed and frozen so it cannot be dragged or focused).
#[cfg(windows)]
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
                .child(crate::rtl::from_the_left(div()).h_full().rounded_full().bg(p.text_secondary).w(relative(frac))),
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

/// The HyperGlass card: five sliders for the look of the glass, each with its value, and a button back to the shipped look. An
/// expander, closed until opened (design 1.2.2: seven rows of fine tuning would otherwise always fill the Glass page). `unused` is
/// the line for while nothing uses HyperGlass: then the rows are dimmed under it, and the header still opens the card.
fn hyperglass_card(p: &Palette, s: &Settings, unused: Option<&'static str>, cx: &mut App) -> AnyElement {
    let reset = button("hg-reset", p, t!("Varsayılana dön"), |_, cx| settings::update(cx, |s| s.reset_hyperglass()));
    let drag_on = cx.has_active_drag();
    if !drag_on {
        // No drag is on: whatever slider the flag still names lost its mouse-up (the page went away with the button down), and must not
        // show as held when some other drag starts.
        HG_DRAG.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
    }
    // (the rows are made inside the expander's call, so the search notes them as its children; the focus handles need `cx` first)
    let focus = Hg::ALL.map(|which| hg_focus(cx, which as usize));
    expander(
        "hyperglass",
        p,
        L::Sparkles,
        t!("HyperGlass ayarları"),
        Some(t!("Cam görünümünü ayarlayın. Değişiklikler açık tüm pencerelerde hemen görünür.")),
        Some(reset),
        move || {
            let mut rows: Vec<AnyElement> = Vec::new();
            let defaults = Settings::default();
            for (which, focus) in Hg::ALL.into_iter().zip(focus) {
                let value = which.get(s);
                // dragged right now: the drag is on and it is this slider's (a flag left over from a drag that ended does not count)
                let dragging = drag_on && HG_DRAG.load(std::sync::atomic::Ordering::Relaxed) == which as usize;
                let control = h_flex()
                    .gap_3()
                    .items_center()
                    .child(slider(which, p, value, which.get(&defaults), focus, dragging))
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
            match unused {
                Some(why) => {
                    let line = div().pl(px(56.)).pr_4().py_2().child(typography::CAPTION.apply(div()).whitespace_normal().text_color(p.text_secondary).child(why)).into_any_element();
                    std::iter::once(line).chain(rows.into_iter().map(inert_row)).collect()
                }
                None => rows,
            }
        },
        cx,
    )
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
    let defaults = Settings::default();
    for knob in BlurKnob::ALL {
        let (lo, hi) = knob.range();
        let default = SliderDefault { at: knob.get(&defaults) - lo, words: knob.shown(knob.get(&defaults)), back: None };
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
            .child(slider_with_default(spec, Some(default), p, value - lo, hg_focus(cx, knob.id()), slider_dragged(cx, knob.id())))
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

/// "Desktop selection fade": how long the desktop selection rectangle takes to fade after the button comes up.
/// The default is KDE Kirigami's short duration (100 ms), as Plasma's rubber band uses; 0 is gone at once.
fn selection_fade_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let value = crate::settings::selection_fade_ms(s);
    let spec = SliderSpec {
        id: 14,
        max: 16,
        big: 4,
        get: std::rc::Rc::new(|cx| (crate::settings::selection_fade_ms(cx.global::<Settings>()) / 25) as u8),
        apply: std::rc::Rc::new(|pos, cx| {
            let v = u16::from(pos) * 25;
            if crate::settings::selection_fade_ms(cx.global::<Settings>()) != v {
                settings::update_live(cx, move |s| s.selection_fade_ms = v);
            }
        }),
        release: Some(std::rc::Rc::new(|cx| settings::update(cx, |_| {}))),
    };
    let default = crate::settings::selection_fade_ms(&Settings::default());
    let default = SliderDefault { at: (default / 25) as u8, words: format!("{default} ms"), back: None };
    let control = h_flex()
        .gap_3()
        .items_center()
        .child(slider_with_default(spec, Some(default), p, (value / 25) as u8, hg_focus(cx, 14), slider_dragged(cx, 14)))
        .child(div().w(px(52.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(format!("{value} ms")))
        .into_any_element();
    card(
        p,
        L::MousePointer,
        t!("Masaüstü seçiminin solması"),
        Some(t!("Bıraktıktan sonra masaüstündeki seçim dikdörtgeninin ne kadar sürede solacağı. Varsayılan, KDE Plasma'nın 100 ms'si; 0 anında kaybolur. Animasyonlar ayarına uyar.")),
        control,
    )
}

/// Percent of the usual speed (`Settings::folder_animation_speed`, `Settings::dock_animation_speed`).
pub(crate) fn animation_speed_choices() -> Vec<(u8, String)> {
    vec![(35, t!("Çok yavaş").into()), (50, t!("Yavaş").into()), (75, t!("Biraz yavaş").into()), (100, t!("Normal").into()), (150, t!("Hızlı").into()), (200, t!("Çok hızlı").into())]
}

/// The speeds above, and `current` among them as a percentage when it is none of them: the file can hold any, and the list would show
/// no name for it.
fn animation_speed_choices_with(current: u8) -> Vec<(u8, String)> {
    let mut all = animation_speed_choices();
    if all.iter().all(|(speed, _)| *speed != current) {
        all.push((current, crate::i18n::pct(f32::from(current))));
        all.sort_by_key(|(speed, _)| *speed);
    }
    all
}

fn appearance(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let mut v: Vec<(AppearanceGroup, AnyElement)> = vec![
        // (four cards with a window in each look, design 4.7, M27: the list said the names only; Black is a released choice, F2)
        (ag(AppearanceGroup::Theme), shell(p)
            .child(card_body(p, L::SunMoon, t!("Tema").into(), None, None))
            .child(crate::settings_cards::pick_cards(
                "theme",
                p,
                s.theme,
                vec![(ThemePref::System, t!("Sistem ayarını kullan").into()), (ThemePref::Light, crate::i18n::tx("Açık", "Light").into()), (ThemePref::Dark, t!("Koyu").into()), (ThemePref::Black, t!("Siyah (OLED)").into())],
                crate::settings_cards::theme_preview,
                true,
                vec!["theme"],
                |s, v| s.theme = v,
            ))
            .into_any_element()),
        (ag(AppearanceGroup::Theme), card(
            p,
            L::Image,
            t!("Dosya ve klasör simgeleri").into(),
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
        (ag(AppearanceGroup::Theme), card(
            p,
            L::Folder,
            t!("HyperGlass simgeler"),
            Some(t!("rustyfiles masaüstündeki klasörler, arkalarındaki duvar kâğıdını büken cam klasörlere dönüşür. Kendi simgesi olan klasörler değişmez; bir simge paketi ya da temanın klasör resmi seçiliyse o kullanılır.")),
            sw("hyperglass-icons", p, s.hyperglass_icons, |s, v| s.hyperglass_icons = v),
        )),
        // Look and feel › Glass and transparency (design 1.2.2, M15): where glass is, then the window's and the menus' materials,
        // then the HyperGlass sliders (the Dock's glass rows follow from the Dock's table, `dock_page::Section::Glass`)
        (ag(AppearanceGroup::Glass), glass_preset_card(p, s)),
        (ag(AppearanceGroup::Glass), backdrop_card(p, s)),
        (ag(AppearanceGroup::Glass), card(
            p,
            L::Layers,
            t!("Menü arka planı"),
            Some(t!("Bağlam menülerinin ve açılır listelerin arka planını belirler. Renkler seçili temayı izler.")),
            dropdown_then(
                "menu-material",
                p,
                s.menu_material,
                vec![
                    (settings::MenuMaterial::Automatic, t!("Pencereyle aynı").into()),
                    (settings::MenuMaterial::Mica, "Mica".into()),
                    (settings::MenuMaterial::MicaAlt, "Mica Alt".into()),
                    (settings::MenuMaterial::Acrylic, t!("Akrilik").into()),
                    (settings::MenuMaterial::Solid, t!("Düz").into()),
                    (settings::MenuMaterial::Glass, "HyperGlass".into()),
                ],
                |s, v| s.menu_material = v,
                |v, cx| {
                    if v == settings::MenuMaterial::Glass {
                        crate::glass::chosen(cx);
                    }
                },
            ),
        )),
        (ag(AppearanceGroup::Glass), hyperglass_tuning(p, s, cx)),
        (ag(AppearanceGroup::Theme), accent_card(p, s)),
        (ag(AppearanceGroup::Theme), accent_parts_card(p, s, cx)),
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
            t!("Aç / Kaydet pencerelerinde yer imleri çubuğu"),
            Some(t!("Yer imleri çubuğu açıkken diğer programların Aç ve Kaydet pencerelerinde de görünür")),
            sw("bookmarks-dialogs", p, s.bookmarks_bar_in_dialogs, |s, v| s.bookmarks_bar_in_dialogs = v),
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
            L::AppWindow,
            t!("Etkin olmayan sekmeler"),
            Some(t!("Etkin olmayan sekmeler arasında ayırıcı çizgi, ince çerçeve ya da yumuşak dolgu gösterir; açık sekmeler birbirinden ayrılır.")),
            dropdown(
                "inactive-tab-style",
                p,
                s.inactive_tab_style,
                vec![
                    (InactiveTabStyle::Off, t!("Kapalı").into()),
                    (InactiveTabStyle::Dividers, t!("Ayırıcı çizgiler").into()),
                    (InactiveTabStyle::ThickDividers, t!("Kalın ayırıcılar").into()),
                    (InactiveTabStyle::Outlines, t!("İnce çerçeve").into()),
                    (InactiveTabStyle::Pills, t!("Yumuşak dolgu").into()),
                ],
                |s, v| s.inactive_tab_style = v,
            ),
        )),
        // (the collapsed column's row was left out, at the end of the group, while vertical tabs were off)
        (ag(AppearanceGroup::Tabs), {
            let (pp, collapsed) = (*p, s.vertical_tabs_collapsed);
            toggle_expander(
                "vertical-tabs",
                p,
                L::PanelLeft,
                t!("Dikey sekmeler"),
                Some(t!("Sekmeler, tarayıcılardaki dikey sekmeler gibi pencerenin solunda bir sütunda durur; üstte bir şeritte değil.")),
                s.vertical_tabs,
                |s, v| s.vertical_tabs = v,
                move || {
                    vec![Kid::of(sub(
                        &pp,
                        t!("Daraltılmış sekme sütunu"),
                        Some(t!("Soldaki sekme sütunu ince bir simge şeridi olur; üstündeki düğmeyle yeniden açılır.")),
                        switch("vertical-tabs-collapsed", &pp, collapsed, move |_, cx| settings::update(cx, |s| s.vertical_tabs_collapsed = !collapsed)),
                    ))]
                },
                cx,
            )
        }),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Activity,
            t!("Animasyonlar"),
            Some(t!("Dock'un simgeleri işaretçinin altında yine büyür, yalnızca yumuşak geçiş olmadan. Büyümeyi durdurmak için: Dock'un görünüşü › Simge büyütme › Kapalı.")),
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
        (ag(AppearanceGroup::Window), selection_fade_card(p, s, cx)),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Layers,
            t!("Klasör geçişleri"),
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
            L::Layers,
            t!("Klasör geçişlerinin hızı"),
            None,
            dropdown("folder-animation-speed", p, s.folder_animation_speed, animation_speed_choices_with(s.folder_animation_speed), |s, v| s.folder_animation_speed = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Layers,
            t!("Sekme değiştirirken de geçiş oynat"),
            Some(t!("Kapalıyken klasör geçişleri yalnızca klasör değiştirirken oynar, açık sekmeler arasında geçerken oynamaz.")),
            sw("folder-animations-on-tabs", p, s.folder_animations_on_tabs, |s, v| s.folder_animations_on_tabs = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Folder,
            t!("Windows Dosya Gezgini gibi görünsün"),
            None,
            sw("windows-file-explorer-theme", p, s.windows_file_explorer_theme, |s, v| s.windows_file_explorer_theme = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Ruler,
            t!("Dosya Gezgini'nin boyutları ve aralıkları"),
            Some(t!("Windows Dosya Gezgini görünümünde onun ölçüleri: listede ve kenar çubuğunda 12 piksel Segoe UI (açık temada siyah), Ayrıntılar satırları 28, kenar çubuğu satırları 32 piksel")),
            sw("explorer-metrics", p, s.explorer_metrics, |s, v| s.explorer_metrics = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Menu,
            t!("Kompakt menüler"),
            Some(t!("Menüler Windows'un kendi menüsü boyutunda olur: daha sık satırlar ve 12 piksel yazı")),
            sw("compact-menus", p, s.compact_menus, |s, v| s.compact_menus = v),
        )),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Menu,
            t!("İmleç çıkınca alt menüleri kapat"),
            Some(t!("İmleç menü ve alt menüden çıktığında açık alt menüleri kısa bir süre sonra kapatır")),
            sw("menu-close-submenu-on-leave", p, s.menu_close_submenu_on_leave, |s, v| s.menu_close_submenu_on_leave = v),
        )),
        // (a part of the File Explorer look, on Window with it: design 1.2.4, M22)
        (ag(AppearanceGroup::Window), card(
            p,
            L::PanelTop,
            t!("Komut çubuğu yalnızca listenin üstünde"),
            Some(t!("Windows Dosya Gezgini görünümünde komut çubuğu kenar çubuğunun üstüne uzanmaz, bu görünüm kapalıyken olduğu gibi yalnızca listenin üstünde durur")),
            sw("commandbar-over-list", p, s.commandbar_over_list, |s, v| s.commandbar_over_list = v),
        )),
        (ag(AppearanceGroup::Toolbar), card(
            p,
            L::House,
            t!("Araç çubuğu Ana Sayfa'da da kalsın"),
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
            t!("Araç çubuğunun yüksekliği"),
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
            t!("Dar kenar çubuğu (yalnızca simgeler)"),
            Some(t!("Açıkken kenar çubuğu dar bir simge şeridine dönüşür ve üstüne gelince açılır. Kenarını sürükleyerek de değiştirebilirsiniz.")),
            sw("sidebar-rail", p, s.sidebar_rail, |s, v| s.sidebar_rail = v),
        )),
        (ag(AppearanceGroup::Sidebar), card(
            p,
            L::PanelLeftOpen,
            t!("Dar kenar çubuğu üzerine gelince açılsın"),
            Some(t!("Kapalıyken simge şeridi dar kalır ve üzerine gelinen simgenin adı gösterilir. Aç / Kaydet penceresinde de geçerlidir.")),
            sw("sidebar-rail-hover", p, s.sidebar_rail_opens_on_hover, |s, v| s.sidebar_rail_opens_on_hover = v),
        )),
        // (issue 3576)
        (ag(AppearanceGroup::Sidebar), card(
            p,
            L::PanelLeft,
            t!("Kenar çubuğu pencere boyunca"),
            Some(t!("Kenar çubuğu pencerenin en üstünden en altına uzanır; sekmeler ve adres çubuğu yanında durur. Dar kenar çubuğunda geçerli değildir.")),
            sw("sidebar-full-height", p, s.sidebar_full_height, |s, v| s.sidebar_full_height = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Rows2,
            t!("Dönüşümlü satır renkleri"),
            Some(t!("Ayrıntılar, Liste ve Sütunlar görünümlerinde satırların biri açık biri koyu olur, yan yana satırlar daha kolay ayırt edilir.")),
            sw("alternating-rows", p, s.alternating_rows, |s, v| s.alternating_rows = v),
        )),
        // (issue 7292)
        (ag(AppearanceGroup::Files), card(
            p,
            L::Rows2,
            t!("Boş alanda da satır renkleri"),
            Some(t!("Dönüşümlü satır renkleri açıkken renkler son öğenin altındaki boş alanda da sürer.")),
            sw("alternating-rows-fill", p, s.alternating_rows_fill, |s, v| s.alternating_rows_fill = v),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Rows3,
            t!("Kılavuz çizgileri"),
            Some(t!("Ayrıntılar görünümünde satırların ve sütunların arasına ince çizgiler çizer. Her klasörde geçerlidir.")),
            dropdown(
                "grid-lines",
                p,
                s.grid_lines,
                vec![
                    (crate::settings::GridLines::Off, t!("Yok").into()),
                    (crate::settings::GridLines::Horizontal, t!("Yatay").into()),
                    (crate::settings::GridLines::Vertical, t!("Dikey").into()),
                    (crate::settings::GridLines::Both, t!("İkisi de").into()),
                ],
                |s, v| s.grid_lines = v,
            ),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::HardDrive,
            t!("Boyut sütununun birimi"),
            Some(t!("Ayrıntılar görünümünde bütün boyutlar aynı birimle yazılır, böylece kolayca karşılaştırılır. Otomatikte her boyut kendine uygun birimle yazılır.")),
            dropdown(
                "size-column-unit",
                p,
                s.size_column_unit,
                vec![
                    (crate::settings::SizeUnit::Auto, t!("Otomatik").into()),
                    (crate::settings::SizeUnit::Bytes, t!("Bayt").into()),
                    (crate::settings::SizeUnit::Kb, rf_core::format::unit_name(1).into()),
                    (crate::settings::SizeUnit::Mb, rf_core::format::unit_name(2).into()),
                    (crate::settings::SizeUnit::Gb, rf_core::format::unit_name(3).into()),
                ],
                |s, v| s.size_column_unit = v,
            ),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::Paintbrush,
            t!("Seçili dosyalar"),
            Some(t!("Seçili dosya ve klasörler vurgu rengiyle bu güçte doldurulur; uzun listelerde daha kolay bulunurlar.")),
            dropdown(
                "selection-accent",
                p,
                s.selection_accent,
                vec![(0u8, t!("Sade gri").to_string()), (20, "20 %".to_string()), (35, "35 %".to_string()), (50, "50 %".to_string())],
                |s, v| s.selection_accent = v,
            ),
        )),
        (ag(AppearanceGroup::Files), card(
            p,
            L::MoveVertical,
            t!("Son öğenin ötesine kaydır"),
            Some(t!("Pencereye sığmayan bir liste, son satırı en üste gelene kadar kaydırılabilir. Altında kalan boş yere sağ tıklayabilir veya dosya bırakabilirsiniz.")),
            sw("scroll-past-end", p, s.scroll_past_end, |s, v| s.scroll_past_end = v),
        )),
        // (the style row is the heatmap's own, under its switch: it was a card beside it that did nothing with the heatmap off)
        (ag(AppearanceGroup::Files), {
            let (pp, style, date, dialogs) = (*p, s.heatmap_style, s.heatmap_date, s.heatmap_in_dialogs);
            toggle_expander(
                "heatmap",
                p,
                L::CalendarClock,
                t!("Son değişiklikler ısı haritası"),
                Some(t!("Her öğenin kutusu ne kadar yakın zamanda değiştirildiğine göre hafifçe renklenir: en yeniler kırmızı, sonra turuncu, sarı, yeşil ve mavi; beş yıl ve daha eski olanlar mor. Sırala ve gruplandır menüsünden de açılıp kapatılır.")),
                s.heatmap,
                |s, v| s.heatmap = v,
                move || {
                    vec![
                        Kid::of(sub(
                            &pp,
                            t!("Isı haritası stili"),
                            Some(t!("Tüm satır: öğenin kutusu renklenir. Yaş sütunu: Ayrıntılar görünümünde yaş, renkli bir kutuyla ayrı bir sütunda gösterilir ve satırlar sade kalır; diğer görünümlerde satır renklenmeye devam eder.")),
                            dropdown(
                                "heatmap-style",
                                &pp,
                                style,
                                vec![(crate::settings::HeatStyle::Row, t!("Tüm satır").into()), (crate::settings::HeatStyle::Column, t!("Yaş sütunu").into())],
                                |s, v| s.heatmap_style = v,
                            ),
                        )),
                        Kid::of(sub(
                            &pp,
                            t!("Isı haritası tarihi"),
                            Some(t!("Yedekten geri yüklenen dosyalar yeni oluşturulmuş sayılır ve yeni görünür. Yalnızca değiştirme tarihi seçilirse gerçek yaşlarıyla renklenirler.")),
                            dropdown(
                                "heatmap-date",
                                &pp,
                                date,
                                vec![(crate::settings::HeatDate::Latest, t!("En yenisi (değiştirme veya oluşturma)").into()), (crate::settings::HeatDate::Modified, t!("Yalnızca değiştirme tarihi").into())],
                                |s, v| s.heatmap_date = v,
                            ),
                        )),
                        Kid::of(sub(
                            &pp,
                            t!("Aç ve Kaydet pencerelerinde de"),
                            Some(t!("Kapalıyken bu pencerelerde öğeler renklenmez, seçili olanlar daha kolay görünür.")),
                            sw("heatmap-dialogs", &pp, dialogs, |s, v| s.heatmap_in_dialogs = v),
                        )),
                    ]
                },
                cx,
            )
        }),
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
            L::MoveHorizontal,
            t!("Döşemeler satırı doldurur"),
            Some(t!("Izgara ve Kartlar'da döşemeler pencereyle genişler; sağda boş yer kalmaz")),
            sw("grid-fill-width", p, s.grid_fill_width, |s, v| { s.grid_fill_width = v; if v { s.grid_center = false; } }),
        )),
        (ag(AppearanceGroup::Files), card(p, L::MoveHorizontal, t!("Döşemeleri ortala"), None, sw("grid-center", p, s.grid_center, |s, v| { s.grid_center = v; if v { s.grid_fill_width = false; } }))),
        (ag(AppearanceGroup::Window), card(
            p,
            L::Image,
            t!("rustyfiles'ın kendi simgesi"),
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
                rf_ui::a11y::radio(v_flex().id(("tint", id)), label.clone(), selected)
                    .min_w_0()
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
            // (as many side by side as fit, over the whole row)
            let cols = crate::settings_cards::columns(crate::settings_cards::room(), TINTS.len() + 1, 96.);
            let mut grid = div().px_4().py_3().grid().grid_cols(cols as u16).gap_2();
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
                    t!("Resmin belirginliği"),
                    None,
                    dropdown(
                        "bg-opacity",
                        &pp,
                        (opacity * 100.).round() as u32,
                        [10u32, 20, 35, 50].map(|v| (v, crate::i18n::pct(v as f32).into())).to_vec(),
                        |s, v| s.background_opacity = v as f32 / 100.,
                    ),
                ),
                sub(&pp, t!("Resmi kaldır"), None, button("bg-clear", &pp, t!("Kaldır"), |_, cx| settings::update(cx, |s| s.background_image = None))),
            ]
        },
        cx,
    )));
    // whose drawings the interface's own icons are
    v.push((ag(AppearanceGroup::Theme), card(
        p,
        L::LayoutGrid,
        t!("Arayüz simgeleri"),
        Some(t!("Düğmelerde, menülerde ve ayarlarda kullanılan çizimler. Dosya ve klasör simgeleri değişmez.")),
        dropdown(
            "interface-icons",
            p,
            s.interface_icons,
            vec![(settings::InterfaceIcons::Lucide, t!("Lucide (varsayılan)").into()), (settings::InterfaceIcons::Hugeicons, "Hugeicons".into())],
            |s, v| s.interface_icons = v,
        ),
    )));
    // the theme folder: colours and icons of the user's own (issues 93 and 94)
    let themes = crate::themes::list();
    let cur_theme = s.theme_folder.clone();
    let none = t!("Yok").to_string();
    let shown_theme = if cur_theme.is_empty() { none.clone() } else { cur_theme.clone() };
    v.push((ag(AppearanceGroup::Theme), card(
        p,
        L::Palette,
        t!("Kurulu tema"),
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
    // file names coloured by their type, with the theme folder's [[file_colors]] (issue 2324)
    v.push((ag(AppearanceGroup::Theme), card(
        p,
        L::FileType,
        t!("Dosya adlarını türüne göre renklendir"),
        Some(t!("Dosya adı, tema klasörünün theme.toml dosyasında uzantısına verdiği rengi alır ([[file_colors]], GitHub'da docs/themes.md). Klasörler olağan renginde kalır.")),
        sw("file-type-colors", p, s.file_type_colors, |s, v| s.file_type_colors = v),
    )));
    // separate theme icon for empty local folders (`icons\folder-empty`, issue 3583)
    v.push((ag(AppearanceGroup::Theme), card(
        p,
        L::Folder,
        t!("Boş klasörler için ayrı tema simgesi kullan"),
        Some(t!("Açıkken, seçili tema klasöründeki icons\\folder-empty simgesi boş yerel klasörlerde kullanılır.")),
        sw("theme-empty-folder-icon", p, s.theme_empty_folder_icon, |s, v| s.theme_empty_folder_icon = v),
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
    // Text and spacing (design 1.2.3, M22): the sidebar's text size and rows and the compact window, three of the five "compact"
    // places, meet the font and the text size here; the other two are linked (`settings_related`)
    v.push((ag(AppearanceGroup::Text), card(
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
    )));
    v.push((ag(AppearanceGroup::Text), card(
        p,
        L::PanelLeft,
        t!("Kenar çubuğunda simge boyutu"),
        Some(t!("Yalnızca kenar çubuğundaki simgelerin boyutu; satırlar ve yazılar değişmez")),
        dropdown(
            "sidebar-icon-size",
            p,
            u32::from(s.sidebar_icon_px),
            vec![(16, t!("Normal").into()), (20, t!("Büyük").into()), (24, t!("Çok büyük").into())],
            |s, v| s.sidebar_icon_px = v as u16,
        ),
    )));
    v.push((ag(AppearanceGroup::Text), card(
        p,
        L::Minimize2,
        t!("Kompakt pencere"),
        Some(t!("Sekmeler, adres çubuğu ve komut çubuğu daha ince olur, içerik pencerenin sağına ve altına kadar uzanır. Simgeler ve yazılar aynı boyda kalır.")),
        sw("compact-window", p, s.compact_window, |s, v| s.compact_window = v),
    )));
    v.push((ag(AppearanceGroup::Text), card(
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
    )));
    v.push((ag(AppearanceGroup::Window), card(p, L::PanelBottom, t!("Durum çubuğunu göster"), None, sw("statusbar", p, s.show_statusbar, |s, v| s.show_statusbar = v))));
    v.push((ag(AppearanceGroup::Window), card(
        p,
        L::Clock,
        t!("Durum çubuğunda toplam medya süresi"),
        Some(t!("Video veya ses dosyaları seçildiğinde durum çubuğunda toplam süreyi gösterir")),
        sw("statusbar-media-duration", p, s.statusbar_media_duration, |s, v| s.statusbar_media_duration = v),
    )));
    // (a status bar row, from Performance, M22: it shows something in the window and makes nothing faster)
    v.push((ag(AppearanceGroup::Window), card(
        p,
        L::Activity,
        t!("Durum çubuğunda performans bilgisi"),
        Some(t!("Klasörün listelenme süresi ve çizim yöntemi (GPU / CPU)")),
        sw("perf-info", p, s.show_perf_info, |s, v| s.show_perf_info = v),
    )));
    v.push((ag(AppearanceGroup::Window), card(
        p,
        L::PanelTop,
        t!("Pencere başlığında \" - rustyfiles\" gizle"),
        Some(t!("Görev çubuğu ve Alt+Tab'da yalnızca klasör adı görünür")),
        sw("hide-app-name-in-title", p, s.hide_app_name_in_title, |s, v| s.hide_app_name_in_title = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(p, L::PanelRight, t!("Önizleme paneli"), Some("Alt+P"), sw("preview", p, s.preview_open, |s, v| s.preview_open = v))));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        if s.preview_position == rf_core::previewpane::PreviewPos::Right { L::PanelRight } else { L::PanelBottom },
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
        L::FileImage,
        t!("Önizleme histogramı"),
        Some(t!("Sağdaki bölmede önizleme piksellerinin RGB dağılımını gösterir")),
        sw("preview-histogram", p, s.preview_histogram, |s, v| s.preview_histogram = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FolderOpen,
        t!("Önizlemede klasör içeriği"),
        Some(t!("Seçilen klasörün içindeki dosya ve klasörleri önizleme panelinde listeler")),
        sw("preview-folder-contents", p, s.preview_folder_contents, |s, v| s.preview_folder_contents = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Play,
        t!("Videolar kendiliğinden oynasın"),
        Some(t!("Önizleme panelinde seçilen video dosyaları kendiliğinden oynamaya başlar")),
        sw("preview-autoplay-video", p, s.preview_autoplay_video, |s, v| s.preview_autoplay_video = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Volume2,
        t!("Ses dosyaları kendiliğinden oynasın"),
        Some(t!("Önizleme panelinde seçilen ses dosyaları kendiliğinden oynamaya başlar")),
        sw("preview-autoplay-audio", p, s.preview_autoplay_audio, |s, v| s.preview_autoplay_audio = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::PanelRight,
        t!("Pencere darken önizleme paneli"),
        Some(t!("Dar ya da dikey ekranlarda önizleme panelinin ne yapacağı")),
        dropdown(
            "preview-narrow-mode",
            p,
            s.preview_narrow_mode,
            vec![
                (crate::settings::NarrowPreviewMode::Hide, t!("Kapanır").into()),
                (crate::settings::NarrowPreviewMode::Float, t!("Listenin üstünde yüzer").into()),
                (crate::settings::NarrowPreviewMode::Normal, t!("Yerinde kalır").into()),
            ],
            |s, v| s.preview_narrow_mode = v,
        ),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FileDiff,
        t!("Önizlemede iki dosyayı karşılaştır"),
        Some(t!("İki dosya seçiliyken (ya da bölünmüş sekmenin her panelinde birer dosya) önizleme farklarını göstermeyi önerir")),
        sw("preview-compare", p, s.preview_compare, |s, v| s.preview_compare = v),
    )));
    #[cfg(windows)]
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Images,
        t!("Sonraki resmi önceden yükle"),
        Some(t!("Önizleme panelinde resimlere göz atarken ilerlediğiniz yöndeki komşu resmi önceden hazırlar (JPEG, PNG, WebP, HEIC, AVIF, JPEG XL)")),
        sw("preview-prefetch-jpeg", p, s.preview_prefetch_jpeg, |s, v| s.preview_prefetch_jpeg = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FileText,
        t!("PDF dosyalarını rustyfiles gösterir"),
        Some(t!("Önizleme PDF'leri DirectLook gibi kendisi çizer; kurulu PDF programının önizlemesi (araç çubuğu, araması) kullanılmaz")),
        sw("preview-pdf-own", p, s.preview_pdf_own, |s, v| s.preview_pdf_own = v),
    )));
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::FileText,
        t!("Office dosyalarını rustyfiles okusun"),
        Some(t!("Bu dosyalar Office önizlemesi yerine rustyfiles'ın okuduğu metinle hemen gösterilir; internetten indirilen dosyalar her zaman")),
        dropdown(
            "preview-office-reader",
            p,
            s.preview_office_reader,
            vec![
                (crate::settings::OfficeReader::Downloaded, t!("Yalnızca indirilenler").into()),
                (crate::settings::OfficeReader::Sheets, t!("Excel dosyaları").into()),
                (crate::settings::OfficeReader::All, t!("Tüm Office dosyaları").into()),
            ],
            |s, v| s.preview_office_reader = v,
        ),
    )));
    #[cfg(windows)]
    v.push((ag(AppearanceGroup::Preview), card(
        p,
        L::Globe,
        t!("HTML dosyalarını sayfa olarak göster"),
        Some(t!("Önizleme panelinde ve DirectLook'ta metin yerine, Windows'un bu dosyalar için kullandığı önizlemeyle. Windows'un kendi önizlemesi eskidir: resimleri ve betikleri atlar, yeni sayfalar farklı görünebilir. Başka bir programın önizlemesi, dosya seçilince betik çalıştırabilir ve internetten içerik yükleyebilir.")),
        sw("preview-html-page", p, s.preview_html_page, |s, v| s.preview_html_page = v),
    )));
    // Window › Windows' own icons (design 1.2.4, M22): the three switches for Windows' own pictures meet here; they were on the
    // Sidebar, Toolbar and right-click menu pages. The File Explorer look has them anyway: there they are dimmed and say so (they
    // were left out, and people did not find them again)
    let explorer_look = s.windows_file_explorer_theme;
    let in_explorer_look = |row: AnyElement| if explorer_look { inert_with_line(p, 50., t!("Dosya Gezgini görünümünde zaten açık."), row) } else { row };
    // the sidebar's rows and the tabs with Windows' own pictures, as the Explorer look has them (issue 1211)
    v.push((ag(AppearanceGroup::WinIcons), in_explorer_look(card(
        p,
        L::Image,
        t!("Windows'un simgeleri: kenar çubuğunda ve sekmelerde"),
        Some(t!("Kenar çubuğunun satırlarında ve sekmelerde Windows Dosya Gezgini'nin simgeleri")),
        sw("sidebar-win-icons", p, s.sidebar_windows_icons, |s, v| s.sidebar_windows_icons = v),
    ))));
    // the toolbar's (issue 382): they do something only while the toolbar is shown
    let toolbar_icons = card(
        p,
        L::Image,
        t!("Windows'un simgeleri: araç çubuğunda"),
        Some(t!("Araç çubuğunda Windows Dosya Gezgini'nin simgeleri")),
        sw("tb-win-icons", p, s.toolbar_windows_icons, |s, v| s.toolbar_windows_icons = v),
    );
    let toolbar_icons = needs_on(p, "tb-win-icons-toolbar", s.show_toolbar || explorer_look, &crate::settings_keys::title_now(t!("Araç çubuğunu göster (Ctrl+Shift+B)"), s), toolbar_icons, |_, cx| settings::update(cx, |s| s.show_toolbar = true));
    v.push((ag(AppearanceGroup::WinIcons), in_explorer_look(toolbar_icons)));
    // the right-click menus' without the rest of the Explorer look (issue 407)
    v.push((ag(AppearanceGroup::WinIcons), in_explorer_look(card(
        p,
        L::Image,
        t!("Windows'un simgeleri: menülerde"),
        Some(t!("Sağ tık menülerinde Windows Dosya Gezgini'nin simgeleri, görünümün geri kalanı değişmeden")),
        sw("menu-win-icons", p, s.menu_windows_icons, |s, v| s.menu_windows_icons = v),
    ))));
    let hidden = s.sidebar_hidden.clone();
    let libs = s.show_libraries;
    let user_folders = s.sidebar_user_folders;
    let recent = s.sidebar_recent;
    let groups_on = s.sidebar_groups_on;
    let projects_on = s.projects_on;
    let space = s.sidebar_drive_space;
    let bars = s.sidebar_drive_bars;
    let free = s.sidebar_drive_free;
    let eject = s.sidebar_eject_button;
    let net_apart = s.sidebar_network_drives_apart;
    let recycle_place = s.sidebar_recycle_place;
    let follow_pins = s.sidebar_tree_follow_pins;
    let close_others = s.sidebar_tree_close_others;
    let hide_profile = s.sidebar_tree_hide_profile;
    let tree_per_tab = s.sidebar_tree_per_tab;
    let (tree_on, tree_follow, pins_tree) = (s.sidebar_tree, s.sidebar_tree_follow, s.sidebar_pins_tree);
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
                // (issue 3576)
                sub(&pp, t!("Ana Sayfa"), Some(t!("En üstteki satır; kapalıyken adres çubuğundaki ev düğmesi yine oraya götürür")), switch("sb-home-shown", &pp, shown("home"), {
                    let on = shown("home");
                    move |_, cx| settings::update(cx, |s| show_section(s, "home", !on))
                })),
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
                sub(&pp, t!("Projeler"), Some(t!("Sabitlenen klasör takımları; her seferinde biri gösterilir. Değiştirmek için sabitlenenlerin başlığına tıklayın.")), switch("sb-projects", &pp, projects_on, move |_, cx| {
                    settings::update(cx, |s| {
                        // (off, the folders pinned outside the projects are back)
                        crate::projects::open(s, None);
                        s.projects_on = !projects_on;
                    })
                })),
                sub(&pp, t!("Sürücüler"), None, switch("sb-drives", &pp, shown("drives"), {
                    let on = shown("drives");
                    move |_, cx| settings::update(cx, |s| show_section(s, "drives", !on))
                })),
                sub(&pp, t!("Sürücülerin doluluk çubuğu"), Some(t!("Her sürücünün adının altında ne kadarının dolu olduğunu gösteren ince çubuk")), switch("sb-drive-bars", &pp, bars, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_bars = !bars)
                })),
                sub(&pp, t!("Sürücü alanı sayıyla"), Some(t!("Her sürücünün çubuğunun altında kullanılan ve toplam alan")), switch("sb-drive-space", &pp, space, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_space = !space)
                })),
                sub(&pp, t!("Boş alanı göster"), Some(t!("Sayılar kullanılan yerine boş alanı ve toplamı söyler")), switch("sb-drive-free", &pp, free, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_drive_free = !free)
                })),
                sub(&pp, t!("Güvenle çıkar düğmesi"), Some(t!("USB sürücülerin ve disklerin satırının sonunda; kapalıyken Güvenle çıkar yalnızca sağ tık menüsündedir")), switch("sb-eject", &pp, eject, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_eject_button = !eject)
                })),
                // phones and cameras, apart from the drives (issue 4976)
                sub(&pp, t!("Cihazlar"), None, switch("sb-devices", &pp, shown("devices"), {
                    let on = shown("devices");
                    move |_, cx| settings::update(cx, |s| show_section(s, "devices", !on))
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
                    Some(t!("En altta Ayarlar'ın üstünde, listede Etiketler'in altında (hyperdownload ile birlikte) ya da sabitlenmiş klasörlerin arasında")),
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
                sub(&pp, t!("Diğer dalları kapat"), Some(t!("Açık klasörü izle seçeneği açıkken başka bir klasöre ya da sekmeye geçtiğinizde ağaçta o klasöre gitmeyen dallar kapanır")), switch("sb-tree-close-others", &pp, close_others, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree_close_others = !close_others)
                })),
                sub(&pp, t!("Sabitlenen klasörleri ağaçta göster"), Some(t!("Açık klasörü izle seçeneği açıkken sabitlenmiş bir klasöre gittiğinizde ağaçta o klasör seçilir ve görünür yere kaydırılır")), switch("sb-tree-follow-pins", &pp, follow_pins, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree_follow_pins = !follow_pins)
                })),
                sub(&pp, t!("Klasör ağacında kullanıcı klasörünü gizle"), Some(t!("Klasör ağacında yalnızca sürücüleri gösterir; üstteki kullanıcı profili klasörünü kaldırır")), switch("sb-tree-hide-profile", &pp, hide_profile, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree_hide_profile = !hide_profile)
                })),
                sub(&pp, t!("Her sekmenin kendi ağacı olsun"), Some(t!("Her sekmede ağacın açık klasörlerini, seçili klasörünü ve kaydırma konumunu ayrı tutar")), switch("sb-tree-per-tab", &pp, tree_per_tab, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_tree_per_tab = !tree_per_tab)
                })),
                sub(&pp, t!("Sabitlenen klasörler yerinde açılsın"), Some(t!("Sabitlenenler başlığı kalkar ve klasörler hep görünür; her birinin yanındaki ok alt klasörlerini yerinde açar")), switch("sb-pins-tree", &pp, pins_tree, move |_, cx| {
                    settings::update(cx, |s| s.sidebar_pins_tree = !pins_tree)
                })),
            ]
        },
        cx,
    )));
    // beside the sidebar's folder history row (its Clear is in the expander above; a list is no expander's child, design 4.4)
    let history_title = t!("Klasör geçmişine alınmayan klasörler");
    let history_desc = t!("Bu klasörlere ve altlarına yapılan ziyaretler kaydedilmez; eklenen klasörün geçmişteki kayıtları da silinir.");
    note_setting(history_title, Some(history_desc));
    v.push((ag(AppearanceGroup::Sidebar), folder_list(
        p,
        ("history-excl-rm", "history-excl-add"),
        history_title,
        history_desc.to_string(),
        t!("Klasör geçmişine alınmayacak klasör"),
        &s.history_excluded,
        |s| &mut s.history_excluded,
        None,
    )));
    let (bar_hidden, bar_extra) = (s.toolbar_hidden.clone(), s.toolbar_extra.clone());
    let commands = s.toolbar_commands.clone();
    let explorer = s.windows_file_explorer_theme;
    let bar_order = crate::toolbar_layout::order(&s.toolbar_order, explorer);
    let bar_looks = s.toolbar_look.clone();
    let icon_size = s.toolbar_icon_size;
    // the switch and the buttons it shows stand together (issue 111)
    v.push((ag(AppearanceGroup::Toolbar), key_card(p, s, L::PanelTop, t!("Araç çubuğunu göster (Ctrl+Shift+B)"), None, sw("toolbar", p, s.show_toolbar, |s, v| s.show_toolbar = v))));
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
            const BUTTONS: [(&str, &str, &str, bool); 41] = [
                ("new", "tb-new", "Yeni", false),
                ("newfolder", "tb-newfolder", "Yeni klasör", true),
                ("cut", "tb-cut", "Kes", false),
                ("copy", "tb-copy", "Kopyala", false),
                ("paste", "tb-paste", "Yapıştır", false),
                ("rename", "tb-rename", "Yeniden adlandır", false),
                ("share", "tb-share", "Paylaş", false),
                ("ferry", "tb-ferry", "Ferry ile gönder", true),
                ("rotateleft", "tb-rotateleft", "Sola döndür", true),
                ("rotateright", "tb-rotateright", "Sağa döndür", true),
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
                ("organize", "tb-organize", "Klasörü düzenle", true),
                ("viewdetails", "tb-viewdetails", "Ayrıntılar görünümü", true),
                ("viewlist", "tb-viewlist", "Liste görünümü", true),
                ("viewcards", "tb-viewcards", "Kart görünümü", true),
                ("viewgrid", "tb-viewgrid", "Izgara görünümü", true),
                ("viewphotos", "tb-viewphotos", "Fotoğraf görünümü", true),
                ("viewcolumns", "tb-viewcolumns", "Sütun görünümü", true),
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
            // (Windows' own pictures and the pictures in the accent colour are with their kind now: Window › Windows' own icons and
            // the accent colour of Theme and colours, M22)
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
                // (View's button: "Görünüm" is "Appearance" in English, which is also a category of Settings; design 2.3)
                let label = if key == "view" { crate::i18n::tx("Görünüm", "View") } else { crate::i18n::t(label) };
                rows.push(sub_icon(&pp, toolbar_icon_of(key), label, None, controls.into_any_element()));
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
    let home_hidden = s.home_hidden.clone();
    let recent_arrivals = s.recent_arrivals;
    let filter_enabled = s.recent_filter_enabled;
    let recent_rules = Rules::read(&s.recent_excluded_exts, &s.recent_paused_exts);
    let split_drives = s.home_split_drives;
    v.push((AppearanceGroup::Home, card(
        p,
        L::Monitor,
        t!("Ana sayfanın adı \"Bu bilgisayar\" olsun"),
        Some(t!("Kenar çubuğunda, sekmede ve adres çubuğunda Ana Sayfa yerine Bu bilgisayar yazar.")),
        sw("home-this-pc", p, s.home_as_this_pc, |s, v| s.home_as_this_pc = v),
    )));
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
            rows.push(sub(
                &pp,
                t!("Son kullanılanlarda dosya uzantılarını filtrele"),
                Some(t!("Yalnızca Ana Sayfa'daki listeyi etkiler. Dosyalar klasörlerinde görünmeye devam eder.")),
                switch("hm-recent-filter", &pp, filter_enabled, move |_, cx| settings::update(cx, |s| s.recent_filter_enabled = !filter_enabled)),
            ));
            rows.extend(recent_extension_rows(&pp, filter_enabled, &recent_rules));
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
    Glass,
    Text,
    Window,
    WinIcons,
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
            Self::Theme => Sub::AppearanceTheme,
            Self::Text => Sub::AppearanceText,
            Self::Glass => Sub::AppearanceGlass,
            Self::Window | Self::WinIcons => Sub::AppearanceWindow,
            Self::Tabs => Sub::Tabs,
            Self::Toolbar => Sub::AppearanceBars,
            Self::Sidebar => Sub::AppearanceSidebar,
            Self::Files => Sub::FilesView,
            Self::Preview => Sub::FilesPreview,
            Self::Home => Sub::AppearanceHome,
        }
    }

    const ALL: [AppearanceGroup; 11] = [Self::Theme, Self::Glass, Self::Text, Self::Window, Self::WinIcons, Self::Tabs, Self::Toolbar, Self::Sidebar, Self::Files, Self::Preview, Self::Home];

    fn title(self) -> &'static str {
        match self {
            Self::Theme => t!("Tema"),
            Self::Glass => t!("Cam ve saydamlık"),
            Self::Text => t!("Yazı"),
            Self::Window => t!("Pencere"),
            Self::WinIcons => t!("Windows'un kendi simgeleri"),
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
    out.sort_by_cached_key(|a| (a.to_lowercase(), a.clone()));
    out.dedup();
    out
}

/// Layout and sorting's first row (design 1.4.2, M17): the defaults below reach only the folders whose layout was never changed, and
/// nothing said so (R2: issues 4053, 2949, 3302, 893, discussion 2421); its button lets the folders' own layouts go.
fn apply_layout_card(p: &Palette) -> AnyElement {
    card(
        p,
        L::CopyCheck,
        t!("Düzenini değiştirdiğiniz klasörler kendi düzenini korur"),
        Some(t!("Sütunlar, bir klasörde sütun seçene kadar buradaki anahtarları izler; genişlikleri ve sıraları her klasörde kalır.")),
        button("apply-layout-all", p, t!("Bunları şimdi her klasöre uygula"), confirm_apply_layout),
    )
}

/// Asks before the folders forget their layouts (it cannot be undone: each layout was the folder's own choice).
fn confirm_apply_layout(window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let n = crate::layouts::folder_layout_count(cx);
    if n == 0 {
        // nothing to forget: an "Apply" beside Cancel would only promise a change that does not come, so the message gets one button
        crate::prompt::notice(t!("Her klasöre uygula"), t!("Kendi düzenini hatırlayan bir klasör yok: her klasör buradaki varsayılanlarla açılıyor.").to_string(), window, cx);
        return;
    }
    let message = crate::organizer::plural(
        n,
        t!("Kendi düzenini hatırlayan 1 klasör onu unutur ve yeniden açılınca buradaki düzeni, boyutları, sıralamayı ve gruplamayı alır. Sütunları kalır."),
        t!("Kendi düzenini hatırlayan {n} klasör onu unutur ve yeniden açılınca buradaki düzeni, boyutları, sıralamayı ve gruplamayı alır. Sütunları kalır."),
    );
    crate::prompt::show(
        t!("Her klasöre uygula"),
        Some(message),
        None,
        vec![
            Button::new(t!("Uygula"), Kind::Danger, move |_, window, cx| {
                crate::layouts::forget_folder_layouts(cx);
                window.refresh();
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Where the accent colour shows besides its own places (design 1.2.1, M22): the window's top, each part on its own switch
/// (2026-12-14), and the toolbar's pictures (issue 413), which were on the Toolbar page. Under the accent colour: one cluster for the
/// three "accent" ideas that were on two pages.
fn accent_parts_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let pp = *p;
    let accent_parts = [s.accent_active_tab, s.accent_address_bar, s.accent_commandbar];
    let accent_icons = s.toolbar_accent_icons;
    let toolbar_shown = s.show_toolbar;
    let toolbar_title = crate::settings_keys::title_now(t!("Araç çubuğunu göster (Ctrl+Shift+B)"), s);
    expander(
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
            let mut rows: Vec<AnyElement> = PARTS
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
                .collect();
            // the toolbar's pictures in the accent colour (issue 413): they are drawn only while the toolbar is shown (the command bar
            // is not drawn without it, workspace.rs), so the row waits for that switch as the toolbar's Windows icons do (design 1.2.1)
            let icons = sub(
                &pp,
                t!("Simgeler vurgu renginde"),
                Some(t!("Araç çubuğunun simgeleri Windows'un vurgu renginde, Files'taki gibi")),
                switch("tb-accent-icons", &pp, accent_icons, move |_, cx| settings::update(cx, |s| s.toolbar_accent_icons = !accent_icons)),
            );
            rows.push(needs_on(&pp, "tb-accent-icons-toolbar", toolbar_shown, &toolbar_title, icons, |_, cx| settings::update(cx, |s| s.show_toolbar = true)));
            rows
        },
        cx,
    )
}

/// What Ctrl+wheel does over the file list: one choice over the two switches it was (design 1.9.3, 4.7). WHY: with both on, the
/// second ("only scrolls") won in folder_view.rs and the first did nothing, with nothing on the page to say so. Stored as before,
/// in `ctrl_wheel_layouts` and `ctrl_wheel_scrolls`; nothing is migrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CtrlWheel {
    /// Both off: Ctrl+wheel zooms, as in File Explorer.
    Zooms,
    /// Ctrl+wheel steps through the layouts, Ctrl+Shift+wheel changes the size.
    Layouts,
    /// Ctrl+wheel scrolls like the wheel alone.
    Scrolls,
}

impl CtrlWheel {
    pub(crate) const ALL: [CtrlWheel; 3] = [CtrlWheel::Zooms, CtrlWheel::Layouts, CtrlWheel::Scrolls];

    /// The choice the two switches make, read as the file list reads them: scrolling wins (the old both-on state reads so).
    pub(crate) fn of(s: &Settings) -> Self {
        if s.ctrl_wheel_scrolls {
            CtrlWheel::Scrolls
        } else if s.ctrl_wheel_layouts {
            CtrlWheel::Layouts
        } else {
            CtrlWheel::Zooms
        }
    }

    fn name(self) -> &'static str {
        match self {
            CtrlWheel::Zooms => t!("Yakınlaştırır (Dosya Gezgini gibi)"),
            CtrlWheel::Layouts => t!("Düzeni değiştirir (Shift: boyutu)"),
            CtrlWheel::Scrolls => t!("Yalnızca kaydırır"),
        }
    }
}

/// The Ctrl+wheel row of Mouse and touchpad.
fn ctrl_wheel_card(p: &Palette, s: &Settings) -> AnyElement {
    // (a file with both switches on matches no choice: it shows the one that wins, and says so)
    let desc = if s.ctrl_wheel_layouts && s.ctrl_wheel_scrolls {
        t!("Ayar dosyasında iki anahtar da açık: yalnızca kaydırma geçerli. Bir seçim yapınca düzelir.")
    } else {
        t!("Dosya listesinin üzerinde Ctrl basılıyken tekerleğin ne yapacağı. Düzeni değiştirirken Ctrl+Shift+tekerlek o düzenin boyutunu değiştirir.")
    };
    card(
        p,
        L::MousePointer,
        t!("Ctrl+tekerlek"),
        Some(desc),
        // (written as the file list expects it: at most one of the two on)
        dropdown("ctrl-wheel", p, CtrlWheel::of(s), CtrlWheel::ALL.iter().map(|c| (*c, c.name().to_string())).collect(), |s, v| {
            s.ctrl_wheel_layouts = v == CtrlWheel::Layouts;
            s.ctrl_wheel_scrolls = v == CtrlWheel::Scrolls;
        }),
    )
}

fn layout(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    use rf_core::SortKey;
    let mut v = vec![
        apply_layout_card(p),
        card(
            p,
            L::FolderSync,
            t!("Her klasörde aynı düzen ve sıralama"),
            Some(t!("Aşağıdaki varsayılanlar her klasörün düzeni olur. Düzenini değiştirdiğiniz klasörler, bunu açana ya da “Bunları şimdi her klasöre uygula”yı kullanana kadar kendi düzenini korur.")),
            sw("sync-layout", p, s.sync_layout, |s, v| s.sync_layout = v),
        ),
        card(
            p,
            L::LayoutGrid,
            t!("Yeni klasörlerin düzeni"),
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
        card(
            p,
            L::Columns3,
            t!("Sütun görünümünü açılan klasörden başlat"),
            Some(t!("Sütun görünümünde soldaki üst klasör sütunlarını gizler.")),
            sw("columns-at-folder", p, s.column_view_start_at_folder, |s, v| s.column_view_start_at_folder = v),
        ),
        card(
            p,
            L::Columns3,
            t!("Boş yere tıklayınca sonraki sütunlar açık kalsın"),
            Some(t!("Sütun görünümünde önceki bir sütunun boş yerine tıklamak o klasöre dönmez. Kapalıyken klasöre dönülür ve sağındaki sütunlar kapanır.")),
            sw("columns-keep-open", p, s.column_view_keep_open, |s, v| s.column_view_keep_open = v),
        ),
        card(
            p,
            L::Columns3,
            t!("Sütun görünümünde klasör hiçbir şey seçilmeden açılsın"),
            Some(t!("Sağda yeni bir sütun ancak bir klasörü seçince açılır. Kapalıyken ilk öğe seçili gelir, ok tuşları hemen oradan sürer.")),
            sw("columns-unselected", p, s.column_view_open_unselected, |s, v| s.column_view_open_unselected = v),
        ),
        // (Discussion 730: Downloads small in one pane, a new archive opened big in the other)
        card(
            p,
            L::Rows3,
            t!("Satır boyutu (Ayrıntılar)"),
            Some(t!("Kendi düzeni olmayan klasörler Ayrıntılar ve Liste'de bu boyutta açılır")),
            dropdown("default-row-size", p, s.default_row_size, size_steps(crate::folder_view::ROW_SIZES, 1), |s, v| s.default_row_size = v),
        ),
        card(
            p,
            L::LayoutGrid,
            t!("Simge boyutu (Izgara)"),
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
            L::CaseSensitive,
            t!("Önce klasörler yalnızca ada göre sıralamada"),
            Some(t!("Tarihe, boyuta, türe veya başka bir sütuna göre sıralamada klasörler ve dosyalar karışık durur.")),
            sw("dirs-first-by-name", p, s.folders_first_by_name_only, |s, v| s.folders_first_by_name_only = v),
        ),
        card(
            p,
            L::ArrowUpDown,
            t!("Klasörler sıralamayla birlikte döner"),
            Some(t!("Azalan sırada klasörler Dosya Gezgini'ndeki gibi listenin sonuna geçer, artan sırada başa döner.")),
            sw("dirs-follow-sort", p, s.folders_follow_sort, |s, v| s.folders_follow_sort = v),
        ),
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
        card(
            p,
            L::ChevronsDownUp,
            t!("Daraltılan grupları hatırla"),
            Some(t!("Bir klasörde daraltılan gruplar, klasör yeniden açıldığında da daraltılmış gelir; rustyfiles yeniden başlatıldıktan sonra da")),
            sw("keep-folds", p, s.remember_folded_groups, |s, v| s.remember_folded_groups = v),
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
            let rows: [(&str, bool, Set); 12] = [
                (t!("Değiştirme tarihi"), c.modified, |s, v| s.columns.modified = v),
                (t!("Oluşturma tarihi"), c.created, |s, v| s.columns.created = v),
                (t!("Tür"), c.kind, |s, v| s.columns.kind = v),
                (t!("Boyut"), c.size, |s, v| s.columns.size = v),
                (t!("Süre"), c.duration, |s, v| s.columns.duration = v),
                (t!("Dosya etiketi"), c.tags, |s, v| s.columns.tags = v),
                (t!("Git durumu"), c.git, |s, v| s.columns.git = v),
                (t!("Eşitleme durumu"), c.sync, |s, v| s.columns.sync = v),
                (t!("Son commit mesajı"), c.git_message, |s, v| s.columns.git_message = v),
                (t!("Commit yazarı"), c.git_author, |s, v| s.columns.git_author = v),
                (t!("Commit tarihi"), c.git_date, |s, v| s.columns.git_date = v),
                (t!("Commit kimliği"), c.git_hash, |s, v| s.columns.git_hash = v),
            ];
            let drawn = settings::changes();
            rows.into_iter()
                .enumerate()
                .map(|(i, (label, on, set))| sub(&pp, label, None, switch(("col-sw", i), &pp, on, move |_, cx| settings::flip(cx, drawn, on, set))))
                .collect()
        },
        cx,
    ));
    v.push(card(
        p,
        L::Columns3,
        t!("Boş kalan genişliği Ad sütunu alsın"),
        Some(t!("Diğer sütunlar sağ kenarda durur; pencere genişleyince adlara daha çok yer kalır, daralınca önce Ad sütunu daralır.")),
        sw("name-fills", p, s.name_column_fills, |s, v| s.name_column_fills = v),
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
    // The switch is the card's own now (design 4.4): its two rows are there whatever it says, the system files' dimmed while it is
    // off, the dot files' while it is on (with hidden items shown, a dot file is shown anyway).
    v.push(toggle_expander(
        "hidden",
        p,
        L::EyeOff,
        t!("Gizli öğeleri göster"),
        Some("Ctrl+H"),
        h,
        |s, v| s.show_hidden = v,
        move || {
            let dots = sub(
                &pp,
                t!("Nokta ile başlayan dosyaları göster"),
                Some(t!("Kapalıyken .git, .config gibi öğeler gizli sayılır")),
                switch("h3", &pp, dot, move |_, cx| settings::update(cx, |s| s.show_dot_files = !dot)),
            );
            vec![
                Kid::of(sub(
                    &pp,
                    t!("Korunan işletim sistemi dosyaları da"),
                    Some(t!("desktop.ini, thumbs.db gibi sistem dosyaları")),
                    switch("h2", &pp, sys, move |_, cx| settings::update(cx, |s| s.show_system_files = !sys)),
                )),
                Kid::free(if h { inert_with_line(&pp, 56., t!("Yalnızca gizli öğeler gösterilmezken işe yarar."), dots) } else { dots }),
            ]
        },
        cx,
    ));
    let names = s.hide_name_list.clone();
    v.push(toggle_expander(
        "hide-names",
        p,
        L::ListFilter,
        t!("Dosyaları ada göre gizle"),
        Some(t!("Adı listedeki bir desene uyan dosyalar, gizli öğeler gösterilirken de listelerde ve masaüstünde görünmez")),
        s.hide_names,
        |s, v| s.hide_names = v,
        move || {
            let shown = if names.trim().is_empty() { "—".to_string() } else { names.clone() };
            vec![Kid::of(sub(
                &pp,
                t!("Gizlenecek adlar"),
                Some(&shown),
                button("hide-names-edit", &pp, t!("Düzenle…"), move |window, cx| {
                    let ok = crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, |text, _, cx| {
                        settings::update(cx, |s| s.hide_name_list = text.unwrap_or_default().trim().to_string());
                        Ok(())
                    });
                    crate::prompt::show(
                        t!("Gizlenecek adlar"),
                        Some(t!("Noktalı virgülle ayırın; * herhangi bir metnin, ? tek bir karakterin yerine geçer. Örneğin: ZZZZZ*; *.tmp").to_string()),
                        Some((names.clone(), "ZZZZZ*; *.tmp".to_string())),
                        vec![ok, crate::prompt::Button::cancel()],
                        window,
                        cx,
                    );
                }),
            ))]
        },
        cx,
    ));
    // (the shortcut row was left out while extensions were hidden, and the search did not find it then)
    let hide_lnk = s.hide_shortcut_extensions;
    v.push(toggle_expander(
        "extensions",
        p,
        L::FileType,
        t!("Dosya uzantılarını göster"),
        None,
        s.show_extensions,
        |s, v| s.show_extensions = v,
        move || {
            vec![Kid::of(sub(
                &pp,
                t!("Kısayol uzantılarını gizle"),
                Some(t!("Dosya uzantıları açıkken bile .lnk, .url, .pif ve .appref-ms uzantılarını gizler")),
                switch("hide-shortcut-ext", &pp, hide_lnk, move |_, cx| settings::update(cx, |s| s.hide_shortcut_extensions = !hide_lnk)),
            ))]
        },
        cx,
    ));
    v.push(card(
        p,
        L::Link,
        t!("Kısayol oklarını gizle"),
        Some(t!("Kısayolların simgesinin köşesindeki küçük ok, klasörlerde ve masaüstünde çizilmez")),
        sw("hide-shortcut-arrows", p, s.hide_shortcut_arrows, |s, v| s.hide_shortcut_arrows = v),
    ));
    let placeholder_choices = || {
        vec![
            (PlaceholderIconsPref::Off, t!("Kapalı").into()),
            (PlaceholderIconsPref::Folders, t!("Yalnızca klasörler").into()),
            (PlaceholderIconsPref::Files, t!("Yalnızca dosyalar").into()),
            (PlaceholderIconsPref::All, t!("Dosyalar ve klasörler").into()),
        ]
    };
    let (list_thumbs, badge, badge_corner, app_badge) = (s.list_thumbnails, s.video_badge, s.video_badge_corner, s.thumb_app_badge);
    let sharp_pixels = s.thumb_sharp_pixels;
    let (gif_badge, gif_corner) = (s.gif_badge, s.gif_badge_corner);
    let real_size = s.thumb_real_size;
    let (waves, hover_play) = (s.sound_waves, s.sound_hover_play);
    let (placeholder, preview_placeholder) = (s.windows_placeholder_icons, s.windows_preview_icons);
    #[cfg(windows)]
    let hide_folders = s.hide_folder_thumbnails;
    let tile_flip = s.tile_flip;
    // The thumbnails' rows under their switch (design 1.4.1): the List layout's and the two marks were left out or stood elsewhere
    // while it was off. Windows' icons while pictures load work with thumbnails off too (they stand in for rustyfiles' own icons),
    // so those two rows stay live; they were an expander of their own, one level too deep inside this one.
    v.push(toggle_expander(
        "thumbnails",
        p,
        L::Image,
        t!("Küçük resimleri göster"),
        None,
        s.show_thumbnails,
        |s, v| s.show_thumbnails = v,
        move || {
            vec![
                Kid::of(sub(&pp, t!("Liste düzeninde de"), None, switch("thumbs-list", &pp, list_thumbs, move |_, cx| settings::update(cx, |s| s.list_thumbnails = !list_thumbs)))),
                // (on Linux a folder is always the icon set's own)
                #[cfg(windows)]
                Kid::of(sub(
                    &pp,
                    t!("Klasörlerin küçük resimlerini gizle"),
                    Some(t!("Klasörler, içlerindeki resimlerle değil düz simgeleriyle gösterilir; dosyaların küçük resimleri kalır")),
                    switch("thumbs-folders", &pp, hide_folders, move |_, cx| settings::update(cx, |s| s.hide_folder_thumbnails = !hide_folders)),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Videolarda oynat işareti"),
                    Some(t!("Izgarada videoların küçük resminin üstünde, resimlerden ayırt edilsin diye")),
                    // (two switches as one choice: none, in the middle, small in a corner; discussion 928)
                    dropdown(
                        "video-badge",
                        &pp,
                        if !badge { 0u8 } else if badge_corner { 2 } else { 1 },
                        vec![(1u8, t!("Ortada").to_string()), (2, t!("Köşede, küçük").to_string()), (0, t!("Yok").to_string())],
                        |s, v| {
                            s.video_badge = v != 0;
                            s.video_badge_corner = v == 2;
                        },
                    ),
                )),
                Kid::of(sub(
                    &pp,
                    t!("GIF'lerde oynat işareti"),
                    Some(t!("Izgarada GIF'lerin küçük resminin üstünde, hareketsiz resimlerden ayırt edilsin diye")),
                    dropdown(
                        "gif-badge",
                        &pp,
                        if !gif_badge { 0u8 } else if gif_corner { 2 } else { 1 },
                        vec![(1u8, t!("Ortada").to_string()), (2, t!("Köşede, küçük").to_string()), (0, t!("Yok").to_string())],
                        |s, v| {
                            s.gif_badge = v != 0;
                            s.gif_badge_corner = v == 2;
                        },
                    ),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Videoların üzerinde kaydırarak gezin"),
                    // (issue 7180: the containers our own video reader opens, `video_thumb::handles`, and the codecs it does not decode)
                    Some(t!("Izgarada işaretçiyi bir videonun kutucuğu üzerinde kaydırınca videoda ileri geri gidilir. MP4, M4V, MOV, 3GP, 3G2, MKV, WebM, TS, M2TS, MTS, AVI, MPG, MPEG, M2V, VOB ve MXF dosyalarında çalışır, WMV'de çalışmaz; Xvid ve DivX gibi eski kodlamalarda da resim gelmez.")),
                    switch("tile-flip", &pp, tile_flip, move |_, cx| settings::update(cx, |s| s.tile_flip = !tile_flip)),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Küçük resimlerde uygulamanın simgesi"),
                    Some(t!("Izgarada küçük resmin köşesinde, dosyayı açan uygulamanın küçük simgesi")),
                    switch("thumb-app-badge", &pp, app_badge, move |_, cx| settings::update(cx, |s| s.thumb_app_badge = !app_badge)),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Çok küçük resimlerin pikselleri keskin"),
                    Some(t!("Kenarı en çok 128 piksel olan resimler (piksel sanatı, oyun dokuları) kutucuklarında bulanıklaşmadan büyütülür")),
                    switch("thumb-sharp-pixels", &pp, sharp_pixels, move |_, cx| settings::update(cx, |s| s.thumb_sharp_pixels = !sharp_pixels)),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Küçük resim dosyaları gerçek boyutunda"),
                    Some(t!("Izgarada, kutucuğundan küçük olan resimler büyütülmez, kutucuğun ortasında kendi boyutunda gösterilir")),
                    switch("thumb-real-size", &pp, real_size, move |_, cx| settings::update(cx, |s| s.thumb_real_size = !real_size)),
                )),
                Kid::of(sub(
                    &pp,
                    t!("Seslerin dalga biçimi"),
                    Some(t!("Izgarada ses dosyalarının kutucuğunda, önizleme bölmesinde oynatıcının çubuğunda. Çalma açıkken dalga biçimi boyunca ilerleyerek seste ileri geri gidebilirsiniz.")),
                    // (two switches as one choice, as the videos' play mark above)
                    dropdown(
                        "sound-waves",
                        &pp,
                        if !waves { 0u8 } else if hover_play { 2 } else { 1 },
                        vec![(0u8, t!("Yok").to_string()), (1, t!("Göster").to_string()), (2, t!("Göster ve işaretçi üzerindeyken çal").to_string())],
                        |s, v| {
                            s.sound_waves = v != 0;
                            s.sound_hover_play = v == 2;
                        },
                    ),
                )),
                Kid::free(sub(
                    &pp,
                    t!("Yüklenirken Windows simgeleri"),
                    Some(t!("Bir öğenin kendi resmi gelene kadar ve önizleme bölmesinde, rustyfiles'ın simgeleri yerine Windows'un o türün simgesi gösterilir (klasörün, dosya türünün, kişiselleştirilmiş simgenin)")),
                    dropdown("win-icons", &pp, placeholder, placeholder_choices(), |s, v| s.windows_placeholder_icons = v),
                )),
                Kid::free(sub(
                    &pp,
                    // (it read "Preview pane", the name of the preview pane's own switch: design 2.3)
                    t!("…önizleme panelinde"),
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
                )),
            ]
        },
        cx,
    ));
    v.push(card(
        p,
        L::BadgeCheck,
        t!("Diğer programların simge rozetleri"),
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

    // Files and folders › Clicking and selecting (design 1.4.3, M17): its rows in three groups; the folder size on hover went to
    // Folder sizes, the pasted picture's format to Copy and move, and "Open folders in a new tab" to Opening folders and windows
    // (M18). The keys of Total Commander and the address bar's rows stay here until their pages take them (Keyboard and mouse,
    // Toolbar and address bar).
    part_at(v.len(), Sub::FilesBehaviour);
    v.push(section(p, t!("Açma")));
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
    v.push(card(p, L::ArrowUp, t!("Boş alana çift tıklayınca üst klasöre çık"), None, sw("dbl-up", p, s.double_click_up, |s, v| s.double_click_up = v)));
    v.push(card(
        p,
        L::ArrowUp,
        t!("Orta tuşa tıklayınca üst klasöre çık"),
        Some(t!("Boş alana ya da Ayrıntılar görünümünde bir satırın ad dışındaki yerine orta tuşla tıklayınca üst klasöre çıkılır. Bir öğenin üstüne orta tuşla tıklamak onu yine yeni sekmede açar.")),
        sw("mid-up", p, s.middle_click_up, |s, v| s.middle_click_up = v),
    ));
    v.push(card(
        p,
        L::MoveVertical,
        t!("Tekerleği basılı tutarak listeyi kaydır"),
        Some(t!("Farenin orta tuşuna (tekerlek) basıp fareyi oynatın: imlecin altındaki liste ya da sayfa, Blender'daki gibi onunla birlikte kayar. Orta tıklama önceki işini yine yapar, ama tuş bırakılınca. Dönüştürme halkası o zaman basıp sürükleyerek değil, tıklayarak açılır.")),
        sw("mid-drag", p, s.middle_drag_scroll, |s, v| s.middle_drag_scroll = v),
    ));
    v.push(card(
        p,
        L::MousePointerClick,
        t!("Ctrl+çift tıklamayla klasörü yeni sekmede aç"),
        Some(t!("Bir klasöre Ctrl ile çift tıklamak onu yeni sekmede açar; dosyalar normal şekilde açılır. Kapalıyken Ctrl+çift tıklama Explorer’daki gibi davranır.")),
        sw("ctrl-dbl-tab", p, s.ctrl_double_new_tab, |s, v| s.ctrl_double_new_tab = v),
    ));
    v.push(card(
        p,
        L::Columns2,
        t!("Çift bölmede Ctrl+çift tıklamayla klasörü diğer bölmede aç"),
        Some(t!("Klasör diğer bölmede açılır, bu bölme olduğu yerde kalır; kenar çubuğunda tek bir Ctrl+tıklama yeter. Tek bölmede yukarıdaki ayar geçerlidir, kenar çubuğu da yeni sekme açar.")),
        sw("ctrl-dbl-pane", p, s.ctrl_double_other_pane, |s, v| s.ctrl_double_other_pane = v),
    ));
    // (This PC opens Home, which lists the drives too; on by default since 1.3.1, the switch brings This PC back)
    v.push(card(
        p,
        L::House,
        t!("Bu bilgisayar yerine Ana Sayfayı aç"),
        Some(t!("Kenar çubuğundan, adres çubuğundan ya da bir sürücünün kökünden üst klasöre çıkınca Bu bilgisayar yerine sürücüleri de gösteren Ana Sayfa açılır. Geri düğmesi Bu bilgisayara dönmez.")),
        sw("this-pc-home", p, s.this_pc_opens_home, |s, v| s.this_pc_opens_home = v),
    ));
    v.push(card(
        p,
        L::Info,
        t!("Üzerine gelince ayrıntıları göster"),
        Some(t!("İşaretçi bir öğenin üzerinde durunca boyutu, tarihleri ve resmin boyutlarını gösteren kutu")),
        sw("hover-details", p, s.item_hover_details, |s, v| s.item_hover_details = v),
    ));
    v.push(section(p, t!("Klasörde yazmak")));
    // what typing in a folder's list does: select (Explorer), filter (issue 106), or the search box (Discord, 2026-11-30)
    let typing = |s: &Settings| if s.type_to_search { 2 } else if s.type_to_filter && s.filter_arrow_navigation { 3 } else if s.type_to_filter { 1 } else { 0 };
    let typing_label = |n: u8| match n {
        1 => t!("Klasörü süzer"),
        2 => t!("Arama kutusuna yazar"),
        3 => t!("Süzer, oklar sonuçlarda gezer"),
        _ => t!("Adına atlar"),
    };
    let now = typing(s);
    note_choices([0u8, 1, 3, 2].map(typing_label));
    v.push(card(
        p,
        L::ListFilter,
        t!("Klasörde yazınca"),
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
    v.push(section(p, t!("Seçim")));
    v.push(card(p, L::MousePointer, t!("Üzerine gelince seç"), None, sw("hover-sel", p, s.select_on_hover, |s, v| s.select_on_hover = v)));
    v.push(card(
        p,
        L::ListChecks,
        t!("Satırın boş yerinden sürükleyince seçim kutusu çizilsin"),
        Some(t!("Ayrıntılar ve Sütunlar görünümünde. Kapalıyken öğe, satırının neresinden tutulursa tutulsun sürüklenir.")),
        sw("row-box", p, s.row_selection_box, |s, v| s.row_selection_box = v),
    ));
    v.push(card(
        p,
        L::ListChecks,
        t!("Ayrıntılar'da seçim kutusu yalnızca sütunların içinden başlasın"),
        Some(t!("Son sütunun sağındaki ve son satırın altındaki boş yerden sürüklemek seçim kutusu çizmez; bir satırın boş yerinden sürüklemek çizer.")),
        sw("box-in-columns", p, s.details_box_in_columns, |s, v| s.details_box_in_columns = v),
    ));
    v.push(card(
        p,
        L::ListChecks,
        t!("Ayrıntılar'da yalnızca ad ve simge seçsin"),
        Some(t!("Satırın geri kalanı boş alan gibi davranır. Seçim kutusu yalnızca ada veya simgeye değdiğinde öğeyi seçer.")),
        sw("details-name-only", p, s.details_name_only, |s, v| s.details_name_only = v),
    ));
    v.push(card(p, L::FolderUp, t!("Yukarı çıkınca önceki klasörü seç"), None, sw("prev-sel", p, s.select_previous_on_up, |s, v| s.select_previous_on_up = v)));
    // (the address bar's two rows are on Toolbar and address bar, design 1.2.5: their one home, which resets them since M25. The
    // heading is drawn as it is although the page's name holds its words: under the toolbar's groups it is its own group)
    part_at(v.len(), Sub::AppearanceBars);
    v.push(group_heading(p, t!("Adres çubuğu")));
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
    v.push(card(
        p,
        L::ChevronRight,
        t!("Adres çubuğunda ok yerine eğik çizgi"),
        Some(t!("Klasörlerin arasında ok yerine / durur: C:/Users/Belgeler")),
        sw("addr-slashes", p, s.address_slashes, |s, v| s.address_slashes = v),
    ));
    v.push(card(
        p,
        L::HardDrive,
        t!("Yol çubuğunda sürücüye tıklayınca sürücü listesini aç"),
        Some(t!("Adres çubuğunun başındaki sürücü harfine (C:) tıklamak, Alt+F1 / Alt+F2 listesini o panel için açar. Sürücünün kökü için listede mevcut sürücüyü seçin.")),
        sw("drive-menu-on-path-click", p, s.drive_menu_on_path_click, |s, v| s.drive_menu_on_path_click = v),
    ));
    part_at(v.len(), Sub::FilesDelete);
    v.push(card(
        p,
        L::Trash,
        t!("Silmeden önce sor"),
        // (issue 7494: asked with "only for permanent" chosen, and nothing said why)
        Some(t!("Geri dönüşüm kutusunun özelliklerinde “Silme onayı iletişim kutusunu görüntüle” işaretliyse “Yalnızca kalıcı silmede” seçiliyken kutuya taşırken de sorulur")),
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
    v.push(key_card(
        p,
        s,
        L::Trash,
        t!("Silinenleri Geri Dönüşüm Kutusu'na taşı"),
        Some(t!("Kapalıyken Delete de kalıcı olarak siler, Shift+Delete gibi")),
        sw("delete-to-bin", p, s.delete_to_bin, |s, v| s.delete_to_bin = v),
    ));
    v.push(card(p, L::TriangleAlert, t!("Uzantı değişince uyar"), None, sw("ext-warn", p, s.warn_extension_change, |s, v| s.warn_extension_change = v)));
    v.push(card(
        p,
        L::Wand,
        t!("Windows'un adlarda izin vermediği karakterleri düzelt"),
        Some(t!("Windows'un kabul etmediği karakterler Enter'da düzeltilir: iki nokta \" - \" olur; / \\ | tire, \" tek tırnak olur; * ? < > çıkarılır.")),
        sw("fix-names", p, s.fix_name_characters, |s, v| s.fix_name_characters = v),
    ));
    v.push(key_card(
        p,
        s,
        L::TextCursorInput,
        t!("F2 birden çok öğeyi yerinde yeniden adlandırır"),
        Some(t!("Seçili öğelerin adları birlikte düzenlenir: kutuda yazılan ya da silinen hepsinde olur, sağ tık sıra numarası ve tarih ekler. Kapalıyken toplu yeniden adlandırma penceresi açılır.")),
        sw("multi-rename", p, s.rename_several_in_place, |s, v| s.rename_several_in_place = v),
    ));
    let select_all = key_card(
        p,
        s,
        L::TextCursorInput,
        t!("F2 ile birkaç öğe yeniden adlandırılırken adın tamamı seçili gelir"),
        Some(t!("Kutu açıldığında adın tamamı seçili olur: yazılan ad eskisinin yerine geçer ve hepsi aynı adı alınca Windows Gezgini gibi numaralanır. Kapalıyken imleç adın sonuna konur ve yazılan sona eklenir.")),
        sw("multi-rename-select-all", p, s.rename_several_select_all, |s, v| s.rename_several_select_all = v),
    );
    v.push(needs_on(p, "multi-rename-select-all-on", s.rename_several_in_place, &crate::settings_keys::title_now(t!("F2 birden çok öğeyi yerinde yeniden adlandırır"), s), select_all, |_, cx| settings::update(cx, |s| s.rename_several_in_place = true)));
    // (issue 5754: "Project(1).jpg, Project1.jpg, Project_01.jpg")
    let number = {
        use crate::settings::SameNameNumber as N;
        let name = t!("ad");
        let choices = [N::Spaced, N::Tight, N::Plain, N::Underscore].map(|n| (n, format!("{name}{}", n.text(1)))).to_vec();
        key_card(
            p,
            s,
            L::TextCursorInput,
            t!("Aynı adı alan öğelerin numarası"),
            Some(t!("F2 ile birden çok öğeye aynı ad verilince her birinin sonuna eklenen numara")),
            dropdown("same-name-number", p, s.same_name_number, choices, |s, v| s.same_name_number = v),
        )
    };
    v.push(needs_on(p, "same-name-number-on", s.rename_several_in_place, &crate::settings_keys::title_now(t!("F2 birden çok öğeyi yerinde yeniden adlandırır"), s), number, |_, cx| settings::update(cx, |s| s.rename_several_in_place = true)));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("Yeni öğeyi hemen yeniden adlandır"),
        Some(t!("Yeni bir dosya ya da klasör oluşturulunca adı seçili olarak hemen düzenlemeye açılır. Kapalıyken yeni öğe yalnızca seçilir.")),
        sw("rename-new-item", p, s.rename_new_item, |s, v| s.rename_new_item = v),
    ));
    v.push(card(
        p,
        L::TextCursorInput,
        t!("Ad düzenlenirken ↑ ve ↓ komşu öğenin adına geçer"),
        Some(t!("↓ yazılan adı uygular ve alttaki öğenin adını düzenlemeye açar, ↑ üsttekinin adını. Öğelerin alt alta durduğu görünümlerde çalışır. Sekme tuşu bunu her zaman yapar.")),
        sw("rename-arrows", p, s.rename_arrows, |s, v| s.rename_arrows = v),
    ));
    let caret = card(
        p,
        L::TextCursorInput,
        t!("↑ ve ↓ ile adlar arasında geçerken imlecin yerini koru"),
        Some(t!("Metin seçiliyse ilk basışta ↑ seçimin başına, ↓ sonuna gider. Sondan saymak için Ctrl tuşunu basılı tutun.")),
        sw("rename-keep-caret", p, s.rename_keep_caret, |s, v| s.rename_keep_caret = v),
    );
    v.push(needs_on(p, "rename-arrows-on", s.rename_arrows, &crate::settings_keys::title_now(t!("Ad düzenlenirken ↑ ve ↓ komşu öğenin adına geçer"), s), caret, |_, cx| settings::update(cx, |s| s.rename_arrows = true)));
    part_at(v.len(), Sub::FilesArchives);
    // (where archives open is the switch's own row now: it was left out while archives opened in another program)
    let (pp, open_in) = (*p, s.archives_open_in);
    v.push(toggle_expander(
        "browse-arc",
        p,
        L::FileArchive,
        t!("Arşivleri klasör gibi aç"),
        Some(t!("ZIP, 7z ve tar dosyalarının içine çift tıklayarak girilir; içindeki dosyalar açılınca geçici bir klasöre çıkarılır")),
        s.browse_archives,
        |s, v| s.browse_archives = v,
        move || {
            use crate::settings::ArchiveOpen as A;
            // (design 1.4.6 asks for "needs a dual-pane tab" under "In the other pane", but it does not: a tab with one pane is
            // split for the archive, workspace.rs `OpenArchiveInOtherPane`. The line says that instead)
            let other_pane = (open_in == A::OtherPane).then(|| t!("Tek bölmeli bir sekme bunun için ikiye bölünür."));
            vec![Kid::of(sub(
                &pp,
                t!("Arşivler nerede açılsın"),
                other_pane,
                dropdown("archives-open-in", &pp, open_in, vec![(A::Here, t!("Aynı sekmede").to_string()), (A::NewTab, t!("Yeni sekmede").to_string()), (A::NewWindow, t!("Yeni pencerede").to_string()), (A::OtherPane, t!("Diğer panelde aç").to_string())], |s, v| {
                    s.archives_open_in = v
                }),
            ))]
        },
        cx,
    ));
    v.push(card(
        p,
        L::Disc3,
        t!("Disk kalıplarını çift tıklayınca bağla"),
        Some(t!("ISO gibi disk kalıplarına çift tıklandığında klasör gibi açmak yerine Windows'un sürücü olarak bağlamasına izin verir; Windows'ta Bağla komutu yoksa klasör gibi açılır")),
        sw("mount-disk-images", p, s.mount_disk_images_on_open, |s, v| s.mount_disk_images_on_open = v),
    ));
    v.push(card(
        p,
        L::FolderOutput,
        t!("Arşivleri çift tıklayınca çıkar"),
        Some(t!("Çift tıklamak ya da Enter arşivi açmak yerine hemen çıkarır, Çıkar'a tıklamak gibi")),
        sw("extract-on-open", p, s.extract_on_open, |s, v| s.extract_on_open = v),
    ));
    v.push(card(
        p,
        L::Lock,
        t!("Şifreli arşiv parolalarını oturum boyunca hatırla"),
        Some(t!("Kapalıyken parola yalnızca arşiv bir sekmede ya da bölmede açıkken bellekte tutulur")),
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
        v.push(section(p, t!("Sürükleme ve yapıştırma")));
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
        v.push(card(
            p,
            L::Link,
            t!("Yeni kısayollara kısa ad"),
            Some(t!("Yeni bir kısayol yalnızca dosyanın adını alır: \"rapor.pdf - Kısayol\" yerine \"rapor\"")),
            sw("short-shortcut-names", p, s.short_shortcut_names, |s, v| s.short_shortcut_names = v),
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
    v.push(card(
        p,
        L::Trash,
        t!("Çıkardıktan sonra arşivi Geri Dönüşüm Kutusu'na taşı"),
        Some(t!("Yalnızca içindeki her şey çıkarıldıysa. Bir dosya atlandıysa ya da sürücüde Geri Dönüşüm Kutusu yoksa arşiv yerinde kalır")),
        sw("recycle-extracted", p, s.recycle_after_extract, |s, v| s.recycle_after_extract = v),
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
        t!("Yazarken alt klasörlerde de ara"),
        Some(t!("Arama kutusu Enter beklemeden açık klasörün tamamını arar; kapalıyken yalnızca görünen klasör süzülür")),
        sw("search-as-you-type", p, s.search_as_you_type, |s, v| s.search_as_you_type = v),
    ));
    v.push(card(
        p,
        L::Search,
        t!("Windows Arama dizini (dosya içerikleri, kind:, size:)"),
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
    // The index's rows are there whatever its switch says (they were left out while it was off, and the search did not find them):
    // the hard drives' under the switch, the two lists as cards of their own under it (a list is no expander's child, design 4.4),
    // dimmed with a Turn on while the index is off.
    let (pp, hard) = (*p, s.index_hard_drives);
    v.push(toggle_expander(
        "name-index",
        p,
        L::Zap,
        t!("rustyfiles'ın ad dizini (hızlı)"),
        Some(&name_index_status()),
        s.name_index,
        |s, v| s.name_index = v,
        move || {
            vec![Kid::of(sub(
                &pp,
                t!("Sabit diskleri de dizinle"),
                Some(t!("Dönen diskler (HDD) varsayılan olarak dizine alınmaz: taranmaları dakikalar sürer ve duyulur. Açılırsa tarama bilgisayar boştayken yapılır.")),
                switch("index-hard-drives", &pp, hard, move |_, cx| settings::update(cx, |s| s.index_hard_drives = !hard)),
            ))]
        },
        cx,
    ));
    let index_on = |_: &mut Window, cx: &mut App| settings::update(cx, |s| s.name_index = true);
    let drives = index_drives_card(p, s, cx);
    v.push(needs_on(p, "index-drives-on", s.name_index, t!("rustyfiles'ın ad dizini (hızlı)"), drives, index_on));
    v.push(needs_on(p, "index-excluded-on", s.name_index, t!("rustyfiles'ın ad dizini (hızlı)"), index_exclusions(p, s), index_on));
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
                ((false, false), t!("1 KB = 1024 bayt").into()),
                ((false, true), t!("1 KiB = 1024 bayt").into()),
                ((true, false), t!("1 KB = 1000 bayt").into()),
            ],
            |s, (decimal, iec)| {
                s.decimal_sizes = decimal;
                s.binary_prefixes = iec;
            },
        ),
    ));
    // Files and folders › Folder sizes (design 1.4.7, M17): the three folder-size settings meet here (the hover's was under Behaviour,
    // the preview's under its pane). The switch heads its card; the network and on-disk rows work with it off too (they also rule the
    // sizes measured on hover and in the preview, folder_view.rs `sizes_allowed_on_this_place`), so they stay live.
    let (pp, net, on_disk) = (*p, s.folder_sizes_on_network, s.folder_size_on_disk);
    part_at(v.len(), Sub::FilesSizes);
    v.push(toggle_expander(
        "folder-sizes",
        p,
        L::FolderSearch,
        t!("Klasör boyutlarını hesapla"),
        Some(t!("Boyut sütununda klasörlerin toplam boyutu gösterilir")),
        s.calculate_folder_sizes,
        |s, v| s.calculate_folder_sizes = v,
        move || {
            vec![
                Kid::free(h_flex()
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
                    .into_any_element()),
                Kid::free(sub(
                    &pp,
                    t!("Ağ sürücülerinde de hesapla"),
                    Some(t!("Kapalıyken klasör boyutları yalnızca bu bilgisayarın sürücülerinde hesaplanır; ağ paylaşımları yorulmaz")),
                    switch("calc-sizes-net", &pp, net, move |_, cx| settings::update(cx, |s| s.folder_sizes_on_network = !net)),
                )),
                Kid::free(sub(
                    &pp,
                    t!("Klasörlerde disk üzerindeki boyutu göster"),
                    Some(t!("Boyut sütunu klasörler için dosya boyutlarının toplamı yerine kümelere yuvarlanmış boyutu gösterir; sıralama da buna göre yapılır")),
                    switch("folder-on-disk", &pp, on_disk, move |_, cx| settings::update(cx, |s| s.folder_size_on_disk = !on_disk)),
                )),
            ]
        },
        cx,
    ));
    let sizes_button = card(
        p,
        L::Ruler,
        t!("Tüm klasör boyutları için düğme"),
        Some(t!("Komut çubuğuna, listedeki tüm klasörlerin boyutunu hesaplayan bir düğme koyar. Boyutlar kendiliğinden hesaplanırken görünmez.")),
        sw("calc-sizes-button", p, s.folder_sizes_button, |s, v| s.folder_sizes_button = v),
    );
    // (no button while sizes are calculated by themselves; what was chosen is kept for when they are not)
    v.push(if s.calculate_folder_sizes { inert_with_line(p, 50., t!("“{x}” açıkken düğme görünmez.").replace("{x}", t!("Klasör boyutlarını hesapla")), sizes_button) } else { sizes_button });
    // (it was left out while the hover box was off; it measures for that box only, so it waits for it)
    let hover_size = card(
        p,
        L::MousePointer,
        t!("Üzerine gelince klasör boyutlarını hesapla"),
        Some(t!("Boyutu henüz bilinmiyorsa klasörün boyutunu üzerine gelince ayrıntı kutusunda otomatik olarak hesaplar")),
        sw("calc-size-hover", p, s.folder_size_on_hover, |s, v| s.folder_size_on_hover = v),
    );
    v.push(needs_on(p, "calc-size-hover-on", s.item_hover_details, t!("Üzerine gelince ayrıntıları göster"), hover_size, |_, cx| settings::update(cx, |s| s.item_hover_details = true)));
    let hover_contents = card(p, L::FolderSearch, t!("Üzerine gelince klasör içeriğini göster"), Some(t!("Doğrudan içindeki dosya ve klasör sayılarını ve birkaç adını gösterir. Ağdaki klasörler taranmaz.")), sw("folder-contents-hover", p, s.folder_contents_on_hover, |s, v| s.folder_contents_on_hover = v));
    v.push(needs_on(p, "folder-contents-hover-on", s.item_hover_details, t!("Üzerine gelince ayrıntıları göster"), hover_contents, |_, cx| settings::update(cx, |s| s.item_hover_details = true)));
    v.push(card(
        p,
        L::FolderSearch,
        t!("Klasör boyutu yalnızca istenince"),
        Some(t!("Önizleme seçilen klasörün boyutunu kendiliğinden hesaplamaz; altındaki Boyutu hesapla düğmesine basılınca hesaplar")),
        sw("preview-folder-size", p, s.preview_folder_size_on_request, |s, v| s.preview_folder_size_on_request = v),
    ));
    v.push(card(
        p,
        L::Search,
        t!("Klasör boyutlarını Everything'den al"),
        Some(t!("Everything açıksa ve klasör boyutlarını dizinliyorsa (Seçenekler › Dizinler › Klasör boyutunu dizinle), klasör boyutları diski taramadan onun dizininden gelir. Everything'in bilmediği klasörler yalnızca «Klasör boyutlarını hesapla» açıkken ya da elle istendiğinde ölçülür.")),
        sw("sizes-everything", p, s.folder_sizes_everything, |s, v| s.folder_sizes_everything = v),
    ));
    // issue 1378
    v.push(section(p, t!("Disk kullanımı")));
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
        Some(t!("Adres çubuğuna @ad yazarak klasöre gidin. Eklemek için bir klasöre Shift basılıyken sağ tıklayıp \"Takma ad ver…\" seçin (ya da Ayarlar › Sağ tık menüsü › Tüm komutları göster'i açın).")),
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

/// Whether a command of the shortcut list has every word of `query` in its name, as shown or in English, or in its keys.
fn shortcut_matches(query: &str, name: &str, english: &str, keys: &str) -> bool {
    // (the list shows "Alt+←" and "Del"; `typed_names` has them the way they can be typed: "alt+left", "delete")
    let typed = keys.split(" / ").map(crate::keymap_editor::typed_names).collect::<Vec<_>>().join(" ");
    let text = rf_core::entry::fold_case(&format!("{name} {english} {keys} {typed}"));
    query.split_whitespace().all(|w| text.contains(&rf_core::entry::fold_case(w)))
}

/// What the filter box over the shortcut list lets through (issue 5004).
#[derive(Default)]
struct ShortcutFilter {
    query: String,
    /// The commands shown since the text last changed. They stay when their keys change: a command found by its old keys would
    /// leave the list the moment new ones are recorded, and nobody would see them, or that another command has them too.
    shown: HashSet<String>,
}

impl ShortcutFilter {
    fn set_query(&mut self, query: &str) {
        if self.query != query {
            *self = Self { query: query.to_string(), shown: HashSet::new() };
        }
    }

    fn shows(&mut self, action: &str, name: &str, keys: &str) -> bool {
        if self.shown.contains(action) {
            return true;
        }
        let shows = shortcut_matches(&self.query, name, crate::command_palette::english_name(action), keys);
        if shows {
            self.shown.insert(action.to_string());
        }
        shows
    }
}

/// The filter box over the shortcut list.
fn shortcut_filter_box(p: &Palette, state: &Entity<rf_ui::input::InputState>) -> Div {
    use rf_ui::input::Edit;
    let emptied = state.clone();
    div().px_4().pt_3().child(
        div()
            .w(px(280.))
            .max_w_full()
            // While a shortcut is recorded every key goes to the recorder: the first letter typed here would become the shortcut.
            // (the press and not the box's focus event: a box that has the keyboard already gets no second one)
            .capture_any_mouse_down(|_, window, cx| {
                crate::keymap_editor::cancel(cx);
                window.refresh();
            })
            // Esc empties the box; in an empty one it is the window's, as in every other box
            .on_action(move |edit: &Edit, window, cx| {
                if *edit == Edit::Escape && !emptied.read(cx).value().is_empty() {
                    emptied.update(cx, |s, cx| s.set_value("", window, cx));
                } else {
                    cx.propagate();
                }
            })
            .child(crate::text_menu::search(state, p)),
    )
}

/// The shortcut editor's grid: every command with its keys, or those `filter` lets through.
/// `capturing`: the command waiting for new keys. `user_keys`: the user's own keys of a command, in GPUI syntax. `backspace`: the command
/// Backspace runs.
fn shortcut_grid(p: &Palette, entries: Vec<(&'static str, &'static str, String)>, capturing: Option<&str>, user_keys: &dyn Fn(&str) -> Option<String>, backspace: Option<&str>, filter: &mut ShortcutFilter) -> Div {
    let conflicts = crate::keymap_editor::conflicts(&entries, user_keys);
    // (design 1.9.1: the hundred commands were one unsorted grid; now one grid per group, and a clash is named on top, where it is
    // seen without scrolling through them all)
    // (`conflicts` holds a clash from both of its commands: each pair is named once, in a set order, not as "A = B · B = A")
    let mut pairs: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|(label, _, action)| conflicts.get(action).map(|other| {
            let (a, b) = (crate::i18n::t(label), crate::i18n::t(other));
            if a <= b { (a, b) } else { (b, a) }
        }))
        .collect();
    pairs.sort();
    pairs.dedup();
    let clashes: Vec<String> = pairs.into_iter().map(|(a, b)| format!("{a} = {b}")).collect();
    let mut groups: Vec<Vec<AnyElement>> = (0..SHORTCUT_GROUPS.len()).map(|_| Vec::new()).collect();
    for (i, (label, keys, action)) in entries.into_iter().enumerate() {
        let group = shortcut_group(&action).unwrap_or(SHORTCUT_GROUPS.len() - 1);
        let custom = user_keys(&action);
        // another command has the same keys: both are marked, hovering says which
        let clash = conflicts.get(&action).map(|other| format!("{} {}", t!("Aynı kısayol:"), crate::i18n::t(other)));
        let waiting = capturing == Some(action.as_str());
        let named_keys = crate::keymap_editor::row_keys_with_backspace(&action, keys, custom.as_deref(), backspace);
        let shown: SharedString = if waiting {
            t!("Tuşlara basın…").into()
        } else if named_keys.is_empty() {
            "—".into()
        } else {
            named_keys.clone().into()
        };
        // the search finds the command by its name and by its keys (issue 2186: these rows are not made by the card
        // builders, so nothing else put them in the index)
        let named = crate::i18n::t(label);
        note_setting(named, (!named_keys.is_empty()).then_some(named_keys.as_str()));
        // (the search lists every command, whatever the filter box holds)
        if !collecting() && !filter.shows(&action, named, &named_keys) {
            continue;
        }
        let act = action.clone();
        let reset_act = action.clone();
        let clear_act = action.clone();
        // (something to take away: a button for the mouse, issue 6080)
        let has_keys = !crate::keymap_editor::has_no_keys(&action, custom.as_deref());
        let row = rf_ui::a11y::button(h_flex().id(("kb", i)), named)
                .group("kb-row")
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
                        // (its room is kept on every row, so the keys end on one line: issue 6081)
                        .when(custom.is_none() || waiting, |d| d.child(div().px_1().text_xs().invisible().child("↺")))
                        .when(custom.is_some() && !waiting, |d| {
                            d.child(
                                rf_ui::a11y::button(div().id(("kb-reset", i)), t!("Sıfırla"))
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
                        })
                        // (seen on the row under the pointer; its room is kept on every row)
                        .child(
                            div().size(px(20.)).flex_shrink_0().when(has_keys && !waiting, |d| {
                                d.child(
                                    rf_ui::a11y::button(div().id(("kb-clear", i)), t!("Kısayolu kaldır"))
                                        .size(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(theme::RADIUS_SM)
                                        .invisible()
                                        .group_hover("kb-row", |s| s.visible())
                                        .hover(|s| s.bg(p.pressed))
                                        .child(Icon::new(L::Trash).size(px(12.)).text_color(p.text_secondary))
                                        .tooltip(|_, cx| rf_ui::tooltip::text(t!("Kısayolu kaldır"), cx))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            crate::keymap_editor::clear(&clear_act, cx);
                                            window.refresh();
                                        }),
                                )
                            }),
                        ),
                );
        groups[group].push(found_mark(named, p, row).into_any_element());
    }
    let mut out = v_flex().px_4().py_3().gap_2();
    if !clashes.is_empty() {
        out = out.child(
            typography::CAPTION
                .apply(div())
                .whitespace_normal()
                .text_color(p.danger)
                .child(format!("{} {}", t!("Aynı kısayol:"), clashes.join(" · "))),
        );
    }
    if groups.iter().all(Vec::is_empty) {
        out = out.child(div().px_2().py_1().text_sm().text_color(p.text_secondary).child(t!("Eşleşen komut yok")));
    }
    for (name, rows) in SHORTCUT_GROUPS.iter().zip(groups) {
        if rows.is_empty() {
            continue;
        }
        out = out
            .child(typography::LABEL.apply(div()).pt_2().text_color(p.text_secondary).child(crate::i18n::t(name)))
            .child(div().flex().flex_wrap().gap_x_6().gap_y_0p5().children(rows));
    }
    out
}

/// The groups of the shortcut grid, in their order (Turkish sources). The last one takes a command no group names yet.
const SHORTCUT_GROUPS: [&str; 8] = ["Sekmeler", "Gezinme", "Görünüm", "Sıralama", "Bölmeler", "Seçim", "Dosya işlemleri", "Araçlar"];

/// The group of a command of the palette, by its action's short name (`command_palette::shortcut_entries`). `None` for a command
/// added since: the test below asks for it to be put in a group.
fn shortcut_group(action: &str) -> Option<usize> {
    Some(match action {
        "NewTab" | "OpenSelectedInNewTab" | "NewWindow" | "CloseTab" | "NextTab" | "PrevTab" | "DuplicateTab" | "CloseOtherTabs" | "CloseAllTabs" | "CloseTabsToRight"
        | "CloseTabsToLeft" | "ReopenClosedTab" | "SearchTabs" | "OpenInNewWindow" | "SaveSession" | "NextRecentTab" | "PrevRecentTab"
        | "RenameTab" | "ToggleTabPin" | "MoveTabToNewWindow" | "CloseDuplicateTabs" => 0,
        "GoBack" | "GoForward" | "GoUp" | "GoHome" | "GoSettings" | "GoRecycleBin" | "FocusAddress" | "FocusSearch" | "ToggleFilter"
        | "DrivePickerLeft" | "DrivePickerRight" | "GoToFolderAlias" | "SearchFolderHistory" | "QuickJump" | "Refresh" | "ShowContextMenu" | "ToggleCommandPalette" => 1,
        "ToggleHidden" | "ViewDetails" | "ViewGrid" | "ViewColumns" | "ViewCards" | "ViewList" | "ViewPhotos" | "ZoomIn" | "ZoomOut" | "ToggleShelf" | "ToggleBookmarksBar"
        | "ToggleFullscreen" | "ToggleAlwaysOnTop" | "ToggleCompactOverlay" | "TogglePreview" | "ToggleSidebar" | "ToggleTheme"
        | "ToggleAllGroups" | "ToggleSingleClick" | "ToggleToolbar" | "ToggleFileExtensions" | "ToggleThumbnails" => 2,
        a if a.starts_with("Sort") => 3,
        "ToggleDualPane" | "SwitchPane" | "ComparePanes" | "CompareContents" | "CompareSubfolders" | "SelectCompareDifferences"
        | "SplitPaneSideBySide" | "SplitPaneStacked" | "CloseActivePane" | "ShowInOtherPane" | "OpenSelectedInOtherPane" | "CopyToOtherPane" | "MoveToOtherPane" => 4,
        "SelectAll" | "SelectSameType" | "SelectSameStart" | "InvertSelection" | "ToggleSelection" => 5,
        "NewFolder" | "NewTextFile" | "DownloadFromLink" | "CopyItems" | "CutItems" | "PasteItems" | "PasteIntoSelected" | "PasteShortcut"
        | "DeleteItems" | "DeletePermanently" | "RenameItem" | "DuplicateItems" | "Undo" | "CopyPath" | "CopyName" | "CopyNameWithoutExtension"
        | "OpenWith" | "Properties" | "AddToShelf" | "RotateRight" | "RotateLeft" | "Redo" | "CopyPathQuoted" | "OpenInDirectLook" => 6,
        "OpenTerminal" | "OpenTerminalAdmin" | "OpenInIde" | "EditFiles" | "OrganizeFolder" | "MapNetworkDrive" | "DisconnectNetworkDrive"
        | "RestartApp" | "CalculateFolderSizes" => 7,
        _ => return None,
    })
}

#[cfg(test)]
mod input_tests {
    // (explicit names: a glob would bring in the toolkit's `test` attribute)
    use super::{CtrlWheel, SHORTCUT_GROUPS, Settings, shortcut_group};

    /// A speed written in settings.toml by hand has a name in the list too, in its place by size; the others stay as they are.
    #[test]
    fn a_speed_written_by_hand_is_in_the_list() {
        use super::{animation_speed_choices, animation_speed_choices_with};
        assert_eq!(animation_speed_choices_with(50), animation_speed_choices());
        let with = animation_speed_choices_with(60);
        assert_eq!(with.iter().map(|c| c.0).collect::<Vec<_>>(), [35, 50, 60, 75, 100, 150, 200]);
        assert_eq!(with[2].1, crate::i18n::pct(60.0));
    }

    /// Every command of the palette is in a group of the shortcut grid (a new one fails here until it is put in one).
    #[test]
    fn every_command_has_a_shortcut_group() {
        let loose: Vec<String> = crate::command_palette::shortcut_entries().into_iter().map(|e| e.2).filter(|a| shortcut_group(a).is_none()).collect();
        assert!(loose.is_empty(), "commands in no group of the shortcut grid: {loose:?}");
        assert!(crate::i18n_en::EN.iter().filter(|(k, _)| SHORTCUT_GROUPS.contains(k)).count() == SHORTCUT_GROUPS.len(), "a group name has no English");
    }

    /// Guard 13 of the design (5.2) for Ctrl+wheel: each of the four states of its two switches reads as the choice the file list
    /// acts on (scrolling wins, as in folder_view.rs), and each choice is a list entry.
    #[test]
    fn ctrl_wheel_reads_its_two_switches_as_the_file_list_does() {
        let of = |layouts: bool, scrolls: bool| CtrlWheel::of(&Settings { ctrl_wheel_layouts: layouts, ctrl_wheel_scrolls: scrolls, ..Settings::default() });
        assert_eq!(of(false, false), CtrlWheel::Zooms);
        assert_eq!(of(true, false), CtrlWheel::Layouts);
        assert_eq!(of(false, true), CtrlWheel::Scrolls);
        assert_eq!(of(true, true), CtrlWheel::Scrolls, "the old both-on state reads as the one that wins");
        assert_eq!(CtrlWheel::of(&Settings::default()), CtrlWheel::Zooms, "nothing changes for anyone by default");
        // (the card writes the choice so that it reads back as itself: one switch on at most)
        let src = include_str!("settings_view.rs");
        let card = &src[src.find("fn ctrl_wheel_card(").unwrap()..];
        let card = &card[..card.find("\n}\n").unwrap()];
        assert!(card.contains("s.ctrl_wheel_layouts = v == CtrlWheel::Layouts;") && card.contains("s.ctrl_wheel_scrolls = v == CtrlWheel::Scrolls;"));
    }
}

/// The USB drive's force-stop shortcut (design 1.9.2, M20): its switch heads an expander with the key under it. WHY here: it was the
/// second shortcut row of HyperSearch's page, though it has nothing to do with search, and its page reset did not reach it.
fn usb_hotkey_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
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
    let usb_pill = rf_ui::a11y::button(div().id("usb-keys"), usb_shown.clone())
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
    toggle_expander(
        "usb-stop-hotkey",
        p,
        L::Usb,
        t!("USB sürücüyü zorla durdurma ya da yeniden bağlama kısayolu"),
        Some(t!("Kısayol ilk çıkarılabilir USB sürücüsünü zorla durdurur; durdurulmuş bir sürücü varsa onu yeniden bağlar. Zorla durdurma yönetici yardımcısını ister")),
        s.usb_stop_hotkey,
        |s, v| s.usb_stop_hotkey = v,
        || vec![Kid::of(sub(p, t!("USB sürücüsünü durdurma kısayolu"), Some(usb_keys_desc), usb_pill))],
        cx,
    )
}

/// A system-wide key that a rustyfiles process catches (design 1.0, "works only while rustyfiles runs"): beside Explorer with the
/// Dock off, that is the window's own process, so with background mode off the row still works while a window is open. It stays
/// live and says so, with a button that turns background mode on.
fn while_running(p: &Palette, id: &'static str, s: &Settings, row: AnyElement) -> AnyElement {
    // (with the Dock on, its process catches the keys: `keylayer::eligible`)
    if s.run_in_background || crate::settings_spec::Needs::DockOn.met(s) {
        return row;
    }
    let line = t!("Yalnızca rustyfiles çalışırken işe yarar. Pencere kapalıyken de işe yaraması için “{x}” ayarını açın.").replace("{x}", t!("Pencere kapatılınca arka planda çalışmaya devam et"));
    v_flex().child(row).child(turn_on_line(p, id, 50., line, t!("Şimdi aç"), |_, cx| settings::update(cx, |s| s.run_in_background = true))).into_any_element()
}

/// Keyboard and mouse › Shortcuts in rustyfiles, and Shortcuts everywhere (design 1.9.1 and 1.9.2, M20). WHY two pages: the keys that
/// work only in a rustyfiles window were one grid with the system-wide ones (Win+V, Win+., the USB key) beside it, and the
/// system-wide ones were on three pages (General, HyperSearch, the add-ons); people could not see all their shortcuts in one place.
fn actions(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let capturing = crate::keymap_editor::capturing(cx);
    let entries = crate::command_palette::shortcut_entries();
    let filter_box = ui(cx).shortcut_box.clone();
    let mut filter = std::mem::take(&mut ui(cx).shortcut_filter);
    filter.set_query(filter_box.as_ref().map(|e| e.read(cx).value()).unwrap_or_default().trim());
    let grid = shortcut_grid(p, entries, capturing.as_deref(), &|a| crate::keymap_editor::custom_keys(a, cx), crate::keymap_editor::backspace_command(s), &mut filter);
    ui(cx).shortcut_filter = filter;
    let mut v = vec![
        shell(p)
            .child(card_body(
                p,
                L::Keyboard,
                t!("Klavye kısayolları").into(),
                Some(t!("Değiştirmek için bir komuta tıklayıp yeni tuşlara basın (Esc: vazgeç, Delete: kısayolu kaldırır). ↺ varsayılana döndürür. Delete ya da Backspace tuşunun kendisi, kısayolu olmayan bir komuta verilebilir.").into()),
                None,
            ))
            .child(div().h(px(1.)).bg(p.divider))
            .children(filter_box.map(|e| shortcut_filter_box(p, &e)))
            .child(grid)
            .into_any_element(),
        section(p, t!("Komut paleti")),
        card(
            p,
            L::Clock,
            t!("Komut paletinde geçmiş klasörleri göster"),
            Some(t!("Yazdıkça daha önce gidilen klasörler komutlarla birlikte listelenir. Ctrl+P her zaman yalnızca geçmiş klasörlerde arar.")),
            sw("palette-folders", p, s.palette_folder_history, |s, v| s.palette_folder_history = v),
        ),
        section(p, t!("Gezinme")),
        card(
            p,
            L::Keyboard,
            t!("Tab ile gezinme"),
            Some(t!("Tab ve Shift+Tab klavyeyi nereye götürür. Sekme çubuğunda Sol/Sağ sekme seçer, Enter getirir; kenar çubuğunda oklar gezinir, Enter açar. Diğer bölme seçiliyken Tab dosya listesinden doğrudan diğer bölmeye geçer; tek bölmede her zamanki gibi çalışır.")),
            // One choice for one key: the two flags are never on together.
            dropdown(
                "tab-focus-cycle",
                p,
                if s.tab_focus_cycle { 1u8 } else if s.tab_switches_panes { 2 } else { 0 },
                vec![(0u8, t!("Adres çubuğu, klasör ağacı ve liste").to_string()), (1, t!("Sekmeler, kenar çubuğu ve paneller").to_string()), (2, t!("Çift bölmede diğer bölme").to_string())],
                |s, v| {
                    s.tab_focus_cycle = v == 1;
                    s.tab_switches_panes = v == 2;
                },
            ),
        ),
        // (from Clicking and selecting: a key, looked for among the keys)
        card(
            p,
            L::Keyboard,
            t!("Backspace ile üst klasöre git"),
            Some(t!("Kapalıyken Backspace dosya listesinde geçmişte geri gider. Açıkken filtre boşsa üst klasöre gider.")),
            sw("backspace-to-parent", p, s.backspace_to_parent, |s, v| s.backspace_to_parent = v),
        ),
        section(p, t!("Tuş düzenleri")),
    ];
    // (Total Commander's keys in the file list. Space marks there and F3 opens the preview (issue 5728). Off by default. Its two switches do something only with the keys on so
    // they are the expander's children, dimmed while it is off: they were live rows that did nothing then)
    v.push(toggle_expander(
        "tc-keys",
        p,
        L::Keyboard,
        t!("Total Commander tuşları"),
        Some(t!("Dosya listesinde F5 ve F6 seçimi diğer panele kopyalar ve taşır. Tek panelde bir klasör sorarlar. F7 yeni klasör açar. F8 seçimi siler. Insert imleçteki öğeyi işaretleyip bir alta geçer. Boşluk imleçteki öğeyi işaretler ve yerinde kalır. Yıldız tuşu tümünü işaretler ya da işaretleri kaldırır. F3 önizlemeyi açar. Yenileme Ctrl+R ile yapılır. Paneller arasında Tab ya da komut paletiyle geçilir.")),
        s.tc_keys,
        |s, v| s.tc_keys = v,
        || {
            vec![
                // (F5, F6 and F8 ask first, as Total Commander does; off by default)
                Kid::of(sub(
                    p,
                    t!("Total Commander tuşları önce sorsun (F5, F6, F8)"),
                    Some(t!("F5 kopyalamadan, F6 taşımadan ve F8 silmeden önce öğelerin listesini gösteren bir soru açılır; kopyalama ve taşımada hedef klasör düzenlenebilir. Tamam (Enter) yapar, İptal (Esc) yapmaz. Total Commander tuşları açıkken çalışır.")),
                    sw("tc-confirm-ops", p, s.tc_confirm_ops, |s, v| s.tc_confirm_ops = v),
                )),
                // (the arrows take the marks off as they move, as without the keys; off by default: the marks stay, as in Total Commander)
                Kid::of(sub(
                    p,
                    t!("Total Commander tuşlarında oklar işaretleri kaldırsın"),
                    Some(t!("Ctrl basılı değilken oklar, Home/End ve Page Up/Down imleci taşırken tüm işaretleri ve seçimi kaldırır. Ctrl ile imleç işaretlere dokunmadan gider, Shift seçimi genişletir; Insert, Boşluk ve * işaretlemeye devam eder. Total Commander tuşları açıkken çalışır.")),
                    sw("tc-arrows-unmark", p, s.tc_arrows_unmark, |s, v| s.tc_arrows_unmark = v),
                )),
            ]
        },
        cx,
    ));
    // Shortcuts everywhere: the keys that work outside rustyfiles' windows (the keys whose home is another page, Alt+Space and the
    // like, are linked at its end: `settings_related`)
    part_at(v.len(), Sub::ShortcutsGlobal);
    // (the pins' switch does something only with the history on: its child, dimmed while it is off)
    let clip = toggle_expander(
        "clipboard-history",
        p,
        L::ClipboardPaste,
        t!("Win+V ile rustyfiles pano geçmişini aç"),
        Some(t!("Dosya Gezgini'nin yanında Win+V'yi yalnızca bu anahtar alır; Windows kabuğuyken “Windows tuşu rustyfiles Başlat'ını açsın” da gerekir. rustyfiles çalışırken işe yarar.")),
        s.shell_clip_panel,
        |s, v| s.shell_clip_panel = v,
        || {
            vec![
                Kid::of(sub(
                    p,
                    t!("Sabitlenenler yeniden başlatınca da kalsın"),
                    Some(t!("Yalnızca sabitledikleriniz, Windows hesabınız için şifrelenerek diske kaydedilir; diğer kopyalar bellekte kalır. Bu ayarı ya da pano geçmişini kapatınca dosya silinir.")),
                    sw("clipboard-keep-pins", p, s.clip_keep_pins, |s, v| s.clip_keep_pins = v),
                )),
                Kid::of(sub(
                    p,
                    t!("Tıklayınca sadece kopyala, yapıştırma"),
                    Some(t!("Pano geçmişindeki bir öğeye tıklamak onu yalnızca kopyalar; otomatik yapıştırmaz ve paneli açık tutar.")),
                    sw("clipboard-copy-only", p, s.clip_copy_only, |s, v| s.clip_copy_only = v),
                )),
            ]
        },
        cx,
    );
    v.push(while_running(p, "clipboard-history-background", s, clip));
    let emoji = toggle_expander(
        "emoji-panel",
        p,
        L::Keyboard,
        t!("Win+. ile rustyfiles emoji panelini aç"),
        Some(t!("rustyfiles çalışırken Dosya Gezgini ile birlikte de kullanabilirsiniz. Pano geçmişini açmaz.")),
        s.emoji_panel,
        |s, v| s.emoji_panel = v,
        || {
            // Win+V also opens the shared panel with the Emoji, Kaomoji and Symbols tabs (issue 5761).
            let row = sub(
                p,
                t!("Emoji ekledikten sonra paneli açık tut"),
                Some(t!("Enter veya tıklama ile emoji, kaomoji ya da sembol ekledikten sonra panel açık kalır; kapatmak için Esc’ye basın veya dışına tıklayın. Pano geçmişi öğeleri her zaman kapatır.")),
                sw("emoji-panel-stay-open", p, s.emoji_panel_stay_open, |s, v| s.emoji_panel_stay_open = v),
            );
            vec![if s.shell_clip_panel { Kid::free(row) } else { Kid::of(row) }]
        },
        cx,
    );
    v.push(while_running(p, "emoji-panel-background", s, emoji));
    v.push(usb_hotkey_card(p, s, cx));
    v.extend(crate::snip::settings_cards(p, s));
    v.extend(shell_keys_left(p, s));
    v
}

/// "As the Windows shell": the two keys the shell takes that other programs want (issue 4296; design 1.9.2, 6.11, M33). Rows of
/// the Dock's table, drawn here: both off by default, dimmed outside shell mode, where the keys are Windows' anyway, and Win+V also
/// while our clipboard history takes it.
fn shell_keys_left(p: &Palette, s: &Settings) -> Vec<AnyElement> {
    #[cfg(windows)]
    {
        let keys = crate::dock_page::Section::Keys;
        std::iter::once(section(p, keys.title())).chain(crate::dock_page::rows_of(p, s, keys)).collect()
    }
    #[cfg(not(windows))]
    {
        let _ = (p, s);
        Vec::new()
    }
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
                    rf_ui::a11y::menu_button(div().id(("tag-color", id as usize)), crate::i18n::td(&name), true)
                        .size(px(18.))
                        .rounded_full()
                        .bg(rgb(color))
                        .cursor_pointer()
                        .on_click(move |ev: &ClickEvent, window, cx| {
                            let items = crate::tags::color_items(id, color);
                            fluent_menu::show(Menu { quick: Vec::new(), items }, ev.position(), window, cx);
                        }),
                )
                .child(div().flex_1().text_sm().child(crate::i18n::td(&name)))
                .child(button(("tag-edit", id as usize), p, t!("Yeniden adlandır"), move |window, cx| {
                    // the box starts from the name the list shows: a tag the app came with is kept under its Turkish name and shown
                    // in the interface's language, and the box began with the Turkish one (issue 320)
                    crate::tags::name_dialog(Some((id, crate::i18n::td(&rename_name))), |_| {}, window, cx)
                }))
                .child(button(("tag-del", id as usize), p, t!("Sil"), move |window, cx| {
                    crate::tags::delete_dialog(id, window, cx)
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
                Some(button("tag-new", p, t!("Yeni etiket"), |window, cx| crate::tags::name_dialog(None, |_| {}, window, cx))),
            ))
            .child(div().h(px(1.)).bg(p.divider))
            .child(list)
            .into_any_element(),
    ]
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
            t!("Kod düzenleyici (“Düzenleyicide aç”)"),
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
        docx_template_card(p, s),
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
    key_card(
        p,
        s,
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

/// The reference `.docx` for Markdown / HTML / text into DOCX (empty: the built-in layout): its styles, theme, fonts and page
/// setup are used, so a template made in Word or Pandoc gives the converted files its look.
fn docx_template_card(p: &Palette, s: &Settings) -> AnyElement {
    let label = if s.docx_template.is_empty() { t!("Yerleşik").to_string() } else { s.docx_template.clone() };
    card(
        p,
        L::FileText,
        t!("DOCX şablonu"),
        Some(&label),
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_end()
            .child(button("docx-template-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("DOCX şablonu seç"), PickTarget::DocxTemplate)))
            .child(button("docx-template-reset", p, t!("Varsayılan"), |_, cx| settings::update(cx, |s| s.docx_template.clear())))
            .into_any_element(),
    )
}

/// "Open in Terminal" starts this program (issue 224): the usual ones as buttons, any other one through "Browse". Windows Terminal's
/// button opens a menu of its profiles, each with its own picture as Windows Terminal's new-tab menu shows it, "Default profile", and
/// "Custom…" for arguments written by hand.
#[cfg(not(target_os = "linux"))]
fn terminal_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    const KNOWN: &[(&str, &str)] = &[("pwsh.exe", "PowerShell 7"), ("powershell.exe", "Windows PowerShell"), ("cmd.exe", "cmd")];
    let wt = rf_win::shell::is_windows_terminal(&s.terminal_path);
    let inalterm = rf_win::shell::is_inalterm(&s.terminal_path);
    let has_inalterm = crate::addons_page::installed_on_page(crate::ctx_menu::INALTERM, cx).is_some();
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
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct WtProfiles {
    list: std::rc::Rc<Vec<rf_win::wt_profiles::Profile>>,
    read: Option<std::time::Instant>,
    reading: bool,
}
#[cfg(not(target_os = "linux"))]
impl Global for WtProfiles {}

/// The side of a profile's picture: the menu draws it at 16 px, so 32 is sharp up to 200 % scaling.
#[cfg(not(target_os = "linux"))]
const WT_ICON_PX: u32 = 32;

#[cfg(not(target_os = "linux"))]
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
#[cfg(not(target_os = "linux"))]
#[derive(Debug, PartialEq)]
enum WtChoice {
    Profile(String),
    Custom(String),
}

#[cfg(not(target_os = "linux"))]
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
#[cfg(not(target_os = "linux"))]
const WT_ARGUMENTS_EXAMPLE: &str = r#"-d {folder} ; split-pane -p "Command Prompt" -d {folder}"#;

/// What "Custom…" saves for the text typed; empty is the default profile.
#[cfg(not(target_os = "linux"))]
fn wt_arguments_answer(text: &str) -> Result<String, String> {
    let text = text.trim();
    if rf_win::shell::wt_folder_misplaced(&settings::argument_list(text)) {
        return Err(t!("{folder} yalnızca çalıştırılacak programdan önce, -d ya da --startingDirectory değeri olarak kullanılabilir. O program klasör için . kullanabilir.").to_string());
    }
    Ok(text.to_string())
}

#[cfg(not(target_os = "linux"))]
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
#[cfg(not(target_os = "linux"))]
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
#[cfg(not(target_os = "linux"))]
fn menu_button(id: &'static str, p: &Palette, label: impl Into<SharedString>, items: impl Fn(&mut App) -> Vec<Item> + 'static) -> AnyElement {
    let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
    let seen = bounds.clone();
    let label: SharedString = label.into();
    rf_ui::a11y::menu_button(div().id(id), label.clone(), true)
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
        .child(label)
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

/// Whether `program` is a Windows-only terminal preset carried over from a Windows settings file.
#[cfg(target_os = "linux")]
fn is_windows_terminal_preset(program: &str) -> bool {
    let trimmed = program.trim().trim_matches('"');
    if trimmed.is_empty() || std::path::Path::new(trimmed).is_file() {
        return false;
    }
    let name = std::path::Path::new(trimmed).file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(
        name.as_str(),
        "wt" | "wt.exe" | "windowsterminal" | "windowsterminal.exe" | "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh.exe"
    )
}

/// Formats a Linux terminal program and its optional argument string as a single editable command line.
#[cfg(target_os = "linux")]
fn format_linux_terminal_command(program: &str, arguments: &str) -> String {
    let program = program.trim();
    let arguments = arguments.trim();
    if program.is_empty() {
        return String::new();
    }
    let quoted_program = if program.chars().any(|c| c.is_whitespace()) {
        if program.contains('"') { format!("'{program}'") } else { format!("\"{program}\"") }
    } else {
        program.to_string()
    };
    if arguments.is_empty() { quoted_program } else { format!("{quoted_program} {arguments}") }
}

/// Parses a Linux terminal command line into `(program, arguments)`. Empty returns empty strings (automatic selection).
#[cfg(target_os = "linux")]
fn parse_linux_terminal_command(text: &str) -> Result<(String, String), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok((String::new(), String::new()));
    }
    if text.contains('\0') {
        return Err(t!("Tırnak işareti kapatılmamış.").to_string());
    }
    let mut program = String::new();
    let mut quote: Option<char> = None;
    let mut rest_start = text.len();
    for (idx, ch) in text.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => program.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                rest_start = idx;
                break;
            }
            None => program.push(ch),
        }
    }
    if quote.is_some() {
        return Err(t!("Tırnak işareti kapatılmamış.").to_string());
    }
    let rest = text[rest_start..].trim();
    let mut arg_quote: Option<char> = None;
    for ch in rest.chars() {
        match arg_quote {
            Some(q) if ch == q => arg_quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => arg_quote = Some(ch),
            None => {}
        }
    }
    if arg_quote.is_some() {
        return Err(t!("Tırnak işareti kapatılmamış.").to_string());
    }
    Ok((program, rest.to_string()))
}

#[cfg(target_os = "linux")]
fn linux_terminal_command_dialog(initial: String, window: &mut Window, cx: &mut App) {
    crate::prompt::show(
        t!("Terminal komutu"),
        Some(t!("{folder}, açılacak klasördür. Boş bırakırsanız otomatik seçim kullanılır.").to_string()),
        Some((initial, "kitty --directory {folder}".to_string())),
        vec![
            crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, |text, _, cx| {
                let (program, args) = parse_linux_terminal_command(&text.unwrap_or_default())?;
                settings::update(cx, move |s| {
                    s.choose_terminal(program);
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

/// "Open in Terminal" on Linux: discovered installed terminals as buttons, a custom command dialog supporting `{folder}`, "Browse"
/// for any executable, and "Automatic".
#[cfg(target_os = "linux")]
fn terminal_card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    static LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let (terminals, auto_name, fresh) = rf_win::terminals::peek();
    if !fresh && !LOOKING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        cx.spawn(async move |cx| {
            let changed = cx.background_executor().spawn(async { rf_win::terminals::refresh() }).await;
            LOOKING.store(false, std::sync::atomic::Ordering::Relaxed);
            if changed {
                let _ = cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }
    let auto = s.terminal_path.is_empty() || is_windows_terminal_preset(&s.terminal_path);
    let label = if auto {
        match auto_name {
            Some(Some(name)) => format!("{}: {name}", t!("Otomatik")),
            Some(None) => format!("{}: {}", t!("Otomatik"), t!("Terminal bulunamadı")),
            None => t!("Otomatik").to_string(),
        }
    } else if !s.terminal_arguments.is_empty() {
        format_linux_terminal_command(&s.terminal_path, &s.terminal_arguments)
    } else {
        rf_win::terminals::name_of(&terminals, &s.terminal_path).map_or_else(|| s.terminal_path.clone(), str::to_string)
    };
    let initial = if auto { String::new() } else { format_linux_terminal_command(&s.terminal_path, &s.terminal_arguments) };
    let choices = terminals.iter().enumerate().map(|(i, terminal)| {
        let exe = terminal.exe.display().to_string();
        button(("terminal-pick", i), p, terminal.name, move |_, cx| {
            let exe = exe.clone();
            settings::update(cx, move |s| s.choose_terminal(exe))
        })
    });
    card(
        p,
        L::SquareTerminal,
        t!("Terminal"),
        Some(&label),
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_end()
            .children(choices)
            .child(button("terminal-command", p, t!("Komut…"), move |window, cx| {
                linux_terminal_command_dialog(initial.clone(), window, cx)
            }))
            .child(button("terminal-browse", p, t!("Gözat"), |window, cx| pick_into(window, cx, t!("Terminal seç"), PickTarget::Terminal)))
            .child(button("terminal-reset", p, t!("Otomatik"), |_, cx| {
                settings::update(cx, |s| s.choose_terminal(String::new()))
            }))
            .into_any_element(),
    )
}

#[cfg(all(test, target_os = "linux"))]
mod linux_terminal_tests {
    use super::{format_linux_terminal_command, is_windows_terminal_preset, parse_linux_terminal_command};

    #[test]
    fn parses_linux_terminal_commands() {
        assert_eq!(parse_linux_terminal_command("   "), Ok((String::new(), String::new())));
        assert_eq!(parse_linux_terminal_command("kitty"), Ok(("kitty".into(), String::new())));
        assert_eq!(
            parse_linux_terminal_command("kitty --directory {folder}"),
            Ok(("kitty".into(), "--directory {folder}".into()))
        );
        assert_eq!(
            parse_linux_terminal_command(r#""/opt/my term/bin" --cwd "{folder}""#),
            Ok(("/opt/my term/bin".into(), r#"--cwd "{folder}""#.into()))
        );
        assert_eq!(
            parse_linux_terminal_command("flatpak run org.example.Terminal --workdir={folder}"),
            Ok(("flatpak".into(), "run org.example.Terminal --workdir={folder}".into()))
        );
        assert!(parse_linux_terminal_command(r#""/opt/my term"#).is_err());
        assert!(parse_linux_terminal_command(r#"kitty --title "unclosed"#).is_err());
    }

    #[test]
    fn formats_linux_terminal_commands_for_roundtrip() {
        assert_eq!(format_linux_terminal_command("", ""), "");
        assert_eq!(format_linux_terminal_command("kitty", ""), "kitty");
        let formatted = format_linux_terminal_command("/opt/my term/bin", "--cwd={folder}");
        assert_eq!(formatted, r#""/opt/my term/bin" --cwd={folder}"#);
        assert_eq!(parse_linux_terminal_command(&formatted), Ok(("/opt/my term/bin".into(), "--cwd={folder}".into())));
        let with_double_quote = format_linux_terminal_command(r#"/opt/a"b/term"#, "--hold");
        assert_eq!(with_double_quote, r#"'/opt/a"b/term' --hold"#);
        assert_eq!(parse_linux_terminal_command(&with_double_quote), Ok((r#"/opt/a"b/term"#.into(), "--hold".into())));
    }

    #[test]
    fn detects_windows_terminal_presets() {
        for preset in ["wt.exe", "WT.EXE", "wt", "cmd.exe", "powershell.exe", "pwsh.exe", "WindowsTerminal.exe"] {
            assert!(is_windows_terminal_preset(preset), "{preset}");
        }
        assert!(!is_windows_terminal_preset("kitty"));
        assert!(!is_windows_terminal_preset("pwsh"));
        assert!(!is_windows_terminal_preset("/usr/bin/ghostty"));
    }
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
    note_choices(options.iter().map(|(_, l)| l.as_str()));
    let label = options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_default();
    select_box(id, p, label, move |_| {
        options.iter().map(|(v, l)| {
            let v = *v;
            Choice::new(l.clone(), v == current, move |_, cx| look_update(cx, |s| set(s, v)))
        }).collect()
    })
}

/// What DirectLook's switch does (on wakes its process, off ends it), for the Overview's feature chip (design 4.10).
pub(crate) fn set_directlook(on: bool, window: &mut Window, cx: &mut App) {
    if on {
        directlook_on(window, cx);
    } else {
        settings::update(cx, |s| s.directlook_enabled = false);
        crate::look::ipc::send(crate::look::ipc::Msg::Quit, false);
    }
}

/// Turns DirectLook on, as its switch does (the Turn on of the rows that need it).
fn directlook_on(_: &mut Window, cx: &mut App) {
    settings::update(cx, |s| s.directlook_enabled = true);
    crate::look::ipc::send(crate::look::ipc::Msg::Wake, true);
}

/// What Space opens in the file list, from the two switches as the file list reads them (`workspace.rs`: QuickLook is asked first,
/// so it wins): DirectLook when neither is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpaceOpens {
    DirectLook,
    QuickLook,
    Seer,
}

impl SpaceOpens {
    pub(crate) const ALL: [SpaceOpens; 3] = [SpaceOpens::DirectLook, SpaceOpens::QuickLook, SpaceOpens::Seer];

    pub(crate) fn of(s: &Settings) -> Self {
        if s.space_quicklook {
            SpaceOpens::QuickLook
        } else if s.space_seer {
            SpaceOpens::Seer
        } else {
            SpaceOpens::DirectLook
        }
    }

    /// Writes the choice as the file list expects it: at most one of the two on.
    pub(crate) fn write(self, s: &mut Settings) {
        s.space_quicklook = self == SpaceOpens::QuickLook;
        s.space_seer = self == SpaceOpens::Seer;
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            SpaceOpens::DirectLook => "DirectLook",
            SpaceOpens::QuickLook => "QuickLook",
            SpaceOpens::Seer => "Seer",
        }
    }

    fn icon(self) -> L {
        match self {
            SpaceOpens::DirectLook => L::Eye,
            SpaceOpens::QuickLook => L::ScanEye,
            SpaceOpens::Seer => L::Search,
        }
    }
}

#[cfg(test)]
mod space_opens_tests {
    use super::SpaceOpens;
    use crate::settings::Settings;

    /// Guard 13 of the design (5.2) for Space opens: each choice writes the two switches as the file list reads them, reading
    /// them back gives the choice, and the old both-on state reads as QuickLook, which the file list asks first (`workspace.rs`).
    #[test]
    fn space_opens_reads_and_writes_its_two_switches() {
        for o in SpaceOpens::ALL {
            let mut s = Settings { space_quicklook: true, space_seer: true, ..Default::default() };
            o.write(&mut s);
            assert_eq!(SpaceOpens::of(&s), o);
            assert!(!(s.space_quicklook && s.space_seer));
        }
        assert_eq!(SpaceOpens::of(&Settings::default()), SpaceOpens::DirectLook);
        assert_eq!(SpaceOpens::of(&Settings { space_quicklook: true, space_seer: true, ..Default::default() }), SpaceOpens::QuickLook);
    }
}

fn look_starts_with_windows(on: bool) {
    if let Some((exe, args)) = crate::look::ipc::start_with_windows_command() {
        if let Err(e) = rf_win::dialogs::set_start_with_windows_as("DirectLook", &exe, &args, on) {
            log::warn!("DirectLook start with Windows: {e}");
        }
    }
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
        t!("DirectLook: Boşlukla önizleme"),
        Some(t!("Boşluk ile önizleme. Ayrı bir program olarak çalışır: rustyfiles'ı yavaşlatmaz, biri kapanınca öteki etkilenmez.")),
        switch("dl-enabled", p, enabled, move |window, cx| if enabled {
            settings::update(cx, |s| s.directlook_enabled = false);
            crate::look::ipc::send(crate::look::ipc::Msg::Quit, false);
        } else {
            directlook_on(window, cx);
        }),
    )];
    // QuickLook or Seer instead (asked on Discord): shown with DirectLook off too, as that is how it is meant to be used. One choice
    // for the two switches that were one choice (design 4.7, M27; inventory-d §1); stored as before, `SpaceOpens`
    let opens = SpaceOpens::of(s);
    let space_desc = if s.space_quicklook && s.space_seer {
        t!("Ayar dosyasında iki anahtar da açık: “{x}” geçerli. Bir seçim yapınca düzelir.").replace("{x}", "QuickLook")
    } else {
        (match opens {
            SpaceOpens::QuickLook if s.quicklook_path.is_empty() && !crate::quicklook::installed() => t!("QuickLook kurulu değil: Microsoft Store'dan ya da GitHub'dan (QL-Win/QuickLook) kurulabilir."),
            SpaceOpens::QuickLook => t!("Dosyalar QuickLook'a gönderilir ve açık önizleme seçimi izler. DirectLook'u yukarıdan kapatabilirsiniz."),
            SpaceOpens::Seer => t!("Seer ayrı bir uygulamadır, 1218.io'dan ya da Microsoft Store'dan alınır. Açık bir önizleme seçimi izler."),
            SpaceOpens::DirectLook => t!("Boşluk seçili dosyayı DirectLook'ta önizler. QuickLook ya da Seer kuruluysa onlar da seçilebilir."),
        })
        .to_string()
    };
    v.push(
        shell(p)
            .child(card_body(p, L::ScanEye, t!("Boşluk şunu açsın").into(), Some(space_desc.into()), None))
            .child(crate::settings_cards::pick_cards(
                "space-opens",
                p,
                opens,
                SpaceOpens::ALL.iter().map(|o| (*o, o.name().to_string())).collect(),
                |p, _, o| crate::settings_cards::icon_preview(p, o.icon()),
                true,
                vec!["space_quicklook", "space_seer"],
                |s, v| v.write(s),
            ))
            .into_any_element(),
    );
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
    // The rows below do something only with DirectLook on. They are there with it off too, dimmed, each with a Turn on (design
    // 1.7.2, F9): the page used to end here, and its Content and Files to preview pages were empty, so the search found none of them.
    let n = std::cell::Cell::new(0usize);
    let dl = |row: AnyElement| -> AnyElement {
        n.set(n.get() + 1);
        needs_on(p, ("dl-needs", n.get()), enabled, t!("DirectLook: Boşlukla önizleme"), row, directlook_on)
    };
    // Opening a picture with a double click: the system's photo viewer was opening instead, and the arrows of the preview window
    // are how a folder of pictures gets flipped through (asked for)
    let po = s.look_pictures_open;
    v.push(dl(card(
        p,
        L::Image,
        t!("Çift tıklama resimleri DirectLook'ta açsın"),
        Some(t!(
            "Bir resme çift tıklamak ya da Enter onu sistemin fotoğraf görüntüleyicisi yerine önizleme penceresinde gösterir; oklarla klasördeki resimler arasında gezilir."
        )),
        switch("dl-pictures-open", p, po, move |_, cx| settings::update(cx, |s| s.look_pictures_open = !po)),
    )));
    v.push(dl(card(
        p,
        L::Monitor,
        t!("Explorer ve masaüstünde de Boşluk ile önizle"),
        Some(t!("Boşluk, Dosya Gezgini'nde ve masaüstünde de önizler. rustyfiles bunun için klavyeyi her yerde dinler ve Windows ile başlar.")),
        switch("look-wide", p, l.look_system_wide, {
            let on = l.look_system_wide;
            move |_, cx| {
                look_update(cx, |s| s.look_system_wide = !on);
                look_starts_with_windows(!on);
                crate::look::ipc::send(crate::look::ipc::Msg::Wake, true);
            }
        }),
    )));
    if l.look_system_wide && !l.look_ignore_quicklook && crate::look::system::quicklook_running() {
        v.push(dl(card(
            p,
            L::TriangleAlert,
            t!("QuickLook çalışıyor"),
            Some(t!("İki uygulama aynı tuşu dinlemesin diye sistem geneli kısayol başlatılmadı")),
            button("look-force", p, t!("Yine de aç"), |window, cx| {
                look_update(cx, |s| s.look_ignore_quicklook = true);
                window.refresh();
            }),
        )));
    }
    let _ = cx;
    v.extend([
        section(p, t!("Pencere")),
        dl(card(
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
        )),
        dl(card(p, L::PictureInPicture, t!("Her zaman üstte"), None, lsw("look-top", p, l.look_topmost, |s, v| s.look_topmost = v))),
        dl(card(p, L::PanelBottom, t!("Görev çubuğunda göster"), None, lsw("look-taskbar", p, l.look_show_in_taskbar, |s, v| s.look_show_in_taskbar = v))),
        dl(card(
            p,
            L::AppWindow,
            t!("Bildirim alanında DirectLook simgesi"),
            Some(t!("rustyfiles arka planda çalışırken gösterilmez: tek simge rustyfiles'ınkidir")),
            lsw("look-tray", p, l.look_tray_icon, |s, v| s.look_tray_icon = v),
        )),
        dl(card(p, L::MousePointerClick, t!("Açılınca pencereyi odakla"), Some(t!("Kapalıyken klavye Explorer'da kalır: oklarla dosyalar arasında gezinilir")), lsw("look-focus", p, l.look_focus_on_open, |s, v| s.look_focus_on_open = v))),
        dl(card(p, L::CircleX, t!("Başka pencereye geçince kapat"), Some(t!("Sabitlenmiş pencereler açık kalır")), lsw("look-lostfocus", p, l.look_close_on_lost_focus, |s, v| s.look_close_on_lost_focus = v))),
        dl(card(p, L::Keyboard, t!("Önizlemenin tuşları listeden de çalışsın"), Some(t!("Önizlemede video ya da ses varken klavye listedeyse: K ya da P duraklatır ve oynatır, J ve L 10 saniye geri ve ileri gider, Q önizlemeyi kapatır. Bu harfler o sırada listede ad aramaz; yazmaya başladığınız bir adın içinde arar. Kapalıyken bu tuşlar önizlemeye tıklayınca çalışır.")), lsw("look-list-keys", p, l.look_keys_from_list, |s, v| s.look_keys_from_list = v))),
        dl(card(p, L::Zap, t!("Geçiş animasyonu"), None, lsw("look-transition", p, l.look_transition, |s, v| s.look_transition = v))),
        dl(card(p, L::RefreshCw, t!("Yeniden yükle düğmesi"), None, lsw("look-reload", p, l.look_show_reload, |s, v| s.look_show_reload = v))),
        dl(card(p, L::Maximize2, t!("Pencere her dosyaya uysun"), Some(t!("Ok tuşlarıyla başka bir dosyaya geçince pencere o dosyanın boyutunu alır. Kendiniz boyutlandırdığınız ya da ekranı kaplayan bir pencere olduğu gibi kalır. Kapalıyken pencere boyutunu korur.")), lsw("look-fit-each", p, l.look_fit_each_file, |s, v| s.look_fit_each_file = v))),
        dl(card(p, L::FolderSync, t!("Dosya değişince yeniden yükle"), None, lsw("look-autoreload", p, l.look_auto_reload, |s, v| s.look_auto_reload = v))),
    ]);
    part_at(v.len(), Sub::LookContent);
    v.extend([
        section(p, t!("DirectLook'un gösterdikleri")),
        dl(card(
            p,
            L::Image,
            t!("Resim zemini"),
            None,
            ldropdown(
                "look-imgtheme",
                p,
                l.look_image_theme,
                vec![(LookImageTheme::Dark, t!("Koyu").into()), (LookImageTheme::Light, t!("Aydınlık").into())],
                |s, v| s.look_image_theme = v,
            ),
        )),
        dl(card(p, L::FileText, t!("PDF kenarlığını gizle"), None, lsw("look-pdf-borderless", p, l.look_pdf_borderless, |s, v| s.look_pdf_borderless = v))),
        dl(card(p, L::RotateCw, t!("Videoları döngüde oynat"), None, lsw("look-loop", p, l.look_loop, |s, v| s.look_loop = v))),
        dl(card(p, L::VolumeX, t!("Videoları sessiz başlat"), Some(t!("Önizlemede video seçildiğinde ses kapalı başlar; oynatma denetiminden açabilirsiniz")), lsw("look-muted", p, l.look_muted, |s, v| s.look_muted = v))),
        dl(card(p, L::List, t!("Metinde satır numaraları"), Some(t!("Önizlemede Alt+L")), lsw("look-lines", p, l.look_text_line_numbers, |s, v| s.look_text_line_numbers = v))),
        dl(card(p, L::TextAlignJustify, t!("Metinde sözcük kaydırma"), Some(t!("Önizlemede Alt+Z")), lsw("look-wrap", p, l.look_text_wrap, |s, v| s.look_text_wrap = v))),
    ]);
    #[cfg(windows)]
    v.push(dl(card(
        p,
        L::Package,
        t!("3B modelleri F3D ile göster"),
        Some(t!("rustyfiles'ın kendisinin çizmediği türler için (STEP, USD gibi). Ücretsiz F3D programı (f3d.app) kurulu olmalıdır; açık olduğu sürece bir işlemci çekirdeğini meşgul eder.")),
        lsw("look-f3d", p, l.look_f3d, |s, v| s.look_f3d = v),
    )));
    // text font and size
    let font_label = if l.look_text_font.is_empty() { t!("Varsayılan").to_string() } else { l.look_text_font.clone() };
    let cur_font = l.look_text_font.clone();
    v.push(dl(card(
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
    )));
    let cur_size = l.look_text_font_size.round() as u32;
    v.push(dl(card(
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
    )));
    // which file types DirectLook previews (its own page until M19 merged it into this one: three rows, design 1.7.3)
    v.push(section(p, t!("Dosya türleri")));
    v.push(dl(card(
        p,
        L::ListFilter,
        t!("DirectLook hangi dosyaları önizlesin"),
        None,
        ldropdown(
            "look-ext-mode",
            p,
            l.look_ext_allow_mode,
            vec![(false, t!("Hepsi, listedekiler hariç").to_string()), (true, t!("Yalnızca listedekiler").to_string())],
            |s, v| s.look_ext_allow_mode = v,
        ),
    )));
    let allow = l.look_ext_allow_mode;
    let list = if allow { l.look_ext_allowlist.clone() } else { l.look_ext_blocklist.clone() };
    let shown = if list.trim().is_empty() { "—".to_string() } else { list.clone() };
    v.push(dl(card(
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
    )));
    v
}

fn update_recent_rules(cx: &mut App, change: impl FnOnce(&mut Rules)) {
    settings::update(cx, |s| {
        let mut rules = Rules::read(&s.recent_excluded_exts, &s.recent_paused_exts);
        change(&mut rules);
        (s.recent_excluded_exts, s.recent_paused_exts) = rules.values();
    });
}

fn add_recent_extensions(window: &mut Window, cx: &mut App) {
    let ok = crate::prompt::Button::new(t!("Ekle"), crate::prompt::Kind::Primary, |text, _, cx| {
        let added = normalize_exts(&text.unwrap_or_default());
        if added.is_empty() || added.split(';').any(|ext| ext.ends_with('.') || ext.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])) {
            return Err(t!("Geçerli bir dosya uzantısı girin.").to_string());
        }
        let current = &cx.global::<Settings>().recent_excluded_exts;
        if added.split(';').all(|ext| current.split(';').any(|e| e == ext)) {
            return Err(t!("Bu uzantılar zaten listede.").to_string());
        }
        update_recent_rules(cx, |rules| rules.add(&added));
        Ok(())
    });
    crate::prompt::show(
        t!("Dosya uzantısı ekle"),
        Some(t!("Uzantıları virgülle ayırın. Örnek: .lock, .tmp, .bak").to_string()),
        Some((String::new(), ".lock, .bak".to_string())),
        vec![ok, crate::prompt::Button::cancel()],
        window,
        cx,
    );
}

fn recent_extension_rows(p: &Palette, enabled: bool, rules: &Rules) -> Vec<AnyElement> {
    let help = if enabled {
        t!("Açık olan uzantılar gizlenir. Kapalı olanlar listede kalır.")
    } else {
        t!("Ana filtre kapalı. Seçimleriniz saklanır.")
    };
    let mut rows = vec![sub(
        p,
        t!("Son kullanılanlarda gizlenecek uzantılar"),
        Some(help),
        button("hm-recent-add", p, t!("Ekle"), add_recent_extensions),
    )];
    for (i, (ext, on)) in rules.entries.iter().enumerate() {
        let active = *on;
        let change = ext.clone();
        let remove = ext.clone();
        let controls = h_flex().gap_3().items_center()
            .child(switch(("hm-recent-toggle", i), p, active, move |_, cx| {
                update_recent_rules(cx, |r| r.set_active(&change, !active));
            }))
            .child(icon_button(("hm-recent-remove", i), p, L::X, t!("Listeden kaldır"), move |_, cx| {
                update_recent_rules(cx, |r| r.remove(&remove));
            }));
        let hint = if enabled && !active {
            rules.covered_by(ext).map(|other| format!("{} {other}", t!("Şu uzantı nedeniyle hâlâ gizli")))
        } else {
            None
        };
        rows.push(sub(p, ext, hint.as_deref(), controls.into_any_element()));
    }
    rows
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

#[cfg(all(test, not(target_os = "linux")))]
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
    // user can pick the default app, in Windows' own page). Otherwise the row is dimmed and says what it needs: it used to vanish,
    // and the Archives page did not say why it was not there (design 1.4.6).
    note_as(Sub::FilesArchives);
    let archives = {
        let row = card(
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
        );
        if dfm_on { row } else { inert_with_line(p, 50., t!("Yalnızca “{x}” açıkken işe yarar.").replace("{x}", t!("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın")), row) }
    };
    let mut out: Vec<AnyElement> = Vec::new();
    part_at(out.len(), Sub::GeneralBackup);
    out.extend(vec![
        link_row(p, "export", L::Upload, t!("Ayarları dışa aktar"), None, |window, cx| pick_into(window, cx, t!("Ayarları dışa aktar"), PickTarget::Export)),
        link_row(p, "import", L::Download, t!("Ayarları içe aktar"), None, |window, cx| pick_into(window, cx, t!("Ayarları içe aktar"), PickTarget::Import)),
        // (in the text editor chosen under Developer tools, as Edit (F4) does: it was always Notepad, issue 1138)
        link_row(p, "edit-file", L::FilePen, t!("Ayar dosyasını düzenle"), Some(t!("settings.toml metin düzenleyicide açılır")), |window, cx| {
            if let Some(path) = settings::path() {
                crate::workspace::edit_in_text_editor(vec![path], cx.global::<Settings>().text_editor_path.clone(), window, cx);
            }
        }),
    ]);
    out.push(reset_all_card(p));
    // rustyfiles and Windows › Startup and background (design 1.1.2, M14): the two switches people looked for under General
    part_at(out.len(), Sub::WindowsStartup);
    let hide_tray = s.hide_tray_icon;
    let pp = *p;
    out.extend(vec![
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
        // (the tray icon's switch is its child: it does something only while rustyfiles stays in the background, design 1.1.2;
        // it stood beside it as a card of its own)
        toggle_expander(
            "run-in-background",
            p,
            L::PanelBottom,
            t!("Pencere kapatılınca arka planda çalışmaya devam et"),
            Some(t!("Bildirim alanında bir simge kalır; yeni pencere anında açılır")),
            s.run_in_background,
            |s, v| s.run_in_background = v,
            move || {
                // Separate switch so background mode can keep running without showing a tray icon (issue 2504).
                vec![Kid::of(sub(
                    &pp,
                    t!("Tepsi simgesini gizle"),
                    Some(t!("Tepside simge göstermeden arka planda çalışmayı sürdürür")),
                    switch("hide-tray-icon", &pp, hide_tray, move |_, cx| settings::update(cx, |s| s.hide_tray_icon = !hide_tray)),
                ))]
            },
            cx,
        ),
    ]);
    part_at(out.len(), Sub::FilesCopy);
    out.push(section(p, t!("Kopyalama motoru")));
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
        // (issue 4492: Keep both was always the highlighted answer)
        card(
            p,
            L::CopyPlus,
            t!("Ad çakışmasında öne çıkan yanıt"),
            Some(t!("Kopyalanan ya da taşınan bir ad hedefte zaten varsa, işlemin kartında renkli gösterilen düğme. Diğerleri yine bir tıkla seçilir.")),
            dropdown(
                "conflict-primary",
                p,
                s.conflict_primary,
                vec![
                    (crate::settings::ConflictPrimary::KeepBoth, t!("İkisini de tut").into()),
                    (crate::settings::ConflictPrimary::Replace, t!("Değiştir").into()),
                    (crate::settings::ConflictPrimary::Skip, t!("Atla").into()),
                ],
                |s, v| s.conflict_primary = v,
            ),
        ),
        // (issues 1524 and 4288: the question on the status bar's strip was missed)
        card(
            p,
            L::MessageSquare,
            t!("Ad çakışmasını pencerenin ortasında sor"),
            Some(t!("Kopyalanan ya da taşınan bir ad hedefte zaten varsa soru bir iletişim kutusunda açılır. İlerleme şeridi ya da kartı yerinde kalır.")),
            sw("conflict-in-dialog", p, s.conflict_in_dialog, |s, v| s.conflict_in_dialog = v),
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
                std::iter::once((0, t!("Sınırsız").to_string())).chain([5u32, 10, 25, 50, 100, 250].into_iter().map(|m| (m, format!("{m} {}/{}", rf_core::format::unit_name(2), t!("sn"))))).collect(),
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
    // (issues 3930 and 615)
    #[cfg(windows)]
    out.push(card(
        p,
        L::Copy,
        t!("Sağ tuşla sürükleme menüsünde TeraCopy"),
        Some(t!("TeraCopy yüklüyse, sağ tuşla sürükleyip bırakınca açılan menü kopyalamayı ve taşımayı ona da verebilir. İşi TeraCopy kendi penceresinde yapar.")),
        sw("teracopy-drop-menu", p, s.teracopy_in_drop_menu, |s, v| s.teracopy_in_drop_menu = v),
    ));
    // Files and folders › Copy and move › Progress and notifications (design 1.4.5, M17): General's "İşlemler ve bildirimler" page;
    // people were sent to Advanced for the transfer progress (faq-discord §1.22)
    out.push(section(p, t!("İlerleme ve bildirimler")));
    out.extend(vec![
        card(
            p,
            L::ListChecks,
            t!("İlerleme nerede görünsün"),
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
    ]);
    part_at(out.len(), Sub::Performance);
    out.extend(vec![
        shell(p)
            .child(card_body(
                p,
                L::Activity,
                t!("Çizim").into(),
                Some(t!("Otomatik ekran kartıyla çizer, bir oyun onu meşgul ederken işlemciye geçer. rustyfiles çok CPU kullanıyorsa Ekran kartı'nı deneyin.").into()),
                Some(dropdown(
                    "renderer",
                    p,
                    s.renderer,
                    vec![(RendererPref::Auto, t!("Otomatik").into()), (RendererPref::Gpu, t!("Ekran kartı (GPU)").into()), (RendererPref::Cpu, t!("İşlemci (CPU)").into())],
                    |s, v| s.renderer = v,
                )),
            ))
            .child(div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_tertiary).child(live))
            .into_any_element(),
    ]);
    // rustyfiles and Windows › Replace File Explorer (design 1.1.1, M14): the run mode on top, the switches it sets under it
    part_at(out.len(), Sub::WindowsExplorer);
    // Explorer's windows are caught by the file manager's own process, so with background mode off only while a window is open: the
    // row still works then, so it stays live and says so (design 1.0, "works only while rustyfiles runs")
    let catch_explorer = card(
        p,
        L::ExternalLink,
        t!("Explorer pencereleri rustyfiles'a taşınsın"),
        Some(t!("Bir program bir klasörü Explorer'da açınca pencere kapanır ve klasör burada açılır. Bu Bilgisayar ve Denetim Masası Explorer'da kalır.")),
        sw("catch-explorer", p, s.catch_explorer_windows, |s, v| s.catch_explorer_windows = v),
    );
    let catch_explorer = if s.run_in_background {
        catch_explorer
    } else {
        let line = t!("Yalnızca rustyfiles çalışırken işe yarar. Pencere kapalıyken de işe yaraması için “{x}” ayarını açın.").replace("{x}", t!("Pencere kapatılınca arka planda çalışmaya devam et"));
        v_flex()
            .child(catch_explorer)
            .child(turn_on_line(p, "catch-explorer-background", 50., line, t!("Şimdi aç"), |_, cx| settings::update(cx, |s| s.run_in_background = true)))
            .into_any_element()
    };
    let can_go_away = rf_win::portable::can_go_away();
    let open_folders = card(
        p,
        L::AppWindow,
        t!("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın"),
        Some(t!("Klasörler, Win+E ve Dosya Gezgini'nin kendisi rustyfiles'ta açılır, yalnızca bu Windows kullanıcısı için. Dosya Gezgini'ni geri almak için kapatın.")),
        switch("dfm", p, dfm_on, move |window, cx| {
            // (on the one worker of these writes, so an Undo runs after the turning on it undoes)
            let done = crate::settings_risky::default_fm(if dfm_on { crate::settings_risky::Fm::Off } else { crate::settings_risky::Fm::On });
            crate::settings_risky::refresh_after(done, cx);
            // (turned on, folders and Win+E open here only: if rustyfiles then fails, nothing opens them, so the change is
            // undone by itself unless kept, design 4.9, M30. Turning it off gives Explorer back and asks nothing)
            if !dfm_on {
                crate::settings_risky::ask_default_fm(false, window, cx);
            }
            window.refresh();
        }),
    );
    // A portable copy that can go away does not become the program Windows opens folders with (issue 6401). On already, from before
    // that, the switch still turns it off.
    let open_folders = if can_go_away {
        let why = t!("Bu taşınabilir bir kopya: klasörü taşınır ya da silinirse Windows klasörleri açamaz.");
        v_flex()
            .child(if dfm_on { open_folders } else { inert_row(open_folders) })
            .child(div().pl(px(56.)).pr_4().pb_3().text_xs().text_color(p.text_tertiary).child(why))
            .into_any_element()
    } else {
        open_folders
    };
    out.extend(vec![run_mode_card(p, s), open_folders, catch_explorer]);
    // (Explorer's own icon on the taskbar starts Explorer itself, which the switches above may not catch: issue 4618)
    #[cfg(windows)]
    out.push(crate::taskbar_pin::row(p, cx));
    #[cfg(windows)]
    out.push(crate::explorer_entry::row(p, cx));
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
    part_at(out.len(), Sub::WindowsExplorer);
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
    // every folder answer "Application not found", and it also wins over the switch above): said, with a way to take its place.
    // Another copy of rustyfiles too: the switch above looks on in every copy, whichever one Windows starts.
    let exe = std::env::current_exe().map(|e| rf_win::package::launch_path(&e).display().to_string()).unwrap_or_default();
    let program = rf_win::default_fm::other_folder_handler(rf_win::default_fm::CLASSES);
    let copy = program.is_none();
    if let Some(other) = program.or_else(|| rf_win::default_fm::other_copy(&exe, rf_win::default_fm::CLASSES)) {
        let who = other.program.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| other.command.clone());
        let mut text = t!("{program} klasörleri açan program olarak kayıtlı: Windows klasörleri onunla açar, rustyfiles'ın varsayılan dosya yöneticisi ayarı geçerli olmaz.").replace("{program}", &who);
        if !other.program_exists {
            text.push(' ');
            text.push_str(t!("Bu program artık bulunamıyor, bu yüzden klasörler açılmıyor olabilir (\"Uygulama bulunamadı\")."));
        }
        let (title, label) = if copy {
            (t!("Klasörleri rustyfiles'ın başka bir kopyası açıyor"), t!("Bu kopyayı kullan"))
        } else {
            (t!("Klasörleri başka bir program açıyor"), t!("Yine de rustyfiles kullansın"))
        };
        let mut take = button("dfm-take-over", p, label, move |window, cx| {
            // (folders open here only then, as with the switch: asked to keep, design 4.9; the undo gives the other program back)
            let was_on = crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed);
            // (another copy of ours: turning it on here is enough)
            let job = if copy { crate::settings_risky::Fm::On } else { crate::settings_risky::Fm::TakeOver };
            let done = crate::settings_risky::default_fm(job);
            crate::settings_risky::refresh_after(done, cx);
            crate::settings_risky::ask_default_fm(was_on, window, cx);
            window.refresh();
        });
        if can_go_away {
            take = inert_row(take);
        }
        out.push(card(p, L::TriangleAlert, title, Some(&text), take));
    }
    part_at(out.len(), Sub::FilesArchives);
    out.push(archives);
    // rustyfiles and Windows › Open and Save windows (design 1.1.3, M14): the switch heads an expander with what belongs to it, so
    // its rows show whatever the switch says (dimmed while it is off) and the page no longer reads as six unrelated cards
    part_at(out.len(), Sub::WindowsDialogs);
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
    // (the switch and the "Turn on" of the lines below do the same; without the DLL neither does anything)
    let set_dialogs = move |on: bool| {
        if !has_dll && on {
            return;
        }
        std::thread::spawn(move || {
            let classes = rf_win::dialog_reg::CLASSES;
            let r = crate::set_file_dialogs(on);
            if let Err(e) = r {
                log::warn!("file dialogs: {e:#}");
            }
            crate::FILE_DIALOGS.store(rf_win::dialog_reg::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
        });
    };
    let dialogs_title = t!("Aç / Kaydet pencerelerinde rustyfiles");
    let dialogs_switch = switch("dlg", p, dialogs_on, move |window, cx| {
        // (without the DLL the switch does nothing, so it does not open the card either)
        if !dialogs_on && has_dll {
            open_once("dialogs", cx);
        }
        set_dialogs(!dialogs_on);
        window.refresh();
    });
    let (pp, see_through, rail, placement, auto_jump, open_tabs) = (*p, s.picker_see_through, s.picker_sidebar_rail, s.dialog_placement, s.dialog_auto_jump, s.dialog_open_tabs);
    // (the Open / Save window is matte unless it shows the window's own material, and Mica is never matte: the switch does something
    // only while the window is HyperGlass or Acrylic, `workspace::picker_matte`)
    let glass_window = matches!(s.backdrop_in_use(), BackdropPref::Glass | BackdropPref::Acrylic);
    let folders: Vec<(String, String)> = s.dialog_folders.iter().map(|(a, d)| (a.clone(), d.clone())).collect();
    // Without the DLL no "Turn on" can do anything (`set_dialogs` returns): the rows say why, with no button, instead of a line whose
    // button does nothing (review of M14).
    let no_dll = t!("rustyfiles_dialog.dll bulunamadı: rustyfiles'ı kurulum betiğiyle kurun.");
    out.push(need_expander(
        "dialogs",
        p,
        L::FolderOpen,
        dialogs_title,
        Some(dialogs_desc.as_str()),
        dialogs_switch,
        dialogs_on,
        turn_on_to_use(dialogs_title),
        t!("Şimdi aç"),
        move |window, _| {
            set_dialogs(true);
            window.refresh();
        },
        move || {
            let glass = sub(
                &pp,
                t!("Aç / Kaydet penceresinde de HyperGlass"),
                Some(t!("Kapalıyken pencere mattır: arkasındaki program görünmez, yazılar okunaklı kalır. Açıkken ana pencerenin malzemesi kullanılır.")),
                switch("picker-glass", &pp, see_through, move |_, cx| settings::update(cx, |s| s.picker_see_through = !see_through)),
            );
            let mut kids = vec![
                if glass_window { Kid::of(glass) } else { Kid::free(inert_with_line(&pp, 56., t!("Yalnızca pencerenin arka plan malzemesi HyperGlass ya da Akrilik iken işe yarar."), glass)) },
                // (issue 473: a dialog kept its sidebar open only after its edge had been dragged wide, which nobody would guess)
                Kid::of(sub(
                    &pp,
                    t!("Aç / Kaydet penceresinde kenar çubuğu açık"),
                    Some(t!("Kapalıyken kenar çubuğu bir simge şerididir, üstüne gelince açılır. Pencerede kenarını sürükleyerek de değişir.")),
                    switch("picker-sidebar", &pp, !rail, move |_, cx| settings::update(cx, |s| s.picker_sidebar_rail = !rail)),
                )),
                // issue 1022: the dialog used to open on the primary monitor even when the app was on a secondary one
                Kid::of(sub(
                    &pp,
                    t!("Aç / Kaydet penceresi nerede açılsın"),
                    // (issue 5924: left where it was, it can be on another monitor than the program)
                    Some(if placement == DialogPlacement::Last {
                        t!("Pencere en son bırakıldığı ekranda ve yerde açılır; o ekran yoksa programın olduğu ekranın ortasında.")
                    } else {
                        t!("Diğer programların Aç / Kaydet penceresi programın olduğu ekranda açılır; konumu buradan seçilir.")
                    }),
                    dropdown(
                        "dialog-placement",
                        &pp,
                        placement,
                        vec![
                            (DialogPlacement::Center, t!("Ekranın ortası").into()),
                            (DialogPlacement::TopLeft, t!("Sol üst köşe").into()),
                            (DialogPlacement::Last, t!("En son bırakıldığı yer").into()),
                        ],
                        |s, v| s.dialog_placement = v,
                    ),
                )),
                // issue 5544: open directly in the active rustyfiles folder (below per-app pins)
                Kid::of(sub(
                    &pp,
                    t!("Aç / Kaydet penceresi açık rustyfiles klasöründe başlasın"),
                    Some(t!("Açıkken pencere, son etkin rustyfiles sekmesinin klasöründe açılır; program için sabitlenmiş bir klasör varsa o öne geçer. Kaydet pencerelerindeki dosya adı korunur.")),
                    switch("dialog-auto-jump", &pp, auto_jump, move |_, cx| settings::update(cx, |s| s.dialog_auto_jump = !auto_jump)),
                )),
                // issue 7446: some want the dialog with the one tab it starts in
                Kid::of(sub(
                    &pp,
                    t!("Açık rustyfiles klasörleri Aç / Kaydet penceresine sekme olarak gelsin"),
                    Some(t!("Kapalıyken pencerede yalnızca başladığı sekme olur.")),
                    switch("dialog-open-tabs", &pp, open_tabs, move |_, cx| settings::update(cx, |s| s.dialog_open_tabs = !open_tabs)),
                )),
            ];
            // the folders some apps' Open / Save windows always start in (set with the pin button of the dialog)
            for (i, (app, dir)) in folders.into_iter().enumerate() {
                let key = app.clone();
                kids.push(Kid::of(sub(
                    &pp,
                    app.trim_end_matches(".exe"),
                    Some(&format!("{} {dir}", t!("Aç / Kaydet penceresi hep bu klasörde açılır:"))),
                    button(("dlg-folder", i), &pp, t!("Kaldır"), move |_, cx| {
                        let key = key.clone();
                        crate::settings::update(cx, move |s| {
                            s.dialog_folders.remove(&key);
                        });
                    }),
                )));
            }
            if !has_dll {
                // (all free, so `need_expander` adds no line of its own: the one line is the reason)
                let line = div().pl(px(56.)).pr_4().py_2().child(typography::CAPTION.apply(div()).whitespace_normal().text_color(pp.text_secondary).child(no_dll)).into_any_element();
                kids = std::iter::once(Kid::free(line)).chain(kids.into_iter().map(|k| Kid::free(inert_row(k.row)))).collect();
            }
            kids
        },
        cx,
    ));
    // The windows that stay Windows' own. Not under the switch above: it needs nothing of rustyfiles' dialog
    #[cfg(windows)]
    {
        let (keys, at_start, follow) = (crate::keymap_editor::pretty(&crate::dialog_jump::keys(s)), s.dialog_windows_jump_at_start, s.dialog_windows_follow);
        let how_open = ui(cx).open.contains("dialog-windows-how");
        out.push(toggle_expander(
            "dialog-windows-jump",
            p,
            L::FolderInput,
            t!("Windows'un Aç / Kaydet pencerelerinde de açık klasöre git"),
            Some(
                t!("rustyfiles penceresini kullanmayan programlarda da: Windows'un Aç ya da Kaydet penceresindeyken {keys} pencereyi rustyfiles'ta açık olan klasöre götürür. Dosya adı kalır. Klasörleri gizlenmiş Kaydet pencerelerinde, adres çubuğu olmayan eski pencerelerde ve yönetici olarak çalışan programlarda işe yaramaz.")
                    .replace("{keys}", &keys)
                    .as_str(),
            ),
            s.dialog_windows_jump,
            |s, v| s.dialog_windows_jump = v,
            move || {
                vec![
                    Kid::of(sub(
                        &pp,
                        t!("Pencere açılınca kendiliğinden gitsin"),
                        Some(t!("Pencere önce programın klasörünü gösterir, bir saniye içinde sizinkine geçer. Hemen Enter tuşuna basarsanız dosya ikisinden birine gidebilir: kaydetmeden önce klasöre bakın. Klasör seçme pencereleri olduğu yerde kalır. Pencere kendiliğinden gitmediyse {keys} götürür.").replace("{keys}", &keys).as_str()),
                        switch("dialog-windows-at-start", &pp, at_start, move |_, cx| settings::update(cx, |s| s.dialog_windows_jump_at_start = !at_start)),
                    )),
                    Kid::of(sub(
                        &pp,
                        t!("rustyfiles'ta gittiğim klasörü izlesin"),
                        Some(t!("Aç ya da Kaydet penceresi açıkken rustyfiles'ta öbür bölmeye tıklarsanız, sekme değiştirirseniz ya da başka bir klasöre giderseniz, son kullandığınız pencere de oraya geçer; arkada dursa bile. Yazdığınız dosya adı kalır.")),
                        switch("dialog-windows-follow", &pp, follow, move |_, cx| settings::update(cx, |s| s.dialog_windows_follow = !follow)),
                    )),
                    Kid::free(how_it_works(
                        &pp,
                        "dialog-windows-how",
                        how_open,
                        vec![
                            t!("rustyfiles'ta, ihtiyacınız olan klasörü açın.").into(),
                            t!("Başka bir programda, örneğin Not Defteri'nde, Dosya › Aç ya da Farklı kaydet'i seçin.").into(),
                            if at_start { t!("Pencere bir saniye içinde kendiliğinden o klasöre geçer: dosyayı seçin ya da kaydedin.").into() } else { t!("Pencerede {keys} tuşlarına basın: o klasöre gider.").replace("{keys}", &keys).into() },
                            if follow { t!("rustyfiles'ta öbür bölmeye tıklayın ya da başka bir klasöre gidin: pencere de oraya geçer.").into() } else { t!("rustyfiles'ta başka bir klasör açtıysanız {keys} pencereyi oraya götürür.").replace("{keys}", &keys).into() },
                        ],
                    )),
                ]
            },
            cx,
        ));
    }
    // the apps whose Open / Save windows stay Windows' own (added with the dialog's own button, issue 371), in a card of their own
    // that opens: one card per program made the page long (the reporter: "a sub-section ... to keep the menu clean"). A program can
    // be added here too: one whose dialog fails to come up can't be added from the dialog (issue 371: FreeCAD). A list, so not a
    // child of the switch's expander (one level only, design 1.0): a card of its own that waits for the switch (D1980, I2809).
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
        // The built-ins (issue 3325): programs whose picker read Windows' dialog by default because the wrapper failed inside
        // them. Each carries a switch: off, the program gets the rustyfiles picker again (the mirror in picker.rs drops it from
        // the file the DLL reads). The list starts empty, so every built-in starts on.
        let off = s.dialog_windows_off.clone();
        let built_ins: Vec<String> = rustyfiles_dialog::proto::BUILT_IN_WINDOWS_APPS.iter().map(|a| a.to_lowercase()).collect();
        let built_in_rows: Vec<AnyElement> = built_ins
            .iter()
            .enumerate()
            .map(|(i, app)| {
                let key = app.clone();
                let on = !off.iter().any(|o| o.eq_ignore_ascii_case(app));
                sub(
                    &pp,
                    app.trim_end_matches(".exe"),
                    Some(t!("Bu programda Windows'un Aç / Kaydet penceresi açılır.")),
                    switch(("dlg-built-in", i), &pp, on, move |_, cx| {
                        let key = key.clone();
                        crate::settings::update(cx, move |s| {
                            if s.dialog_windows_off.iter().any(|o| o.eq_ignore_ascii_case(&key)) {
                                s.dialog_windows_off.retain(|o| !o.eq_ignore_ascii_case(&key));
                            } else {
                                s.dialog_windows_off.push(key);
                                s.dialog_windows_off.sort();
                            }
                        });
                    }),
                )
            })
            .collect();
        let list = expander(
            "dlg-windows-apps",
            p,
            L::AppWindow,
            t!("Windows'un Aç / Kaydet penceresini alan programlar"),
            None,
            Some(add),
            move || {
                let mut rows = built_in_rows;
                rows.extend(apps.iter()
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
                    .collect::<Vec<AnyElement>>());
                rows
            },
            cx,
        );
        out.push(if has_dll {
            needs_on(p, "dlg-windows-needs", dialogs_on, dialogs_title, list, move |window, _| {
                set_dialogs(true);
                window.refresh();
            })
        } else {
            inert_with_line(p, 50., no_dll, list)
        });
    }
    // issue 690: for the user's own scripts and launchers, read-only, off by default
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
    // the speed test is a part of Diagnostics (design 4.13), but M21 moved only its address here and the page lost it: it was
    // reachable from nowhere and the search found nothing for "speed test" (the owner, 2026-12-25)
    note_setting(t!("Bu bilgisayarda hız testi"), Some(t!("rustyfiles'ın hızını bu bilgisayarda ölçme")));
    out.push(section(p, t!("Bu bilgisayarda hız testi")));
    out.extend(crate::bench_view::page(p, cx));
    // the thumbnail cache's limit and a clear button (thumb_cache.rs): a Performance setting (design 1.11), where its page reset
    // already was, not Diagnostics', which reset nothing
    part_at(out.len(), Sub::Performance);
    out.push(section(p, t!("Küçük resim önbelleği")));
    out.extend(crate::thumb_cache::cards(p, s, cx));
    out
}

/// System › Privacy at a glance (design 1.11, M21): everything that reads or sends data, each a row that opens its own page with
/// the setting marked, and its state. WHY: these were on six pages, and nothing said in one place that rustyfiles sends no
/// telemetry. Links only: each setting's one home stays where it is.
fn privacy(p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    let on = |b: bool| if b { t!("Açık") } else { t!("Kapalı") };
    // (this process's copy, which every switch of it updates: `LookSettings::load` reads the file, and may write it, and this runs
    // on the interface thread at every draw of a System page and every search)
    let wide = crate::look::config::get(cx).look_system_wide;
    // (the page, the title its row is marked by, if it has one there, the title shown, and the state or what it does)
    let rows: Vec<(Sub, Option<&'static str>, &'static str, String)> = vec![
        if rf_win::portable::is_scoop() {
            (Sub::Updates, None, t!("Güncellemeler"), t!("Güncellemeleri Scoop yönetir").to_string())
        } else {
            (Sub::Updates, Some("Güncellemeleri kendiliğinden denetle ve indir"), t!("Güncellemeleri kendiliğinden denetle ve indir"), format!("{} · GitHub", on(s.auto_update)))
        },
        (Sub::Addons, None, t!("Eklenti listesi"), t!("Bir eklenti kuruluyken 6 saatte bir, eklenti mağazası açılınca da okunur").to_string()),
        // (addons_page::load_stats: the stars and downloads of each add-on's repository, asked of api.github.com when kept ones are
        // older than 12 hours)
        (Sub::Addons, None, t!("Eklentilerin yıldız ve indirme sayıları"), t!("Eklenti mağazası açılınca GitHub'dan okunur, en çok 12 saatte bir").to_string()),
        (Sub::DockLeft, None, t!("Hava durumu"), t!("Yalnızca Dock'ta bir şehir ya da konum seçiliyken Open-Meteo'dan alınır").to_string()),
        // (who sees this PC is the Ferry choice, not its switch: with "No one" or trusted devices only, the network at large does not)
        (Sub::Ferry, Some("Bu bilgisayarı kimler görebilir"), "Ferry", if s.ferry_enabled {
            let who = match s.ferry_visibility {
                crate::settings::FerryVisibility::Off => t!("Hiç kimse"),
                crate::settings::FerryVisibility::Trusted => t!("Yalnız güvenilir cihazlar"),
                crate::settings::FerryVisibility::Everyone => t!("Herkes (10 dakika)"),
            };
            format!("{} · {}: {}", on(true), t!("Bu bilgisayarı kimler görebilir"), who)
        } else {
            on(false).to_string()
        }),
        (Sub::HyperSearch, Some("Chrome ve Edge yer imlerini de ara"), t!("Chrome ve Edge yer imlerini de ara"), format!("{} · {}", on(s.quick_search_bookmarks), t!("Yer imleri bu bilgisayarda okunur, hiçbir yere gönderilmez"))),
        (Sub::Developer, Some("Betikler açık klasörleri okuyabilsin"), t!("Betikler açık klasörleri okuyabilsin"), on(s.state_api).to_string()),
        (Sub::LookWindow, Some("Explorer ve masaüstünde de Boşluk ile önizle"), t!("Explorer ve masaüstünde de Boşluk ile önizle"), format!("{} · {}", on(wide), t!("Açıkken bir klavye kancası Boşluk tuşunu her yerde dinler"))),
    ];
    let mut out = vec![
        typography::BODY
            .apply(div())
            .px_1()
            .pb_2()
            .whitespace_normal()
            .text_color(p.text_secondary)
            .child(t!("rustyfiles telemetri ve çökme raporu göndermez. Bilgisayarın dışına bir şey gönderen ya da bir şey okuyan her ayar burada; birine tıklayınca kendi sayfası açılır."))
            .into_any_element(),
    ];
    // (a page this system leaves out would open empty: the Dock's on Linux)
    for (i, (to, mark, title, state)) in rows.into_iter().filter(|r| nav::on_this_system(r.0)).enumerate() {
        out.push(
            rf_ui::a11y::list_item(shell(p).id(("privacy-row", i)), title, false)
                .cursor_pointer()
                .hover(|d| d.bg(p.pressed))
                .on_click(move |_, window, cx| {
                    open_place(Place::sub(to), cx);
                    if let Some(m) = mark {
                        mark_found(crate::i18n::t(m).to_string(), window, cx);
                    }
                    window.refresh();
                })
                // (drawn as the related links are, not as a card: a card is noted by the search, which finds each setting at its
                // home only)
                .child(
                    h_flex()
                        .min_h(px(56.))
                        .px_4()
                        .py_2()
                        .gap_4()
                        .items_center()
                        .child(Icon::new(nav::info(to).icon).size(icon::MD).text_color(p.text_secondary))
                        .child(words_and_place(
                            p,
                            v_flex()
                                .child(div().text_sm().whitespace_normal().child(title))
                                .child(typography::CAPTION.apply(div()).whitespace_normal().text_color(p.text_secondary).child(state)),
                            to,
                        ))
                        .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)),
                )
                .into_any_element(),
        );
    }
    out
}

pub(crate) fn open_url(url: &'static str) {
    std::thread::spawn(move || {
        let _ = rf_win::shell::open(std::path::Path::new(url));
    });
}

/// The update channel's list: on Updates, and mirrored on the Overview's tile (design 4.10), so both write it the same way.
pub(crate) fn update_channel_control(p: &Palette, s: &Settings) -> AnyElement {
    dropdown("update-channel", p, s.beta_updates, update_channels(), |s, v| s.beta_updates = v)
}

/// The update channels as the list names them.
pub(crate) fn update_channels() -> Vec<(crate::settings::UpdateChannel, String)> {
    vec![
        (crate::settings::UpdateChannel::Stable, t!("Kararlı (Stable)").into()),
        (crate::settings::UpdateChannel::Canary, "Canary".into()),
        (crate::settings::UpdateChannel::Nightly, "Nightly".into()),
    ]
}

/// Update status and the button that fits it (Settings → About).
fn update_card(p: &Palette, s: &Settings) -> AnyElement {
    use crate::installer::State;
    if rf_win::portable::is_scoop() {
        const COMMAND: &str = "scoop update rustyfiles";
        return card(
            p,
            L::Download,
            t!("Güncellemeleri Scoop yönetir"),
            Some(COMMAND),
            button("copy-scoop-update", p, t!("Kopyala"), |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(COMMAND.to_string()))),
        );
    }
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
    let mut v = vec![
        about_wordmark(p),
        card(
            p,
            L::FolderOpen,
            "rustyfiles",
            Some(&version),
            button("copy-ver", p, t!("Kopyala"), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(format!("rustyfiles {ver}")))),
        ),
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
    // System › Updates (design 1.11, M21): the update card, the switches for our own updates and the skipped version. WHY: people
    // looked for the update channel under General and Advanced; About was the one place they did not look
    part_at(v.len(), Sub::Updates);
    v.push(update_card(p, &s));
    // the Store edition is updated by the Store: the switches for our own updates have nothing to switch there
    // (nor on Linux, where nothing looks for a new version yet and the card above points to the releases page: issue 9040)
    // (nor for a copy that Scoop installed: Scoop updates it, discussion 7662)
    let own_updates: Vec<AnyElement> = if rf_win::package::is_packaged() || cfg!(target_os = "linux") || rf_win::portable::is_scoop() {
        Vec::new()
    } else {
        vec![
        card(
            p,
            L::Download,
            t!("Güncellemeleri kendiliğinden denetle ve indir"),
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
                t!("Kararlı yalnızca yayınlanan sürümleri alır, Canary betaları da, Nightly günlük yapıları da (bozulabilirler). Kararlı'ya dönünce, bir sonraki kararlı sürüm çıkana kadar şimdiki kanalın güncellemeleri gelmeye devam eder.")
            }),
            update_channel_control(p, &s),
        ),
        ]
    };
    v.extend(own_updates);
    if !rf_win::portable::is_scoop() {
        v.push(skipped_update_card(p, &s));
    }
    // The "What's new" tab after an update: its switch (on by default), and a row that opens the page of this version again when it has one
    v.push(card(
        p,
        L::Sparkles,
        t!("Güncellemeden sonra yenilikleri göster"),
        Some(t!("Güncellemeden sonra açılan ilk pencerede, yeni sürümün getirdiklerini anlatan bir sekme bir kez açılır.")),
        sw("whats-new", p, s.show_whats_new, |s, v| s.show_whats_new = v),
    ));
    // About and help › Help and tips (design 1.12): what's new in this version and the folder of the log and the settings, after
    // Quick setup and the tips
    part_at(v.len(), Sub::GeneralStartup);
    if crate::whats_new::has_page_for_running_version() {
        // (deferred: this click runs inside the window's update, which the workspace's own window update cannot nest in)
        v.push(link_row(p, "whats-new-open", L::Sparkles, t!("Yenilikler"), Some(t!("Bu sürümde neler yeni, bir sekmede.")), |_, cx| {
            cx.defer(|cx| {
                crate::workspace::show_whats_new(cx);
            });
        }));
    }
    // in rustyfiles itself: it is a file manager, and the folder opened in File Explorer even with rustyfiles as the default
    // one (issue 1163)
    v.push(link_row(p, "open-log", L::FolderOpen, t!("Kayıt ve ayar klasörünü aç"), settings::app_dir().map(|d| d.display().to_string()).as_deref(), |_, cx| {
        if let Some(d) = settings::app_dir() {
            crate::open_main_window_in_front(Some(rf_core::history::Location::Path(d)), cx);
        }
    }));
    v
}

/// The skipped version (design 1.11): the update toast's "Skip" writes it, and nothing showed it or took it back. The row is
/// always there, so the search finds it whatever the value; with nothing skipped it says so and has nothing to click.
fn skipped_update_card(p: &Palette, s: &Settings) -> AnyElement {
    let control = match &s.dismissed_update {
        Some(_) => button("skipped-update-undo", p, t!("Geri al"), |_, cx| settings::update(cx, |s| s.dismissed_update = None)),
        None => div().into_any_element(),
    };
    let desc = match &s.dismissed_update {
        Some(v) => t!("{v} sürümünü atladınız: bu sürüm için güncelleme bildirimi gösterilmez.").replace("{v}", v),
        None => t!("Atlanan bir sürüm yok.").to_string(),
    };
    card(p, L::SkipForward, t!("Atlanan sürüm"), Some(desc.as_str()), control)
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
    DocxTemplate,
}

/// HyperGlass was chosen on a PC whose graphics card cannot draw it (`crate::glass::chosen`).
#[cfg(not(target_os = "linux"))]
pub(crate) fn tell_no_card(cx: &mut App) {
    let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
    let message = t!("HyperGlass, DirectX 11 destekleyen bir ekran kartı ister; bu bilgisayarda öyle bir kart bulunamadı. Yerine düz bir görünüm ya da Akrilik kullanılır. Kartınız DirectX 11 destekliyorsa sürücüsünü güncelleyip HyperGlass'ı yeniden seçin.");
    notice_on(w, t!("HyperGlass bu bilgisayarda çizilemiyor"), message.to_string(), cx);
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
    let images = [(t!("Resimler"), crate::background_picture::FILTER)];
    #[cfg(not(target_os = "linux"))]
    let exe = [(t!("Programlar"), "*.exe;*.cmd;*.bat")];
    #[cfg(target_os = "linux")]
    let exe = [(t!("Tüm dosyalar"), "*")];
    let toml = [(t!("Ayar dosyası"), "*.toml")];
    // (an import takes both kinds; an export offers the one with the themes when there are themes: issue 4434)
    let import = [(t!("Ayar dosyası"), "*.toml;*.zip")];
    let with_themes = [(t!("Ayarlar ve temalar"), "*.zip"), (t!("Yalnızca ayarlar"), "*.toml")];
    let docx = [(t!("DOCX şablonu"), "*.docx")];
    let (images, exe, toml, import, with_themes, docx) = (
        images.map(|(a, b)| (a.to_string(), b.to_string())),
        exe.map(|(a, b)| (a.to_string(), b.to_string())),
        toml.map(|(a, b)| (a.to_string(), b.to_string())),
        import.map(|(a, b)| (a.to_string(), b.to_string())),
        with_themes.map(|(a, b)| (a.to_string(), b.to_string())),
        docx.map(|(a, b)| (a.to_string(), b.to_string())),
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
        PickTarget::DocxTemplate => 8,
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
            8 => pick(owner, &title, Pick::File { filters: &f(&docx) }),
            2 if crate::themes::list().is_empty() => pick(owner, &title, Pick::Save { filters: &f(&toml), default_name: "rustyfiles-ayarlar.toml" }),
            2 => pick(owner, &title, Pick::Save { filters: &f(&with_themes), default_name: "rustyfiles-ayarlar.zip" }),
            _ => pick(owner, &title, Pick::File { filters: &f(&import) }),
        };
        let _ = tx.send(r);
    });
    cx.spawn(async move |cx| {
        let Ok(Some(path)) = rx.await else { return };
        // (the file to import is read off the interface thread: the one with the themes can be large)
        let read = if kind == 3 {
            let path = path.clone();
            Some(cx.background_spawn(async move { crate::settings_bundle::read(&path, crate::themes::dir().as_deref()) }).await)
        } else {
            None
        };
        // (a JPEG XL picture needs Windows' codec: without it the picture there was stays and the reason is said, issue 6868)
        if kind == 0 {
            let chosen = path.clone();
            if let Err(e) = cx.background_spawn(async move { crate::background_picture::check(&chosen) }).await {
                let _ = cx.update(|cx| notice_on(origin, t!("Arka plan resmi"), crate::background_picture::why(e).into(), cx));
                return;
            }
        }
        let _ = cx.update(|cx| match kind {
            0 => {
                crate::background_picture::forget(&path, cx);
                settings::update(cx, |s| s.background_image = Some(path))
            }
            1 => settings::update(cx, |s| s.ide_path = path.display().to_string()),
            4 => settings::update(cx, |s| s.choose_terminal(path.display().to_string())),
            5 => settings::update(cx, |s| s.text_editor_path = path.display().to_string()),
            8 => settings::update(cx, |s| s.docx_template = path.display().to_string()),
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
                let done = cx.background_spawn(async move {
                    let table = toml::Table::try_from(&s).unwrap_or_default();
                    let text = crate::settings_transfer::export_text(&table, dialogs, &crate::settings_transfer::profile())?;
                    match crate::themes::dir().filter(|_| crate::settings_bundle::is_bundle(&path)) {
                        Some(root) => crate::settings_bundle::write(&path, &text, &root, &crate::themes::read_list(&root)?),
                        None => Ok(std::fs::write(&path, text).map(|_| Vec::new())?),
                    }
                });
                // (a backup that was not made, or not whole, says so)
                cx.spawn(async move |cx| {
                    let done = done.await;
                    cx.update(|cx| match done {
                        Ok(left) if left.is_empty() => {}
                        Ok(left) => notice_on(origin, t!("Ayarları dışa aktar"), format!("{}\n\n• {}", t!("Ayarlar dışa aktarıldı. Bir temanın kullanamadığı şu dosyalar dışarıda kaldı:"), short_list(&left)), cx),
                        Err(e) => {
                            log::warn!("export settings: {e:#}");
                            notice_on(origin, t!("Ayarları dışa aktar"), format!("{}: {e}", t!("Ayarlar dışa aktarılamadı")), cx);
                        }
                    });
                })
                .detach();
            }
            _ => {
                // Every exit here says what happened (issue 2635): a file that cannot be read or parsed used to end the import
                // with no prompt and no message and that looked exactly like a click that did nothing.
                let Some(read) = read else { return };
                let (read, themes) = match read {
                    Ok(file) => (file.settings, file.new_themes),
                    Err(e) => {
                        log::warn!("import settings: {} could not be read: {e:#}", path.display());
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
                if programs.is_empty() && !dialogs_on && themes.is_empty() {
                    if !crate::settings_transfer::apply_import(text, dialogs, true, cx) {
                        notice_on(origin, t!("Ayarları içe aktar"), t!("Ayarlar alınamadı. Ayrıntı günlükte.").into(), cx);
                    }
                    return;
                }
                // (the theme the file picks is not named a second time when it is one of those the file brings)
                let brought = imported.get("theme_folder").and_then(|v| v.as_str()).is_some_and(|n| themes.iter().any(|t| t == n));
                let mut what: Vec<String> = programs.iter().filter(|k| !brought || **k != "theme_folder").map(|k| program_key_name(k).to_string()).collect();
                // (Ferry's three switches are one line)
                what.dedup();
                if dialogs_on {
                    what.push(t!("rustyfiles'ın Aç / Kaydet pencereleri").to_string());
                }
                if !themes.is_empty() {
                    what.push(format!("{}: {}", t!("Yeni temalar"), short_list(&themes).replace("\n• ", ", ")));
                }
                // (a file that only brings themes changes no program, and does not say so)
                let lead = if !themes.is_empty() && what.len() == 1 {
                    t!("Bu dosyada temalar da var. Yalnızca dosyaya güveniyorsan al:")
                } else {
                    t!("Bu dosya rustyfiles'ın çalıştıracağı programları da değiştiriyor. Yalnızca dosyaya güveniyorsan al:")
                };
                let message = format!("{lead}\n\n• {}", what.join("\n• "));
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
                    // (before the settings that name one of them)
                    let failed = if take && !themes.is_empty() {
                        let themes = themes.clone();
                        cx.background_spawn(async move { crate::themes::dir().map(|d| crate::settings_bundle::install_themes(&path, &d, &themes)).unwrap_or(themes) }).await
                    } else {
                        Vec::new()
                    };
                    cx.update(|cx| {
                        if !crate::settings_transfer::apply_import(text, dialogs, take, cx) {
                            notice_on(origin, t!("Ayarları içe aktar"), t!("Ayarlar alınamadı. Ayrıntı günlükte.").into(), cx);
                            return;
                        }
                        // the settings may have named this theme before its folder was here: it is read again
                        let theme = cx.global::<Settings>().theme_folder.clone();
                        if take && themes.contains(&theme) {
                            crate::themes::set("");
                            crate::themes::set(&theme);
                            crate::settings::SettingsExt::apply_text_size(cx.global::<Settings>());
                            settings::apply_window_theme(cx);
                        }
                        if !failed.is_empty() {
                            notice_on(origin, t!("Ayarları içe aktar"), format!("{}\n\n• {}", t!("Ayarlar alındı. Şu temalar alınamadı, ayrıntı günlükte:"), short_list(&failed)), cx);
                        }
                    });
                })
                .detach();
            }
        });
    })
    .detach();
}

/// The first names of a list that may be long, one on each line of a message.
fn short_list(names: &[String]) -> String {
    const SHOWN: usize = 8;
    let mut s = names.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join("\n• ");
    if names.len() > SHOWN {
        s.push_str(&format!("\n• … (+{})", names.len() - SHOWN));
    }
    s
}

/// What the import question calls a key of [`crate::settings_transfer::PROGRAM_KEYS`].
fn program_key_name(key: &str) -> &'static str {
    match key {
        "git_path" => t!("Git programı"),
        "ide_path" => t!("Kod düzenleyici"),
        "terminal_path" | "terminal_profile" => t!("Terminal"),
        "terminal_arguments" => if cfg!(target_os = "linux") { t!("Terminal komutu") } else { t!("Windows Terminal bağımsız değişkenleri") },
        "quicklook_path" => t!("QuickLook program yolu"),
        "text_editor_path" => t!("Metin düzenleyici"),
        "docx_template" => t!("DOCX şablonu"),
        "open_rules" => t!("Dosya türlerinin açıldığı programlar"),
        "toolbar_commands" => t!("Özel komutlar"),
        "app_icon" => t!("rustyfiles'ın kendi simgesi"),
        "background_image" => t!("Arka plan resmi"),
        "dock_start_icon" => t!("Başlat düğmesi simgesi"),
        "ferry_enabled" | "ferry_visibility" | "ferry_auto_accept_trusted" => t!("Ferry"),
        "dock_task_manager_program" => t!("Dock'ta Görev Yöneticisi"),
        "state_api" => t!("Betikler açık klasörleri okuyabilsin"),
        k if crate::settings_transfer::FOLDER_KEYS.contains(&k) => t!("Başka bir bilgisayardaki klasörler"),
        "beta_updates" => t!("Güncelleme kanalı"),
        _ => t!("Kurulu tema"),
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

#[cfg(target_os = "linux")]
fn name_index_status() -> String {
    t!("Genel aramalar varsa KDE Baloo dizinini kullanır. Klasör içi aramalar dizine bağlı değildir.").to_string()
}

#[cfg(not(target_os = "linux"))]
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

/// The folder names the index leaves out by itself, one switch each: on is left out (issue 1230). None on Linux.
fn index_names(p: &Palette, s: &Settings) -> Option<AnyElement> {
    let names = rf_win::nameindex::optional_excluded_names();
    if names.is_empty() {
        return None;
    }
    let mut rows = v_flex().py_1().child(div().pl(px(56.)).pr_4().py_1().text_xs().text_color(p.text_secondary).child(t!(
        "Bu adlardaki klasörler her sürücüde dizinin dışında kalır. Birini kapatırsanız içindekiler de aramada bulunur; dizin büyür ve yeniden hazırlanır."
    )));
    for &name in names {
        let left_out = !s.index_let_in.iter().any(|n| n.eq_ignore_ascii_case(name));
        rows = rows.child(
            h_flex()
                .min_h(px(40.))
                .pl(px(56.))
                .pr_4()
                .gap_3()
                .items_center()
                .child(Icon::new(L::FolderX).size(icon::SM).text_color(p.text_secondary))
                .child(div().flex_1().min_w_0().text_sm().child(if name == "appdata" { "AppData" } else { name }))
                .child(switch(ElementId::Name(SharedString::from(format!("idx-name-{name}"))), p, left_out, move |_, cx| {
                    settings::update(cx, |s| {
                        if left_out {
                            s.index_let_in.push(name.to_string());
                        } else {
                            s.index_let_in.retain(|n| !n.eq_ignore_ascii_case(name));
                        }
                    });
                })),
        );
    }
    Some(rows.into_any_element())
}

/// The folders left out of the search index: the user's (removable) and the built-in ones.
fn index_exclusions(p: &Palette, s: &Settings) -> AnyElement {
    let defaults = rf_win::nameindex::default_excluded_names().join(", ");
    let desc = format!(
        "{} {defaults}, Windows. {}",
        t!("Her zaman:"),
        t!("Bu klasörlerin içinde arama diskte yapılır. Bir klasörü sağ tıklayıp \"Aramada dizine alma\" ile de ekleyebilirsiniz.")
    );
    folder_list(
        p,
        ("idx-excl-rm", "idx-excl-add"),
        t!("Dizine alınmayan klasörler"),
        desc,
        t!("Dizine alınmayacak klasör"),
        &s.index_excluded,
        |s| &mut s.index_excluded,
        index_names(p, s),
    )
}

/// A list of folders, each removable, under a title with "Add folder…": the index's exclusions and the folder history's
/// (issue 5722). `more` stands under the list.
fn folder_list(
    p: &Palette,
    (rm_id, add_id): (&'static str, &'static str),
    title: &'static str,
    desc: String,
    pick_title: &'static str,
    dirs: &[String],
    of: fn(&mut Settings) -> &mut Vec<String>,
    more: Option<AnyElement>,
) -> AnyElement {
    let mut list = v_flex().py_1();
    for (i, dir) in dirs.iter().enumerate() {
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
                    rf_ui::a11y::button(div().id((rm_id, i)), t!("Kaldır"))
                        .p_1()
                        .rounded(theme::RADIUS_SM)
                        .hover(|st| st.bg(p.pressed))
                        .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                        .on_click(move |_, _, cx| {
                            let d = d.clone();
                            settings::update(cx, |s| of(s).retain(|e| *e != d));
                        }),
                ),
        );
    }
    shell(p)
        .child(
            // (laid out as every other card: it had no picture, and its words stood in by the room of one)
            h_flex()
                .min_h(px(64.))
                .px(space::LG)
                .py(space::MD)
                .gap(space::LG)
                .items_center()
                .child(Icon::new(L::FolderX).size(icon::LG).text_color(p.text))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().child(title))
                        .child(div().text_xs().text_color(p.text_secondary).child(desc)),
                )
                .child(button(add_id, p, t!("Klasör ekle…"), move |_, cx| {
                    // The dialog runs on the shell thread, never inside this click: its modal loop pumped the window's messages
                    // while the click still held the app, and the next one crashed it (issue 188: "click the Add Folders... Button
                    // ... crashes the App").
                    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
                    let title = pick_title.to_string();
                    rf_win::sta::run(move |owner| {
                        let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
                    });
                    cx.spawn(async move |cx| {
                        let Ok(Some(dir)) = rx.await else { return };
                        cx.update(|cx| {
                            settings::update(cx, |s| crate::folder_history::leave_out(of(s), &dir));
                        });
                    })
                    .detach();
                })),
        )
        .when(!dirs.is_empty(), |d| d.child(div().h(px(1.)).bg(p.divider)).child(list))
        .when_some(more, |d, more| d.child(div().h(px(1.)).bg(p.divider)).child(more))
        .into_any_element()
}

#[cfg(test)]
mod search_tests {
    use super::{COLLECT, COLLECT_AT, Found, matching};
    use crate::settings_nav::Sub;
    #[cfg(windows)]
    use crate::settings_nav::Cat;
    use crate::settings::Settings;
    use crate::theme::Palette;

    #[test]
    fn settings_are_found_by_every_word_of_the_query() {
        let f = |title: &str, desc: Option<&str>, sub: Sub| Found { title: title.into(), desc: desc.map(str::to_string), sub, expander: None, experimental: false, keys: String::new(), choices: Vec::new() };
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
        for (title, _) in crate::settings_search::WORDS {
            assert!(crate::i18n_en::EN.iter().any(|(tr, _)| tr == title), "no setting is called {title:?} any more");
        }
        let f = |title: &str| Found { title: title.into(), desc: None, sub: Sub::AppearanceTheme, expander: None, experimental: false, keys: String::new(), choices: Vec::new() };
        let all = vec![f("Düz Dock (camsız)"), f("Simge büyütme"), f("Klasör boyutlarını hesapla"), f("Önizleme paneli")];
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles("transparent"), vec!["Düz Dock (camsız)"]);
        assert_eq!(titles("zoom"), vec!["Simge büyütme"]);
        assert_eq!(titles("folder size"), vec!["Klasör boyutlarını hesapla"]);
        assert_eq!(titles("şeffaf"), vec!["Düz Dock (camsız)"]);
    }

    /// Issue 4694: "weather" found the whole "Start, search, weather" page through its blurb, in page order, with the one weather
    /// setting at the bottom. The settings that name the words themselves come first; the page's others still follow.
    #[test]
    fn a_setting_that_names_the_words_comes_before_those_its_page_names() {
        let f = |title: &str| Found { title: title.into(), desc: None, sub: Sub::DockLeft, expander: None, experimental: false, keys: String::new(), choices: Vec::new() };
        let all = vec![f("Başlat düğmesi"), f("Arama kutusu"), f("Hava durumu şehri")];
        let titles = matching(all, "weather").into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles.first().map(String::as_str), Some("Hava durumu şehri"), "{titles:?}");
        assert_eq!(titles.len(), 3, "the page's other settings are still found: {titles:?}");
    }

    /// Issue 3448: a setting is found by the name of the sub-page it lives on, although its own title and description never
    /// spell that name ("HyperMouse" found nothing), and by the page's blurb words too.
    #[test]
    fn settings_are_found_by_the_name_of_their_page() {
        let f = |title: &str, sub: Sub| Found { title: title.into(), desc: None, sub, expander: None, experimental: false, keys: String::new(), choices: Vec::new() };
        let all = vec![f("İmleç hareket bulanıklığı", Sub::HyperMouse), f("Sallayınca imleci büyüt", Sub::HyperMouse), f("Akıcı kaydırma", Sub::Scrolling), f("Klavye kısayolları", Sub::Shortcuts)];
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert_eq!(titles("HyperMouse"), vec!["İmleç hareket bulanıklığı", "Sallayınca imleci büyüt"]);
        assert_eq!(titles("hyper mouse"), vec!["İmleç hareket bulanıklığı", "Sallayınca imleci büyüt"]);
        // the blurb of the page counts: its words find the page's settings
        assert!(titles("sallayınca büyüyen").contains(&"İmleç hareket bulanıklığı".to_string()));
        // "Mouse and touchpad" is the page's English name (M20): a setting on it is found by it and by "fare" in Turkish
        assert_eq!(titles("fare ve dokunmatik yüzey"), vec!["Akıcı kaydırma"]);
        assert!(titles("mouse").contains(&"Akıcı kaydırma".to_string()));
        // a page name does not pull in settings from other pages
        assert!(!titles("HyperMouse").contains(&"Klavye kısayolları".to_string()));
    }

    /// Pull request 1103: "Klasöre taşı" is a new row of the item menu, so its switch is off by default, and the search finds it by
    /// its name (the row is the menu's own label, translated already), and by its English name in another language (issue 381).
    #[test]
    fn the_move_to_a_folder_switch_is_off_by_default_and_found_by_its_name() {
        assert!(!Settings::default().menu.move_to);
        let both: &[&str] = &["klasöre taşı", "move to a folder", "move"];
        for (lang, queries) in [(crate::i18n::Lang::Tr, both), (crate::i18n::Lang::En, &both[1..])] {
            crate::i18n::set(lang);
            let entry = Found { title: crate::t!("Klasöre taşı").into(), desc: None, sub: Sub::ContextMenu, expander: Some("ctx"), experimental: false, keys: String::new(), choices: Vec::new() };
            for &q in queries {
                assert_eq!(matching(vec![entry.clone()], q).len(), 1, "query {q:?} missed in {lang:?}");
            }
        }
        crate::i18n::set(crate::i18n::Lang::Tr);
    }

    /// Issue 6326: a setting that names a key is found by the key its command has now. Its description is kept for the search as it is
    /// written, so its English still finds it in another language after the key was changed.
    #[test]
    fn a_setting_that_names_a_key_is_found_by_the_key_of_now() {
        crate::i18n::set(crate::i18n::Lang::Tr);
        let mut s = Settings::default();
        s.keybindings.record("f9", "DeleteItems");
        let title = "Silinenleri Geri Dönüşüm Kutusu'na taşı";
        COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
        let _ = super::key_card(&Palette::light(), &s, super::L::Trash, title, Some("Kapalıyken Delete de kalıcı olarak siler, Shift+Delete gibi"), gpui::IntoElement::into_any_element(gpui::div()));
        let noted = COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default();
        assert_eq!(noted.len(), 1, "the row is noted once");
        for q in ["F9", "Shift+Del", "permanently"] {
            assert_eq!(matching(noted.clone(), q).len(), 1, "query {q:?} missed");
        }
        assert!(matching(noted, "F8").is_empty());
    }

    #[test]
    fn sidebar_rail_setting_is_searchable_by_rail_and_sidebar() {
        for lang in [crate::i18n::Lang::Tr, crate::i18n::Lang::En] {
            crate::i18n::set(lang);
            let entry = Found {
                title: crate::t!("Dar kenar çubuğu (yalnızca simgeler)").into(),
                desc: Some(crate::t!("Açıkken kenar çubuğu dar bir simge şeridine dönüşür ve üstüne gelince açılır. Kenarını sürükleyerek de değiştirebilirsiniz.").into()),
                sub: Sub::AppearanceSidebar,
                expander: None,
                experimental: false,
                keys: String::new(),
                choices: Vec::new(),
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
        // (all of them, although the filter box over the list holds a text that matches none: issue 5004)
        let mut filter = super::ShortcutFilter { query: "no such command".into(), ..Default::default() };
        let entries = crate::command_palette::shortcut_entries();
        let count = entries.len();
        let _ = super::shortcut_grid(&Palette::light(), entries, None, &|_: &str| None, Some("GoBack"), &mut filter);
        let all = COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default();
        let titles = |q: &str| matching(all.clone(), q).into_iter().map(|f| f.title).collect::<Vec<_>>();
        assert!(titles("kopyala").iter().any(|t| t == "Kopyala"), "a command by its name: {:?}", titles("kopyala"));
        assert!(titles("ctrl+c").iter().any(|t| t == "Kopyala"), "a command by its keys: {:?}", titles("ctrl+c"));
        assert!(titles("ctrl+insert").iter().any(|t| t == "Kopyala"));
        assert_eq!(titles("backspace"), ["Geri"], "the command Backspace runs (issue 6322)");
        assert!(all.iter().all(|f| f.sub == Sub::Shortcuts), "every row is on the keyboard page");
        assert_eq!(all.len(), count);
    }

    /// Issue 5004: the filter box over the shortcut list finds a command by its name, in the language shown and in English, and by
    /// the keys it has now.
    #[test]
    fn the_shortcut_filter_finds_a_command_by_its_name_and_its_keys() {
        let m = |query: &str, name: &str, keys: &str| super::shortcut_matches(query, name, crate::i18n::english_of(name).unwrap_or(""), keys);
        crate::dock_page::while_turkish(|| {
            assert!(m("", "Yapıştır", "Ctrl+V"), "an empty box shows everything");
            assert!(m("yapış", "Yapıştır", "Ctrl+V"));
            assert!(m("YAPIŞTIR", "Yapıştır", "Ctrl+V"));
            assert!(m("paste", "Yapıştır", "Ctrl+V"), "the English name");
            assert!(m("ctrl+v", "Yapıştır", "Ctrl+V"));
            assert!(!m("ctrl+v", "Seçili klasöre yapıştır", "Ctrl+Shift+V"), "keys as they are written, not each on its own");
            assert!(m("ctrl+shift", "Seçili klasöre yapıştır", "Ctrl+Shift+V"));
            assert!(m("f5", "Yenile", "F5") && m("f5", "Diğer panele kopyala", "Shift+F5"));
            // several words: each one, wherever it stands
            assert!(m("paste shift", "Seçili klasöre yapıştır", "Ctrl+Shift+V"));
            assert!(!m("paste shift", "Yapıştır", "Ctrl+V"));
            // the arrows and Del, by the names people type
            assert!(m("alt+left", "Geri", "Alt+←") && m("delete", "Geri dönüşüm kutusuna taşı", "Del"));
            assert!(!m("paste", "Ayarlar", "Ctrl+,"));
        });
    }

    /// The commands the filter box leaves in the list, with `custom` as the user's own keys.
    fn filtered(filter: &mut super::ShortcutFilter, query: &str, custom: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
        filter.set_query(query);
        crate::command_palette::shortcut_entries()
            .into_iter()
            .filter(|(label, keys, action)| {
                let backspace = crate::keymap_editor::backspace_command(&crate::settings::Settings::default());
                let keys = crate::keymap_editor::row_keys_with_backspace(action, keys, custom(action).as_deref(), backspace);
                filter.shows(action, crate::i18n::t(label), &keys)
            })
            .map(|(_, _, action)| action)
            .collect()
    }

    /// In German "Aktualisieren" is Refresh and Update, "Zurück" is Back and Previous: the command is found by its own English name.
    #[test]
    fn the_shortcut_filter_knows_the_english_name_of_a_text_two_share() {
        crate::i18n::set(crate::i18n::Lang::from_code("de-DE"));
        let shown = |q: &str| filtered(&mut super::ShortcutFilter::default(), q, &|_: &str| None);
        let (refresh, back, german) = (shown("refresh"), shown("back"), shown("aktualisieren"));
        crate::i18n::set(crate::i18n::Lang::Tr);
        assert!(refresh.contains(&"Refresh".to_string()), "{refresh:?}");
        assert!(back.contains(&"GoBack".to_string()), "{back:?}");
        assert!(german.contains(&"Refresh".to_string()), "{german:?}");
        for (_, _, action) in crate::command_palette::shortcut_entries() {
            assert!(!crate::command_palette::english_name(&action).is_empty(), "{action} has no English name");
        }
    }

    /// Issue 6322: "parent" found no command, while the switch under the list says "Go to the parent folder with Backspace". The English
    /// name finds it in every language.
    #[test]
    fn the_shortcut_filter_finds_the_parent_folder_command_by_the_words_of_its_switch() {
        for code in ["en-US", "de-DE"] {
            crate::i18n::set(crate::i18n::Lang::from_code(code));
            let parent = filtered(&mut super::ShortcutFilter::default(), "parent folder", &|_: &str| None);
            crate::i18n::set(crate::i18n::Lang::Tr);
            assert_eq!(parent, ["GoUp"], "{code}");
        }
        // (the command palette goes by the name alone, and people type "up" there)
        let name = crate::command_palette::english_name("GoUp");
        assert!(crate::command_palette::score(name, "up").is_some(), "{name}");
        let english = |tr: &str| crate::i18n_en::EN.iter().find(|(source, _)| *source == tr).map_or("", |(_, en)| *en);
        assert_eq!(english("Üst klasör  (Alt+↑)"), format!("{name}  (Alt+↑)"), "the toolbar's tooltip has another name");
    }

    #[test]
    fn the_shortcut_filter_goes_by_the_users_own_keys() {
        crate::dock_page::while_turkish(|| {
            let mut f = super::ShortcutFilter::default();
            let none = |_: &str| None;
            assert_eq!(filtered(&mut f, "", &none).len(), crate::command_palette::shortcut_entries().len());
            assert!(filtered(&mut f, "no such command", &none).is_empty());
            assert_eq!(filtered(&mut f, "f5", &none), ["Refresh", "CopyToOtherPane"]);
            assert_eq!(filtered(&mut f, "ctrl+r", &none), ["Refresh"]);
            assert_eq!(filtered(&mut f, "ctrl+shift+p", &none), ["ToggleCommandPalette"]);
            assert_eq!(filtered(&mut f, "backspace", &none), ["GoBack"], "issue 6322");
            assert_eq!(filtered(&mut f, "directlook", &none), ["OpenInDirectLook"]);
            // Refresh moved to F9, and Properties without any shortcut: neither is found by the keys it had
            let own = |a: &str| match a {
                "Refresh" => Some("f9".to_string()),
                "Properties" => Some(crate::keymap_editor::cleared_key(a)),
                _ => None,
            };
            let mut f = super::ShortcutFilter::default();
            assert_eq!(filtered(&mut f, "f9", &own), ["Refresh"]);
            assert_eq!(filtered(&mut f, "f5", &own), ["CopyToOtherPane"]);
            assert!(filtered(&mut f, "ctrl+r", &own).is_empty());
            assert!(!filtered(&mut f, "alt+enter", &own).contains(&"Properties".to_string()));
        });
    }

    /// A shortcut recorded in a filtered list: the row stays, with its new keys, until the text changes.
    #[test]
    fn a_command_stays_in_the_filtered_list_when_its_keys_change() {
        crate::dock_page::while_turkish(|| {
            let mut f = super::ShortcutFilter::default();
            assert_eq!(filtered(&mut f, "f5", &|_: &str| None), ["Refresh", "CopyToOtherPane"]);
            let recorded = |a: &str| (a == "Refresh").then(|| "f9".to_string());
            assert_eq!(filtered(&mut f, "f5", &recorded), ["Refresh", "CopyToOtherPane"]);
            filtered(&mut f, "f", &recorded);
            assert_eq!(filtered(&mut f, "f5", &recorded), ["CopyToOtherPane"]);
        });
    }

    /// Discussion 8375: the list's sections when Settings is opened; by default nothing is folded or unfolded.
    #[test]
    fn the_lists_sections_open_as_chosen() {
        use crate::settings::SettingsSections;
        assert_eq!(super::sections_on_open(Settings::default().settings_sections, Cat::Files), None);
        assert_eq!(super::sections_on_open(SettingsSections::Collapsed, Cat::Files), Some([Cat::Files].into()));
        let all = super::sections_on_open(SettingsSections::Expanded, Cat::Files).unwrap();
        assert_eq!(all.len(), crate::settings_nav::CATS.len());
    }

    // Linux has no Dock settings entries to search (#5071).
    #[cfg(windows)]
    #[test]
    fn the_dock_page_follows_the_look_page_and_the_search_finds_every_dock_setting_on_it() {
        crate::dock_page::while_turkish(|| {
            assert_eq!(crate::settings_nav::cat_of(Sub::DockGeneral), Cat::Shell, "the Dock is in Dock and shell");
            for p in [Palette::light(), Palette::dark()] {
                // dock off (the dimmed rows) and on (the live ones): the same texts are noted either way
                for dock_enabled in [false, true] {
                    let s = Settings { dock_enabled, ..Default::default() };
                    let noted = noted_on_the_dock_page(&s, &p);
                    // (the HyperTask add-on's row is drawn on its add-on page, the two shell keys on Shortcuts everywhere)
                    let entries: Vec<_> = crate::dock_page::entries().into_iter().filter(|e| !matches!(e.section, crate::dock_page::Section::HyperTask | crate::dock_page::Section::Keys)).collect();
                    // (the weather-from-position card stands right after the weather city's row, inside the page, and notes its texts too)
                    // (and the card of the right island's own buttons, at the end of the right island's section: one more)
                    // (and the card of what our control centre shows, right under that switch: one more)
                    // (and the card of the rows of the icons' right-click menu, right under that menu's switch: one more)
                    // (and the card of the rows of the Dock's own menu, right under the switch about its gaps: one more)
                    let extra = crate::dock::weather_card::cards(&p, &s).len() + 4;
                    assert_eq!(noted.len(), entries.len() + extra, "one card per entry, none dropped and none twice");
                    assert_eq!(noted.last().map(|f| f.title.as_str()), Some("Ağ, ses, pil ve dil simgeleri"), "the buttons' card closes the page");
                    for e in &entries {
                        // searched by its own title, and by a word of its description, it is found and opens the Dock page
                        let hits = matching(noted.clone(), e.title);
                        // (on its island's own sub-page: the Dock's settings are split by island)
                        assert!(hits.iter().any(|f| f.title == e.title && f.sub == e.section.sub()), "{} is not found by its title on its island's page", e.field);
                        if let Some(d) = e.desc {
                            // (the program's own name tells no row apart)
                            let word = d.split_whitespace().find(|w| w.chars().count() > 6 && *w != "rustyfiles").unwrap_or(d);
                            assert!(matching(noted.clone(), word).iter().any(|f| f.title == e.title), "{} is not found by `{word}`", e.field);
                        }
                    }
                    // (and the Dock's glass rows on the Glass page, design 1.2.2: M15)
                    assert!(noted.iter().all(|f| matches!(f.sub, Sub::DockGeneral | Sub::DockLook | Sub::AppearanceGlass | Sub::DockLeft | Sub::DockMiddle | Sub::DockAltTab | Sub::DockRight)));
                }
            }
        });
    }
}

#[cfg(test)]
mod desktop_page_tests {
    use super::{PAGES, Page, experimental, page_title};
    #[cfg(windows)]
    use {
        super::{COLLECT, COLLECT_AT, Found, matching},
        crate::settings_nav::{Cat, Sub},
        crate::settings::Settings,
        crate::theme::Palette,
    };

    // Only the Windows desktop page test needs this helper (#5071).
    #[cfg(windows)]
    fn noted_on_the_desktop_page(s: &Settings, p: &Palette) -> Vec<Found> {
        COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
        COLLECT_AT.with(|a| a.set((Sub::Desktop, None)));
        let _ = crate::desktop_page::page(p, s);
        COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default()
    }

    // Linux has no desktop settings entries to search (#5071).
    #[cfg(windows)]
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

    /// Issue 5481: a tag may have any colour; only one that is not among the ready ones is marked as the user's own.
    #[test]
    fn a_tag_colour_that_is_not_a_ready_one_is_the_users_own() {
        assert!(crate::tags::COLORS.iter().all(|(_, c)| !crate::tags::own_tag_color(*c)));
        assert!(crate::tags::own_tag_color(0xF7630C));
    }

    #[test]
    fn the_search_box_stays_at_the_top_of_the_list_on_every_page() {
        use crate::settings_nav::Sub;
        for sub in [Some(Sub::Overview), Some(Sub::DockGeneral), Some(Sub::Shortcuts), None] {
            assert_eq!(super::search_box_places(false, sub), (true, false), "{sub:?}");
        }
        assert_eq!(super::search_box_places(true, Some(Sub::Overview)), (false, true), "the strip has no room: the Overview draws it");
        assert_eq!(super::search_box_places(true, Some(Sub::DockGeneral)), (false, false));
    }

    /// Issue 6634: Ctrl+F stays on the page where the search box is drawn, and opens the Overview where it is not.
    #[test]
    fn the_search_key_leaves_a_page_only_where_the_search_box_is_not_drawn() {
        use crate::settings_nav::Sub;
        for sub in [Some(Sub::Overview), Some(Sub::DockGeneral), Some(Sub::Shortcuts), None] {
            assert!(super::search_box_shown(false, sub), "the full list has the box on every page: {sub:?}");
            assert_eq!(super::search_box_shown(true, sub), sub == Some(Sub::Overview), "the strip of icons: {sub:?}");
        }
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

    /// A double click on a slider puts the default back wherever the pointer is; a slider that knows none, and one click, keep to the
    /// pointer. And each slider's default is one of its own steps, so what comes back is the default and not the step beside it.
    #[test]
    fn a_double_click_puts_a_slider_back_to_its_default() {
        use super::{BlurKnob, SnowKnob, slider_press};
        assert_eq!(slider_press(70, 1, Some(4)), (70, false));
        assert_eq!(slider_press(70, 2, Some(4)), (4, true));
        assert_eq!(slider_press(70, 3, Some(4)), (4, true));
        assert_eq!(slider_press(70, 2, None), (70, false));
        let d = crate::settings::Settings::default();
        for knob in SnowKnob::ALL {
            let (lo, hi, step) = knob.range();
            let v = knob.get(&d);
            assert!((lo..=hi).contains(&v) && (v - lo) % step == 0, "{}: {v} is between two steps", knob.title());
        }
        for knob in BlurKnob::ALL {
            let (lo, hi) = knob.range();
            assert!((lo..=hi).contains(&knob.get(&d)));
        }
        assert_eq!(crate::settings::selection_fade_ms(&d) % 25, 0);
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

    /// The speed test showed twice on Diagnostics: its old page and Page::Advanced both gave it (Discord, Mystic, 2026-12-25).
    #[test]
    fn only_one_page_gives_diagnostics_its_rows() {
        let from: Vec<_> = super::PAGES.iter().map(|x| x.0).filter(|&pg| super::sources_of(pg).contains(&crate::settings_nav::Sub::Diagnostics)).collect();
        assert!(from == [super::Page::Advanced]);
    }

    /// Guard 9's `#id` part (design 4.13, 5.2): every field a row is known by (the Dock's and the desktop's tables, the labels) opens
    /// the sub-page that draws it with its title to mark, also with capitals in the page part; an unknown id opens the page unmarked;
    /// `--settings=` alone opens nothing new (Settings where it was last).
    #[test]
    fn every_id_opens_its_rows_page_with_its_title() {
        use crate::settings_nav::{Place, Sub};
        let dock = crate::dock_page::entries();
        let desktop = crate::desktop_page::entries();
        let mut resolved = 0;
        for place in crate::settings_spec::PLACEMENT {
            let Some(page) = place.page else { continue };
            let Some((sub, title)) = super::row_of_id(place.field) else { continue };
            resolved += 1;
            for addr in [page.address().to_string(), page.address().to_uppercase()] {
                let (opened, mark) = super::link_place(&format!("{addr}#{}", place.field));
                assert_eq!(opened, Some(Place::sub(sub)), "{addr}#{}", place.field);
                assert!(mark.is_some() && mark == title, "{addr}#{}: no title to mark", place.field);
            }
            // (the sub-page is the one that draws the row: its table's, or one whose reset lists the field)
            let drawn = dock.iter().any(|e| e.field == place.field && e.section.sub() == sub)
                || desktop.iter().any(|e| e.field == place.field && sub == Sub::Desktop)
                || crate::settings_reset::fields_on(sub).contains(&place.field);
            assert!(drawn, "{} resolves to {sub:?}, which does not draw it", place.field);
        }
        for f in crate::settings_spec::LABELS.iter().map(|l| l.0).chain(dock.iter().map(|e| e.field)).chain(desktop.iter().map(|e| e.field)) {
            assert!(super::row_of_id(f).is_some(), "{f} has a row but its id does not resolve");
        }
        assert!(resolved > 250, "only {resolved} ids resolve");
        assert_eq!(super::link_place("Dock/Dock#dock_autohide").0, Some(Place::sub(Sub::DockGeneral)));
        assert_eq!(super::link_place("dock/dock#no_such_setting"), (Some(Place::sub(Sub::DockGeneral)), None));
        assert_eq!(super::link_place("dock/dock#Dock_Autohide"), (Some(Place::sub(Sub::DockGeneral)), None), "ids are kept as typed");
        assert_eq!(super::link_place("system/diagnostics#action:speed_test"), (Some(Place::sub(Sub::Diagnostics)), None));
        assert_eq!(super::link_place("#dock_autohide").0, Some(Place::sub(Sub::DockGeneral)));
        assert_eq!(super::link_place(""), (None, None));
    }

    /// Back in Settings (review findings): from a picked result to the results; with the results themselves on screen, out of
    /// Settings (the tab's own Back), not to a page nobody sees; else to the page before, and out of Settings with none before.
    #[test]
    fn back_goes_to_the_results_then_out_of_them_and_otherwise_to_the_page_before() {
        use super::{BackStep, back_step};
        assert_eq!(back_step("kopya", Some("kopya"), true), BackStep::Results);
        assert_eq!(back_step("kopya", None, true), BackStep::Leave, "the results are on screen");
        assert_eq!(back_step("", None, true), BackStep::Before);
        assert_eq!(back_step("", None, false), BackStep::Leave);
        // a box cleared since a result was picked: that pick is over
        assert_eq!(super::result_for_now("", Some("kopya")), None);
        assert_eq!(super::result_for_now("kopya", Some("kopya")).as_deref(), Some("kopya"));
    }

    /// Back takes the newest page of the trail, with its scroll; a very long visit keeps its newest pages.
    #[test]
    fn back_remembers_the_pages_in_order_and_where_they_were() {
        use crate::settings_nav::{Place, Sub};
        use gpui::px;
        let mut trail = Vec::new();
        for i in 0..100 {
            super::remember(&mut trail, (Place::sub(if i % 2 == 0 { Sub::About } else { Sub::FilesCopy }), px(-(i as f32))));
        }
        assert_eq!(trail.len(), 64);
        assert_eq!(trail.pop(), Some((Place::sub(Sub::FilesCopy), px(-99.))));
        assert_eq!(trail.first(), Some(&(Place::sub(Sub::About), px(-36.))));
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
        // Only the Windows Dock defines sections (#5071).
        #[cfg(windows)]
        // (the HyperTask add-on's row is drawn by its add-on page itself, `dock_page::rows_of`, not cut out of the Dock's page)
        for sec in crate::dock_page::Section::ALL.into_iter().filter(|s| !matches!(s, crate::dock_page::Section::HyperTask | crate::dock_page::Section::Keys)) {
            assert!(sources_of(Page::Dock).contains(&sec.sub()), "{sec:?}");
        }
        assert!(include_str!("addons_page.rs").contains("crate::dock_page::rows_of(p, cx.global::<crate::settings::Settings>(), crate::dock_page::Section::HyperTask)"));
        let _ = dock;
        let fed: std::collections::HashSet<_> = PAGES.iter().flat_map(|x| sources_of(x.0)).collect();
        // (the Overview is drawn by `settings_overview`, M26: it holds no setting of its own)
        for info in SUBS.iter().filter(|i| i.sub != crate::settings_nav::Sub::Overview) {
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
            (G::Glass, Sub::AppearanceGlass),
            (G::Text, Sub::AppearanceText),
            (G::Window, Sub::AppearanceWindow),
            (G::WinIcons, Sub::AppearanceWindow),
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
        // (design 1.9, M20: the keys that work everywhere on a page of their own, a key of the file list with the keys)
        assert_eq!(on("actions", "Win+V ile rustyfiles pano geçmişini aç").as_deref(), Some("ShortcutsGlobal"));
        assert_eq!(on("actions", "Win+. ile rustyfiles emoji panelini aç").as_deref(), Some("ShortcutsGlobal"));
        assert_eq!(on("actions", "Backspace ile üst klasöre git"), None, "a key of the file list stays on Shortcuts in rustyfiles");
        // Discord, Dugl: the context menu's switches are with the context menu now, not among the tabs
        assert_eq!(on("general", "Tüm komutları göster").as_deref(), Some("ContextMenu"));
        assert_eq!(on("general", "Benzer komutlar satırın yanında düğme olarak").as_deref(), Some("ContextMenu"));
        assert_eq!(on("general", "Sekmelerde kapatma düğmesi").as_deref(), Some("Tabs"));
        assert_eq!(on("general", "Dil"), None, "the language stays on the page's own sub-page");
        assert_eq!(on("files", "Arşivleri klasör gibi aç").as_deref(), Some("FilesArchives"));
        assert_eq!(on("files", "rustyfiles'ın ad dizini (hızlı)").as_deref(), Some("FileSearch"));
        assert_eq!(on("files", "Boyut biçimi").as_deref(), Some("GeneralLanguage"));
        assert_eq!(on("files", "Silmeden önce sor").as_deref(), Some("FilesDelete"));
        assert_eq!(on("advanced", "Windows kabuğu olarak rustyfiles (deneysel)").as_deref(), Some("WindowsExplorer"));
        // (the Windows category's three pages, M14: rows of the old Integration page and of General's startup page)
        assert_eq!(on("advanced", "Klasörleri başka bir program açıyor").as_deref(), Some("WindowsExplorer"));
        assert_eq!(on("advanced", "Explorer pencereleri rustyfiles'a taşınsın").as_deref(), Some("WindowsExplorer"));
        assert_eq!(on("advanced", "Pencere kapatılınca arka planda çalışmaya devam et").as_deref(), Some("WindowsStartup"));
        assert_eq!(on("advanced", "Tepsi simgesini gizle").as_deref(), Some("WindowsStartup"));
        assert_eq!(on("advanced", "Aç / Kaydet pencerelerinde rustyfiles").as_deref(), Some("WindowsDialogs"));
        assert_eq!(on("advanced", "Windows'un Aç / Kaydet penceresini alan programlar").as_deref(), Some("WindowsDialogs"));
        assert_eq!(on("advanced", "Kopyaları doğrula").as_deref(), Some("FilesCopy"));
        assert_eq!(on("advanced", "Günlük dosyası").as_deref(), Some("Diagnostics"));
        assert_eq!(on("advanced", "Ayarları dışa aktar").as_deref(), Some("GeneralBackup"));
        // (review: DirectLook's window settings had landed on İçerik)
        assert_eq!(on("look", "Her zaman üstte"), None, "a window setting stays on DirectLook › Pencere");
        assert_eq!(on("look", "Videoları döngüde oynat").as_deref(), Some("LookContent"));
        assert_eq!(on("look", "Önizlenecek uzantılar").as_deref(), Some("LookContent"));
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
    /// Issue 7331: the reason as the engine words it, from Windows' own error text.
    #[test]
    fn a_two_card_laptop_is_told_apart_from_other_glass_failures() {
        let why = "screen capture stayed unavailable for 10 s: Desktop Duplication is not available: (0x887A0004)";
        assert!(super::screen_is_on_the_other_card(why));
        assert!(!super::screen_is_on_the_other_card("cannot create the D3D11 device: (0x887A0005)"));
    }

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

/// Design 5.2 #3, "no value hides a setting", for the pages moved to the expanders with a switch so far (settings redesign M2 on).
/// The pages are not built here (that needs a window), so the guard reads their functions: a row is left out by a value when an
/// `if` around it pushes it, or when the function returns its list early. Each step adds its page.
#[cfg(test)]
mod no_value_hides_tests {
    const VIEW: &str = include_str!("settings_view.rs");

    /// The source of `fn name` in `src`, to the next function.
    fn fn_body<'a>(src: &'a str, name: &str) -> &'a str {
        let start = src.find(&format!("\nfn {name}(")).or_else(|| src.find(&format!("\npub(crate) fn {name}("))).or_else(|| src.find(&format!("\npub fn {name}("))).unwrap_or_else(|| panic!("fn {name}"));
        let end = src[start + 1..].find("\n}\n").map_or(src.len(), |e| start + 1 + e);
        &src[start..end]
    }

    /// The part of a page function from its `part_at(…, Sub::<sub>)` mark to the next mark (`None`: from its start, its home part).
    fn part<'a>(body: &'a str, sub: Option<&str>) -> &'a str {
        let from = match sub {
            None => 0,
            Some(sub) => body.find(&format!("Sub::{sub});")).unwrap_or_else(|| panic!("no mark for {sub}")),
        };
        let to = body[from + 1..].find("part_at(").map_or(body.len(), |e| from + 1 + e);
        &body[from..to]
    }

    /// The places in `body` that leave rows out by a value: an `if` whose block pushes a row (with the lines it pushes), or an early
    /// `return` of the list.
    fn value_hidden_rows(body: &str) -> Vec<String> {
        let lines: Vec<&str> = body.lines().collect();
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim();
            let conditional = (t.starts_with("if ") || t.starts_with("} else")) && t.ends_with('{');
            // (the first lines of the block only: an `if` that adds a choice to a list is not one that leaves a row out)
            let indent = l.len() - l.trim_start().len();
            let next = lines[i + 1..].iter().take_while(|n| n.len() - n.trim_start().len() > indent).take(3).copied().collect::<Vec<_>>().join("\n");
            if conditional && ["v.push(", "out.push(", "v.extend(", "out.extend("].iter().any(|w| next.contains(w)) {
                out.push(format!("{t}\n{next}"));
            }
            if t.starts_with("return v") || t.starts_with("return out") {
                out.push(t.to_string());
            }
        }
        out
    }

    #[test]
    fn the_guard_sees_a_row_left_out_by_a_value() {
        let src = "fn f() {\n    if s.x {\n        v.push(card());\n    }\n    if s.y { 1 } else { 2 };\n}\n";
        assert_eq!(value_hidden_rows(src).len(), 1);
        assert_eq!(value_hidden_rows("    if !enabled {\n        return v;\n    }\n").len(), 1);
    }

    /// Files › What the list shows (M2): its rows in `files` and the appearance page's "Files" group.
    #[test]
    fn what_the_list_shows_leaves_no_row_out_by_a_value() {
        let files = part(fn_body(VIEW, "files"), None);
        assert_eq!(value_hidden_rows(files), Vec::<String>::new());
        for found in value_hidden_rows(fn_body(VIEW, "appearance")) {
            assert!(!found.contains("AppearanceGroup::Files"), "{found}");
        }
        for key in ["\"hidden\"", "\"extensions\"", "\"thumbnails\""] {
            assert!(files.contains(&format!("toggle_expander(\n        {key}")), "{key} is an expander with its switch");
        }
        assert!(fn_body(VIEW, "appearance").contains("toggle_expander(\n                \"heatmap\""));
    }

    /// Every part of a page function marked for `sub` (a sub-page may get several parts of one function).
    fn parts_of<'a>(body: &'a str, sub: &str) -> Vec<&'a str> {
        let mark = format!("Sub::{sub});");
        let parts: Vec<&str> = body
            .match_indices(&mark)
            .map(|(at, _)| {
                let to = body[at + 1..].find("part_at(").map_or(body.len(), |e| at + 1 + e);
                &body[at..to]
            })
            .collect();
        assert!(!parts.is_empty(), "no part of {sub}");
        parts
    }

    /// Tabs and windows › Tabs (M3): its rows in `general` and the appearance page's "Tabs" group.
    #[test]
    fn the_tabs_page_leaves_no_row_out_by_a_value() {
        for part in parts_of(fn_body(VIEW, "general"), "Tabs") {
            assert_eq!(value_hidden_rows(part), Vec::<String>::new());
        }
        for found in value_hidden_rows(fn_body(VIEW, "appearance")) {
            assert!(!found.contains("AppearanceGroup::Tabs"), "{found}");
        }
    }

    /// Files and folders › Archives (M5): its parts in `files` and `advanced`; "Open archives with rustyfiles" is always made, and
    /// dimmed while rustyfiles is not the default file manager.
    #[test]
    fn the_archives_page_leaves_no_row_out_by_a_value() {
        for func in ["files", "advanced"] {
            for part in parts_of(fn_body(VIEW, func), "FilesArchives") {
                assert_eq!(value_hidden_rows(part), Vec::<String>::new(), "fn {func}");
            }
        }
        assert!(!fn_body(VIEW, "advanced").contains("dfm_on.then("));
    }

    /// Search › Search in folders (M6).
    #[test]
    fn the_search_in_folders_page_leaves_no_row_out_by_a_value() {
        for part in parts_of(fn_body(VIEW, "files"), "FileSearch") {
            assert_eq!(value_hidden_rows(part), Vec::<String>::new());
        }
    }

    /// Previews › DirectLook and its two other pages (M7): `look` no longer returns early with DirectLook off. The one card it still
    /// makes by a condition is a warning that stands for this PC's state, not a value (QuickLook running: `Hidden::Data`).
    #[test]
    fn the_directlook_pages_leave_no_row_out_by_a_value() {
        for found in value_hidden_rows(fn_body(VIEW, "look")) {
            assert!(found.contains("quicklook_running()"), "{found}");
        }
        assert!(fn_body(VIEW, "look").contains("needs_on(p, (\"dl-needs\""));
    }

    /// Add-ons › Ferry (M8): the page no longer ends at its switch. What it still makes by a condition is the list of devices it
    /// finds and its trouble line, which stand for what Ferry sees on the network, not for a value (`Hidden::Data`).
    #[test]
    fn the_ferry_page_leaves_no_row_out_by_a_value() {
        let page = fn_body(include_str!("ferry.rs"), "page");
        for found in value_hidden_rows(page) {
            assert!(["peers.is_empty()", "trusted.is_empty()", "Some(problem) = problem"].iter().any(|data| found.contains(data)), "{found}");
        }
        // (the visibility row is built from its parts, for the line under it while the page shows this PC to everyone)
        assert_eq!(page.matches("v.push(need(card(").count() + page.matches("v.push(need(shell(p).child(card_body(").count(), 5, "the four settings and the search for devices wait for Ferry");
    }

    /// Add-ons › Add-on store (M8): its one setting is made before the page waits for the list and while the search reads it.
    #[test]
    fn the_store_makes_its_setting_before_the_list_comes() {
        // (the store is a function of its own since the add-ons got pages, M23: `page` is the search's branch and the store)
        let search = fn_body(include_str!("addons_page.rs"), "page");
        assert_eq!(search.matches("auto_update_card(p, cx)").count(), 1, "in the search's branch");
        let page = fn_body(include_str!("addons_page.rs"), "store");
        assert_eq!(page.matches("auto_update_card(p, cx)").count(), 1, "on the page");
        let loading = page.find("Eklenti listesi okunuyor").expect("the page says so while the list loads");
        for (at, _) in page.match_indices("auto_update_card(p, cx)") {
            assert!(at < loading, "made before the page waits for the list");
        }
        assert!(!page.contains("addons_auto_update"), "no second card for it after the list");
    }

    /// rustyfiles and Windows (M14): its three pages' parts in `advanced`. The shell switch is made only for an installed copy with
    /// the guard and not in the Store edition (`Hidden::Edition`), and the warning about another folder handler only while one is
    /// registered (`Hidden::Data`); every other row is made whatever the settings say.
    #[test]
    fn the_windows_pages_leave_no_row_out_by_a_value() {
        let body = fn_body(VIEW, "advanced");
        for sub in ["WindowsExplorer", "WindowsStartup", "WindowsDialogs"] {
            for part in parts_of(body, sub) {
                for found in value_hidden_rows(part) {
                    assert!(["Some(guard) =", "Some(other) ="].iter().any(|ok| found.contains(ok)), "{sub}: {found}");
                }
            }
        }
        assert!(body.contains("toggle_expander(\n            \"run-in-background\""), "background mode heads its expander");
        assert!(body.contains("need_expander(\n        \"dialogs\""), "the Open / Save switch heads its expander");
        assert!(body.contains("needs_on(p, \"dlg-windows-needs\""), "the programs' list waits for the switch");
    }

    /// Look and feel › Glass and transparency (M15): the HyperGlass sliders and ClearType are made whatever the material is (dimmed
    /// while they do nothing), and the page starts with the Glass choice.
    #[test]
    fn the_glass_page_leaves_no_row_out_by_a_value() {
        for found in value_hidden_rows(fn_body(VIEW, "appearance")) {
            assert!(!found.contains("AppearanceGroup::Glass"), "{found}");
        }
        assert!(!fn_body(VIEW, "appearance").contains("v.insert("), "no row is put in by a value");
        assert!(!fn_body(VIEW, "backdrop_card").contains(".when(s.backdrop_in_use() == BackdropPref::Solid"), "ClearType is always made");
        let order: Vec<usize> = ["glass_preset_card(p, s)", "backdrop_card(p, s)", "\"menu-material\"", "hyperglass_tuning(p, s, cx)"]
            .iter()
            .map(|r| fn_body(VIEW, "appearance").find(r).unwrap_or_else(|| panic!("{r}")))
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "the Glass page's order: {order:?}");
    }

    /// Files and folders › Clicking and selecting, Copy and move, Folder sizes, Layout and sorting (M17): the folder size on hover is
    /// made with the hover box off too (it was left out then), dimmed with a Turn on; the three folder-size settings are on one page.
    #[test]
    fn the_files_pages_leave_no_row_out_by_a_value() {
        let files = fn_body(VIEW, "files");
        for sub in ["FilesBehaviour", "FilesCopy", "FilesSizes"] {
            for part in parts_of(files, sub) {
                assert_eq!(value_hidden_rows(part), Vec::<String>::new(), "{sub}");
            }
        }
        for part in parts_of(fn_body(VIEW, "advanced"), "FilesCopy") {
            assert_eq!(value_hidden_rows(part), Vec::<String>::new());
        }
        assert_eq!(value_hidden_rows(fn_body(VIEW, "layout")), Vec::<String>::new());
        let sizes = parts_of(files, "FilesSizes").concat();
        for row in ["toggle_expander(\n        \"folder-sizes\"", "needs_on(p, \"calc-size-hover-on\"", "\"preview-folder-size\"", "\"dupes-min\""] {
            assert!(sizes.contains(row), "Folder sizes has {row}");
        }
        assert!(!fn_body(VIEW, "appearance").contains("preview_folder_size_on_request"), "the preview's folder size has one home");
        let copy = parts_of(files, "FilesCopy").concat();
        assert!(copy.contains("\"paste-image-format\""), "the pasted picture's format is a Copy and move row");
        assert!(fn_body(VIEW, "layout").contains("apply_layout_card(p)"), "Layout and sorting starts with the apply row");
    }

    /// Tabs and windows › Opening folders and windows (M18): every row in one part of `general`, in the design's order, and no other
    /// page function draws them (the window rows were on General's page and its startup part both).
    #[test]
    fn the_opening_page_holds_its_rows_once_in_order() {
        let parts = parts_of(fn_body(VIEW, "general"), "TabsOpening");
        assert_eq!(parts.len(), 1);
        assert_eq!(value_hidden_rows(parts[0]), Vec::<String>::new());
        let order: Vec<usize> = ["launch_window_card(p, s)", "reuse_window_card(p, s)", "\"reuse-tab\"", "\"dir-newtab\"", "\"pages-new-tab\"", "\"session-here\"", "t!(\"Açılışta\")", "expander(\n        \"startup\""]
            .iter()
            .map(|r| parts[0].find(r).unwrap_or_else(|| panic!("{r}")))
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "the page's order: {order:?}");
        for func in ["files", "advanced", "appearance"] {
            for row in ["launch_window_card(p, s)", "reuse_window_card(p, s)", "\"dir-newtab\""] {
                assert!(!fn_body(VIEW, func).contains(row), "{func} draws {row} too");
            }
        }
    }

    /// Tabs and windows › Dual pane (M4).
    #[test]
    fn the_dual_pane_page_leaves_no_row_out_by_a_value() {
        for part in parts_of(fn_body(VIEW, "general"), "TwinPane") {
            assert_eq!(value_hidden_rows(part), Vec::<String>::new());
        }
    }
}
