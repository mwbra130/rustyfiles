//! The Start panel's pages, drawn: the search field, the HOME page (the pinned grid with its dots, "Önerilenler"), the ALL APPS page
//! and the bottom row (the account picture and name, the gear, the power button). A child module of `start.rs`: it draws that view's own
//! state and shares its private parts. The numbers are `rf_win::dock::startpage`, the choice of the recommended entries is
//! `rf_win::dock::startrecent`, the account picture is `rf_win::dock::startuser`; none of them is repeated here.
//!
//! WHAT IT COSTS. Nothing runs while the panel is hidden. An opening reads the recent-file shortcuts and (once for each size) the
//! account picture on worker threads, builds at most 18 pinned tiles and 6 recommended entries (a page of the grid, not all the pins),
//! and the all-apps list stays a virtual list that builds only the rows in view.

use std::time::{SystemTime, UNIX_EPOCH};

use rf_ui::scrollbar::Scrollbar;
use rf_core::format::Relative;
use rf_win::dock::clock;
use rf_win::dock::startrecent::{self, Pick, Source, When};
use rf_win::toasts::{self, Ago};

use super::*;
use rf_ui::tokens::icon;
use crate::dock::cc_model::Words;

/// The account picture's size on the screen.
const AVATAR: f32 = 28.0;

/// A recommended entry as the panel draws it: what it opens and its second line, worked out when the reading came.
#[derive(Clone)]
pub(super) struct RecEntry {
    pub pick: Pick,
    pub line: SharedString,
}

/// The picture cache's key of a recommended document.
pub(super) fn rec_key(path: &std::path::Path) -> String {
    format!("rec:{}", path.to_string_lossy().to_lowercase())
}

/// Whether a picture stays in the cache when the panel is hidden: the apps' own pictures, and the pictures of the entries that are
/// recommended now (the next opening shows them at once). The pictures of documents that were recommended before are let go, so that
/// the cache does not grow with every document the user has opened over weeks.
pub(super) fn keep_icon_on_hide(key: &str, now_recommended: &std::collections::HashSet<String>) -> bool {
    key.starts_with("app:") || now_recommended.contains(key)
}

/// The device pixels the account picture is asked for at.
pub(super) fn avatar_px(scale: f32) -> u32 {
    (AVATAR * scale.max(1.0)).ceil() as u32
}

/// The second line of a recommended entry: how long ago a document was opened ("5 dakika önce", "dün", the date), "Son eklenen" for
/// an app. `date` is the date already written in the user's own format. The counted ones are the file list's own texts
/// ([`rf_core::format::ago`]): the place of the number and of "ago" differs between languages ("vor 5 Min.", "منذ 5 دقائق").
pub(super) fn rec_line(when: When, date: &str, w: Words) -> String {
    let tr = w.tr;
    match when {
        When::Added => tr("Son eklenen").to_string(),
        When::Ago(Ago::Now) => tr("Az önce").to_string(),
        When::Ago(Ago::Minutes(n)) => rf_core::format::ago(Relative::Minute, i64::from(n)),
        When::Ago(Ago::Hours(n)) => rf_core::format::ago(Relative::Hour, i64::from(n)),
        When::Ago(Ago::Yesterday) => tr("dün").to_string(),
        When::Ago(Ago::Date) => date.to_string(),
    }
}

/// Reads the recent documents and chooses the entries: the newest first, each once, only those still there. Each comes with its date
/// written in the user's format (for an old one). Blocks (the disk, the shell thread): a worker thread.
/// `removed`: what the user took off the recent items (here or on Home).
fn read_recs(removed: &[(std::path::PathBuf, i64)]) -> Vec<(Pick, String)> {
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let picks = startrecent::choose(startrecent::recent_candidates(|c| !startrecent::taken_off(c, removed)), now_ms, startrecent::LIMIT, |ms| toasts::local_day(ms.div_euclid(1000)), |c| {
        !startrecent::taken_off(c, removed) && startrecent::still_there(c)
    });
    if picks.is_empty() {
        return Vec::new();
    }
    let f = clock::system_formats();
    picks
        .into_iter()
        .map(|p| {
            let date = toasts::local_clock(p.at_ms.div_euclid(1000)).map(|t| clock::format_pattern(&f.date, &t, &f.am, &f.pm)).unwrap_or_default();
            (p, date)
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Suggestions {
    recent: Vec<AppEntry>,
    added: Vec<AppEntry>,
}

impl Suggestions {
    pub(super) fn read(apps: &[AppEntry], show_recent: bool) -> Self {
        let recent = if show_recent { quick_search::recent_app_ids() } else { Vec::new() };
        Self::select(apps, recent, rf_win::apps::recent_shortcuts())
    }

    fn select(apps: &[AppEntry], mut used: Vec<(u64, String)>, mut shortcuts: Vec<(u64, String)>) -> Self {
        // Only launch installed entries. A stale history ID or an ambiguous shortcut name cannot choose an app.
        let mut seen = std::collections::HashSet::new();
        used.sort_unstable_by(|a, b| b.cmp(a));
        shortcuts.sort_unstable_by(|a, b| b.cmp(a));
        // The app list is indexed once: by id for the used entries, and by lowercased name for the shortcuts, where a name
        // two apps share maps to nothing, as the scan that found a second match skipped it. Each name is lowercased once,
        // not once per shortcut it is compared against.
        let by_id: std::collections::HashMap<&str, &AppEntry> = apps.iter().map(|a| (a.id.as_str(), a)).collect();
        let mut by_name: std::collections::HashMap<String, Option<&AppEntry>> = std::collections::HashMap::new();
        for app in apps {
            by_name.entry(app.name.to_lowercase()).and_modify(|found| *found = None).or_insert(Some(app));
        }
        let recent = used.into_iter().filter_map(|(_, id)| {
            let app = *by_id.get(id.as_str())?;
            seen.insert(app.name.to_lowercase()).then(|| app.clone())
        }).take(8).collect();
        let added = shortcuts.into_iter().filter_map(|(_, name)| {
            let name = name.to_lowercase();
            if !seen.insert(name.clone()) { return None; }
            (*by_name.get(&name)?).map(|app| app.clone())
        }).take(4).collect();
        Self { recent, added }
    }

    // Reuse the existing two-section keyboard navigation. These indices never point into the actual pins or files.
    pub(super) fn get(&self, cursor: Option<Spot>) -> Option<&AppEntry> {
        match cursor? {
            Spot::Pin(i) => self.recent.get(i),
            Spot::Rec(i) => self.added.get(i),
        }
    }

    pub(super) fn step(&self, cursor: Option<Spot>, mv: Move, field: FieldAt) -> Option<Spot> {
        let n = self.recent.len();
        startkeys::home_step_in(2, field, cursor, mv, 0, n.div_ceil(2) * 2, n, self.added.len())
    }

    pub(super) fn row(&self, cursor: Option<Spot>) -> Option<usize> {
        Some(match cursor? {
            Spot::Pin(i) => 1 + i / 2,
            Spot::Rec(i) => 2 + self.recent.len().div_ceil(2).max(1) + i / 2,
        })
    }
}

const SEARCH_ROW_H: f32 = 34.0;
const SEARCH_GAP: f32 = 12.0;

/// Give the pins at least one row. On short screens the list scrolls within one row or gives way entirely.
fn history_height(room: f32, count: usize, overview: bool) -> f32 {
    let minimum = page::home_layout(0.0, 1, 0).height() + if overview { page::HEAD_H + page::SECTION_GAP + 42.0 } else { 0.0 };
    let available = room - minimum - page::HEAD_H - SEARCH_GAP;
    let rows = count.div_ceil(2).min(2).min((available / SEARCH_ROW_H).floor() as usize);
    if rows == 0 { 0.0 } else { page::HEAD_H + SEARCH_ROW_H * rows as f32 + SEARCH_GAP }
}

fn heading(text: &'static str, color: Hsla) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(text)
}

impl StartView {
    // ------------------------------------------------------------------ "Önerilenler": reading and using

    /// When the panel is hidden: the pictures that stay in the cache (see [`keep_icon_on_hide`]); evicted pictures are retired from
    /// GPUI's sprite atlas.
    pub(super) fn trim_icons_on_hide(&mut self, cx: &mut Context<Self>) {
        // Let icons that exhausted retries during a transient shell stall try again on next open.
        self.icons.forget_missing();
        let now: std::collections::HashSet<String> = self.recs.iter().filter_map(|e| if let Source::File(p) = &e.pick.source { Some(rec_key(p)) } else { None }).collect();
        let evicted = self.icons.retain_returning(|k| keep_icon_on_hide(k, &now));
        super::super::tray_strip::retire(evicted, cx);
    }

    /// Starts reading the recommended entries for this opening (the setting is read now). The entries of the last opening are put away
    /// first: a file that was deleted since must not be shown, not even for the moment the reading takes.
    pub(super) fn load_recs(&mut self, cx: &mut Context<Self>) {
        self.recs_wanted = !self.overview && cx.global::<Settings>().dock_start_recommended;
        self.recs.clear();
        self._recs_task = None;
        if !self.recs_wanted {
            self.recs_loaded = true;
            return;
        }
        self.recs_loaded = false;
        self.read_recs_now(cx);
    }

    /// Reads the entries on a worker thread and shows them when they come; what is shown until then stays.
    fn read_recs_now(&mut self, cx: &mut Context<Self>) {
        let removed = cx.global::<Settings>().recent_removed.clone();
        let work = cx.background_spawn(async move { read_recs(&removed) });
        self._recs_task = Some(cx.spawn(async move |this, cx| {
            let read = work.await;
            let _ = this.update(cx, |me, cx| {
                if !me.shown {
                    return;
                }
                let words = Words::current();
                me.recs = read.into_iter().map(|(pick, date)| RecEntry { line: rec_line(pick.when, &date, words).into(), pick }).collect();
                me.recs_loaded = true;
                cx.notify();
            });
        }));
    }

    /// How many recommended entries are on the screen (a short panel shows fewer rows).
    pub(super) fn rec_shown(&self) -> usize {
        if self.recs_wanted { self.recs.len().min(self.layout.rec_rows * page::REC_COLS) } else { 0 }
    }

    /// Enter, Ctrl+Enter or a click on a recommended entry: open the document, or show it in its folder.
    pub(super) fn activate_rec(&mut self, j: usize, how: How, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let Some(entry) = self.recs.get(j).cloned() else { return };
        match (entry.pick.source, how) {
            (Source::File(path), How::Open) => {
                Self::open_in_shell(path);
                self.finish(cx);
            }
            (Source::File(path), How::ShowInFolder) => self.show_app_location(path, cx),
            (Source::App(id), how) => self.activate_app(AppEntry { id, name: entry.pick.name }, how, cx),
        }
    }

    /// The menu of a recommended entry (right click, Menu key): a document's own rows, or the app menu for an app.
    pub(super) fn open_rec_menu(&mut self, j: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let Some(pick) = self.recs.get(j).map(|e| e.pick.clone()) else { return };
        match pick.source {
            Source::App(id) => self.open_menu(AppEntry { id, name: pick.name }, at, cx),
            Source::File(path) => {
                self.power = PowerMenu::Closed;
                self.app_hi = 0;
                self.app_menu = Some(AppMenu {
                    app: AppEntry { id: String::new(), name: pick.name },
                    at,
                    location: None,
                    can_pin_dock: false,
                    can_admin: false,
                    pinned_dock: false,
                    in_folder: false,
                    file: Some(path),
                });
                cx.notify();
            }
        }
    }

    /// A row of a recommended document's menu was chosen.
    pub(super) fn file_menu_do(&mut self, item: AppMenuItem, path: std::path::PathBuf, cx: &mut Context<Self>) {
        match item {
            AppMenuItem::Open => {
                Self::open_in_shell(path);
                self.finish(cx);
            }
            AppMenuItem::OpenWith | AppMenuItem::Properties => {
                Self::let_it_come_forward();
                // (on the shell's own thread, which lives on: the properties window is closed with the thread that opened it)
                rf_win::sta::run(move |_| {
                    let r = if item == AppMenuItem::OpenWith { rf_win::shell::open_with(&path) } else { rf_win::shell::properties(&path) };
                    if let Err(e) = r {
                        log::warn!("start: {item:?} of a recommended document: {e:#}");
                    }
                });
                self.finish(cx);
            }
            AppMenuItem::Location => self.show_app_location(path, cx),
            AppMenuItem::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
                self.say(t!("Yol kopyalandı"), cx);
            }
            AppMenuItem::Forget => {
                // the same list as Home's "Remove from recent items": the file stays, and so does Windows' own list
                let at = crate::places::now_ms_pub();
                crate::settings::update(cx, |s| {
                    if let Some(e) = s.recent_removed.iter_mut().find(|(q, _)| *q == path) {
                        e.1 = at;
                    } else {
                        s.recent_removed.push((path.clone(), at));
                    }
                });
                self.recs.retain(|e| !matches!(&e.pick.source, Source::File(p) if *p == path));
                self.spot = None;
                // (an older document takes the free place)
                self.read_recs_now(cx);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ the search field

    /// The search field at the top of the panel: a pill, 36 px high, with the keyboard in it. (While the island's glass has grown into
    /// the panel the field stands in the island's row instead and this room holds the header: `start_row.rs`.)
    pub(super) fn render_search_field(&mut self, pal: Palette, frost: bool, cx: &App) -> impl IntoElement {
        let radius = rf_win::dock::layout::field_radius(page::SEARCH_H);
        let pill = h_flex()
            .h(px(page::SEARCH_H))
            .w_full()
            .px(px(14.))
            .gap_2()
            .items_center()
            .rounded(px(radius))
            .bg(pal.field_fill().hsla())
            .border_1()
            .border_color(pal.separator().hsla())
            .relative()
            // the New Year's frost (seasonal.rs)
            .children(frost.then(|| crate::seasonal::frost(radius, pal.mix < 0.5)))
            .child(Icon::new(L::Search).size(icon::MD).text_color(pal.text_secondary().hsla()))
            .child(div().flex_1().min_w_0().text_size(px(14.)).child(crate::text_menu::input(&self.input).appearance(false).font_family(crate::dock::host::dock_input_font(cx))));
        div().flex_shrink_0().px(px(page::SIDE_PAD)).pt(px(page::TOP_PAD)).child(pill)
    }

    // ------------------------------------------------------------------ the buttons that change the page

    /// "Tümü" (home to all apps) or "Geri" (back): a small soft button with a chevron and a keyboard stop.
    fn page_button(&self, id: &'static str, label: &'static str, back: bool, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>, activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let (hover, pressed, ring) = (pal.hover_fill().hsla(), pal.pressed_fill().hsla(), theme.accent);
        let secondary = pal.text_secondary().hsla();
        rf_ui::a11y::button(h_flex().id(id), label)
            .h(px(28.))
            .px(px(8.))
            .gap(px(4.))
            .items_center()
            .rounded(px(6.))
            // (room for the keyboard ring, which is the border's colour)
            .border_2()
            .border_color(transparent_black())
            .cursor_pointer()
            .track_focus(&self.page_focus)
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .when(back, |d| d.child(Icon::new(L::ChevronLeft).size(icon::XS).text_color(secondary)))
            .child(div().text_size(px(12.)).child(label))
            .when(!back, |d| d.child(Icon::new(L::ChevronRight).size(icon::XS).text_color(secondary)))
            .on_click(cx.listener(move |this, _, window, cx| activate(this, window, cx)))
    }

    // ------------------------------------------------------------------ the home page

    /// One tile of the pinned grid: the icon, the name under it on up to two centred lines. A click starts the app (not the click that
    /// ends a drag), a press that moves is picked up for a drag (`start_drag.rs`), a right click opens the app menu.
    fn pin_tile(&mut self, i: usize, app: &AppEntry, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);
        let selected = self.spot == Some(Spot::Pin(i));
        let icon = self.app_picture(app, page::TILE_ICON, pal, cx);
        let (a1, a2, a3) = (app.clone(), app.clone(), app.clone());
        rf_ui::a11y::option(v_flex().id(("pin", i)), app.name.clone(), selected)
            .relative()
            .w(px(self.dims.cell))
            .h(px(page::TILE_H))
            .flex_shrink_0()
            .items_center()
            .pt(px(12.))
            .gap(px(6.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(icon)
            // the name under the icon: up to two centred lines
            .child(div().w_full().h(px(30.)).px(px(6.)).text_size(px(12.)).line_height(px(15.)).text_center().line_clamp(2).text_ellipsis().child(app.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.click_allowed() {
                    this.launch_app(a1.clone(), cx)
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let origin = this.tile_origin(i);
                    this.drag_press(drag::Picked::Pin { app: a3.clone(), slot: i }, ev.position, origin, cx)
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx)))
    }

    /// Tile `i` of the pinned grid: an app's or a folder's.
    fn grid_tile(&mut self, i: usize, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if let Some(f) = self.folder_at(i).cloned() {
            return Some(self.folder_tile(i, &f, pal, theme, cx));
        }
        let app = self.pin_cells.get(i).and_then(|&a| self.pin_apps.get(a)).cloned()?;
        Some(self.pin_tile(i, &app, pal, theme, cx))
    }

    fn suggestion(&mut self, spot: Spot, app: AppEntry, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.suggestion_cursor == Some(spot);
        let hover = pal.hover_fill().hsla();
        let icon = self.app_picture(&app, 30., pal, cx);
        let label = app.name.clone();
        let launch = app.clone();
        let id = match spot { Spot::Pin(i) => ("search-recent-app", i), Spot::Rec(i) => ("search-new-app", i) };
        rf_ui::a11y::option(h_flex().id(id), label.clone(), selected).relative().flex_1().min_w_0().h_full().items_center().gap(px(12.)).px(px(10.)).rounded(px(8.)).cursor_pointer()
            .when(selected, |d| d.bg(theme.selection).child(theme::selection_pill(&theme)))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(icon)
            .child(div().flex_1().min_w_0().text_size(px(13.)).truncate().child(label.clone()))
            .tooltip(move |_, cx| rf_ui::tooltip::text(label.clone(), cx))
            .on_click(cx.listener(move |this, _, _, cx| this.launch_app(launch.clone(), cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(app.clone(), ev.position, cx)))
    }

    pub(super) fn render_suggestions(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let text = pal.text().hsla();
        let mut list = v_flex().id("search-home").size_full().px(px(PAD)).pb(px(12.)).overflow_y_scroll().track_scroll(&self.suggestion_scroll)
            .child(h_flex().h(px(36.)).flex_shrink_0().items_center().justify_between()
                .child(heading(t!("Son kullanılan uygulamalar"), text))
                .child(self.page_button("search-all", t!("Tümü"), false, pal, theme, cx, |this, window, cx| this.set_page(Page::All, window, cx))));
        if self.suggestions.recent.is_empty() {
            list = list.child(div().py(px(12.)).text_color(pal.text_secondary().hsla()).child(t!("Başlat veya aramadan açtığınız uygulamalar burada görünür.")));
        }
        for added in [false, true] {
            let n = if added { self.suggestions.added.len() } else { self.suggestions.recent.len() };
            if added && n > 0 {
                list = list.child(h_flex().h(px(48.)).pt(px(12.)).items_center().flex_shrink_0().child(heading(t!("Son eklenen"), text)));
            }
            for first in (0..n).step_by(2) {
                let mut row = h_flex().w_full().h(px(50.)).flex_shrink_0().gap(px(8.));
                for i in first..first + 2 {
                    let spot = if added { Spot::Rec(i) } else { Spot::Pin(i) };
                    if let Some(app) = self.suggestions.get(Some(spot)).cloned() {
                        row = row.child(self.suggestion(spot, app, pal, theme, cx));
                    } else {
                        row = row.child(div().flex_1());
                    }
                }
                list = list.child(row);
            }
        }
        let s = cx.global::<Settings>();
        if s.dock_search_history && !s.start_search_history.is_empty() {
            let rows = s.start_search_history.len().min(10).div_ceil(2);
            let h = page::HEAD_H + SEARCH_GAP + rows as f32 * SEARCH_ROW_H;
            list = list.child(div().mt(px(14.)).flex_shrink_0().child(self.recent_searches(h, pal, cx)));
        }
        list.into_any_element()
    }

    fn recent_searches(&self, height: f32, pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let text = pal.text().hsla();
        let secondary = pal.text_secondary().hsla();
        let hover = pal.hover_fill().hsla();
        let clear = rf_ui::a11y::button(div().id("clear-start-searches"), t!("Tümünü temizle")).cursor_pointer().px(px(8.)).py(px(4.)).rounded(px(6.))
            .text_size(px(12.)).text_color(secondary).hover(move |s| s.bg(hover).text_color(text))
            .child(t!("Tümünü temizle"))
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.live() { return; }
                crate::settings::update(cx, |s| s.start_search_history.clear());
                this.focus_field(window, cx);
                this.quiet();
            }));
        let header = h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between()
            .child(heading(t!("Son aramalar"), text)).child(clear);
        let mut list = v_flex().id("start-recent-searches").w_full().flex_1().min_h_0().overflow_y_scroll();
        for (row, pair) in cx.global::<Settings>().start_search_history.chunks(2).take(5).enumerate() {
            let mut line = h_flex().w_full().h(px(SEARCH_ROW_H)).flex_shrink_0().gap(px(8.));
            for (column, query) in pair.iter().enumerate() {
                let i = 2 * row + column;
                let repeat = query.clone();
                let remove = query.clone();
                let label = query.clone();
                let run = rf_ui::a11y::list_item(h_flex().id(("start-repeat", i)), query.clone(), false).flex_1().min_w_0().h_full().items_center().gap_2().px(px(8.))
                    .rounded(px(6.)).cursor_pointer().hover(move |s| s.bg(hover))
                    .child(Icon::new(L::Clock).size(icon::SM).text_color(secondary))
                    .child(div().min_w_0().truncate().child(query.clone()))
                    .tooltip(move |_, cx| rf_ui::tooltip::text(label.clone(), cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.live() { return; }
                        // Repeat the search using today's results. Never launch an old target on a history click.
                        this.input.update(cx, |s, cx| s.set_value(repeat.clone(), window, cx));
                        this.on_query_changed(cx);
                        this.focus_field(window, cx);
                        this.quiet();
                    }));
                let forget = rf_ui::a11y::button(h_flex().id(("start-forget", i)), format!("{}: {}", t!("Listeden kaldır"), query)).w(px(28.)).h(px(28.)).items_center().justify_center()
                    .rounded(px(6.)).cursor_pointer().hover(move |s| s.bg(hover))
                    .child(Icon::new(L::X).size(icon::XS).text_color(secondary))
                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Listeden kaldır"), cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.live() { return; }
                        crate::settings::update(cx, |s| s.start_search_history.retain(|q| q != &remove));
                        this.focus_field(window, cx);
                        this.quiet();
                    }));
                line = line.child(h_flex().flex_1().min_w_0().h_full().items_center().child(run).child(forget));
            }
            if pair.len() == 1 { line = line.child(div().flex_1()); }
            list = list.child(line);
        }
        v_flex().h(px(height)).pb(px(SEARCH_GAP)).flex_shrink_0().child(header).child(list)
    }

    pub(super) fn render_home(&mut self, pal: Palette, theme: ThemePalette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.apps_ready {
            let text = if self.apps_failed && !self.loading { t!("Uygulama listesi okunamadı. Yeniden denemek için paneli kapatıp açın.") } else { t!("Uygulamalar yükleniyor…") };
            return div().px(px(PAD)).text_color(pal.text_secondary().hsla()).child(text).into_any_element();
        }
        let secondary = pal.text_secondary().hsla();
        let text = pal.text().hsla();
        let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);

        // what the window's height pays for: the grid's rows, the recommended rows (the room of a section that has not been read yet is
        // kept, so that the grid does not grow when it arrives)
        let pins = self.pin_cells.len();
        let for_layout = if !self.recs_wanted {
            0
        } else if self.recs_loaded {
            self.recs.len()
        } else {
            page::REC_MAX
        };
        // (the window is taller than the panel by the gap and the island's row while the island's glass has grown into it: `grow_host.rs`)
        // (and a panel that has given up its own bottom row to the island's row has the height it had: the layout counts the row back in)
        let panel_h = f32::from(window.viewport_size().height) - crate::dock::grow_host::extra_bottom(cx) + crate::dock::grow_host::own_row_given_up(cx);
        let room = page::page_room(panel_h, self.notice.is_some());
        let s = cx.global::<Settings>();
        let count = if s.dock_search_history && !crate::dock::panel::separate_search(cx) { s.start_search_history.len() } else { 0 };
        let history = history_height(room, count, self.overview);
        let room = room - history;
        // (an app started while the panel is open widens the middle island: the panel is placed again with the width that is left, and its
        // tiles go by the same one)
        self.dims = super::dims(cx);
        let layout = if self.overview { page::overview_layout_in(self.dims, room, pins) } else { page::home_layout_in(self.dims, room, pins, for_layout) };
        self.layout = layout;
        self.grid_page = page::clamp_page(self.grid_page, layout.pages);
        if let Some(Spot::Rec(j)) = self.spot
            && j >= self.rec_shown()
        {
            self.spot = None;
        }

        // ---- the pinned grid: one page of it, rows of six tiles
        let range = page::page_range(self.grid_page, layout.per_page, pins);
        let shown: Vec<usize> = range.collect();
        let mut grid = v_flex().id("pins").relative().w_full().flex_shrink_0().h(px(layout.rows as f32 * page::TILE_H)).on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
            // (no page is turned under a tile that is held: its slots are those of the page it was picked up from)
            if this.layout.pages < 2 || !this.live() || this.drag_active() {
                return;
            }
            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
            let turn = this.wheel.feed(dy, crate::dock::backdrop::now_ms());
            if turn != 0 {
                let to = page::turned(this.grid_page, this.layout.pages, turn);
                if to != this.grid_page {
                    this.grid_page = to;
                    // (a cursor on a pin of the page that left would start an app that is not on the screen)
                    this.spot = page::spot_after_turn(this.spot);
                    cx.notify();
                }
            }
        }));
        if pins == 0 && !self.overview {
            grid = grid.child(div().h(px(44.)).flex().items_center().text_color(secondary).child(t!("Henüz sabitlenmiş uygulama yok. Bir uygulamaya sağ tıklayıp (ya da Menü tuşuna basıp) “Başlat'a sabitle”yi seçin.")));
        }
        // where the pointer is on the grid is known from its bounds of the last frame (a drag judges the slots by them)
        grid = grid.child(self.grid_probe());
        if let Some(held) = self.held_pin() {
            // A tile is held for a drag: the others stand at their own places, which slide when the held tile is carried over the grid
            // (the held tile itself is drawn by the panel, following the pointer), and the cell it would land in is marked quietly.
            let now = crate::dock::backdrop::now_ms();
            if self.sliding(now) {
                window.request_animation_frame();
            }
            // held on the middle of another tile: that tile is marked (the app goes into its folder); else the cell it would land in
            if let Some((col, row)) = self.onto_cell() {
                grid = grid.child(div().absolute().left(px(col * self.dims.cell + 6.0)).top(px(row * page::TILE_H + 4.0)).w(px(self.dims.cell - 12.0)).h(px(page::TILE_H - 8.0)).rounded(px(10.)).border_2().border_color(theme.accent).bg(hover));
            } else if let Some((col, row)) = self.landing_cell() {
                grid = grid.child(div().absolute().left(px(col * self.dims.cell)).top(px(row * page::TILE_H)).w(px(self.dims.cell)).h(px(page::TILE_H)).rounded(px(8.)).bg(hover));
            }
            for (local, &i) in shown.iter().enumerate() {
                if i == held {
                    continue;
                }
                let (col, row) = self.slide_cell(local, now);
                let Some(tile) = self.grid_tile(i, pal, theme, cx) else { continue };
                grid = grid.child(tile.absolute().left(px(col * self.dims.cell)).top(px(row * page::TILE_H)));
            }
        } else {
            for row in shown.chunks(self.dims.cols) {
                let mut line = h_flex().h(px(page::TILE_H)).flex_shrink_0();
                for &i in row {
                    let Some(tile) = self.grid_tile(i, pal, theme, cx) else { continue };
                    line = line.child(tile);
                }
                grid = grid.child(line);
            }
        }
        // the dots at the grid's right edge, in the padding: one for each page
        if layout.pages > 1 {
            let mut dots = v_flex().absolute().right(px(-(page::SIDE_PAD - 4.0))).top_0().h_full().justify_center();
            for p in 0..layout.pages {
                let on = p == self.grid_page;
                dots = dots.child(
                    rf_ui::a11y::option(div().id(("pins-page", p)), format!("{} {}", t!("Sabitlenenler"), p + 1), on)
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .child(div().size(px(6.)).rounded_full().bg(if on { text } else { secondary.opacity(0.45) }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.live() {
                                this.grid_page = p;
                                this.spot = page::spot_after_turn(this.spot);
                                cx.notify();
                            }
                        })),
                );
            }
            grid = grid.child(dots);
        }

        // ---- "Önerilenler"
        let recommended = (layout.rec_rows > 0).then(|| {
            let block = v_flex().w_full().mt(px(page::SECTION_GAP)).h(px(page::HEAD_H + layout.rec_rows as f32 * page::REC_ROW_H)).flex_shrink_0();
            if !self.recs_loaded {
                return block.into_any_element();
            }
            let shown_n = self.rec_shown();
            let entries: Vec<RecEntry> = self.recs.iter().take(shown_n).cloned().collect();
            let mut col = v_flex().w_full();
            for (r, pair) in entries.chunks(page::REC_COLS).enumerate() {
                let mut line = h_flex().h(px(page::REC_ROW_H)).w_full();
                for (c, entry) in pair.iter().enumerate() {
                    let j = r * page::REC_COLS + c;
                    let selected = self.spot == Some(Spot::Rec(j));
                    let icon = match &entry.pick.source {
                        Source::File(path) => self.picture(rec_key(path), IconSource::File(path.clone()), &entry.pick.name, 32.0, pal, cx),
                        Source::App(id) => self.app_picture(&AppEntry { id: id.clone(), name: entry.pick.name.clone() }, 32.0, pal, cx),
                    };
                    line = line.child(
                        rf_ui::a11y::option(h_flex().id(("rec", j)), entry.pick.name.clone(), selected)
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h(px(page::REC_ROW_H))
                            .px(px(8.))
                            .gap(px(12.))
                            .items_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
                            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                            .child(div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().child(icon))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_size(px(13.)).truncate().child(entry.pick.name.clone()))
                                    .child(div().text_size(px(12.)).text_color(secondary).truncate().child(entry.line.clone())),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                if this.click_allowed() {
                                    this.activate_rec(j, if ev.modifiers().control { How::ShowInFolder } else { How::Open }, cx)
                                }
                            }))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_rec_menu(j, ev.position, cx)))
                            // a press that moves is a real file drag (a file only: an app among the recommended has nothing to drop)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    if let Some(Source::File(path)) = this.recs.get(j).map(|e| e.pick.source.clone()) {
                                        this.drag_press(drag::Picked::Rec { path }, ev.position, None, cx);
                                    }
                                }),
                            ),
                    );
                }
                if pair.len() < page::REC_COLS {
                    line = line.child(div().flex_1());
                }
                col = col.child(line);
            }
            block.child(div().h(px(page::HEAD_H)).flex().items_center().child(heading(t!("Önerilenler"), text))).child(col).into_any_element()
        });

        // (an open folder stands over the page: the page fades out under it, so that the folder's glass shows the glass and not the tiles)
        let folder_open = self.folder.is_some();
        v_flex()
            .size_full()
            .px(px(PAD))
            .when(folder_open, |d| d.opacity(0.08))
            .when(history > 0.0, |d| d.child(self.recent_searches(history, pal, cx)))
            .when(!self.overview || pins > 0, |d| d
                .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Sabitlenenler"), text))
                    .when(!self.overview, |h| h.child(self.page_button("start-all", t!("Tümü"), false, pal, theme, cx, |this, window, cx| this.set_page(Page::All, window, cx)))))
                .child(grid))
            .children(recommended)
            .when(self.overview, |d| d.child(self.apps_section(pal, theme, true, pins > 0, cx)))
            .into_any_element()
    }

    // ------------------------------------------------------------------ the all-apps page

    pub(super) fn render_all(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        if !self.apps_ready {
            let text = if self.apps_failed && !self.loading { t!("Uygulama listesi okunamadı. Yeniden denemek için paneli kapatıp açın.") } else { t!("Uygulamalar yükleniyor…") };
            return div().px(px(PAD)).text_color(pal.text_secondary().hsla()).child(text).into_any_element();
        }
        div().size_full().flex().flex_col().px(px(PAD)).child(self.apps_section(pal, theme, false, false, cx)).into_any_element()
    }

    fn apps_section(&self, pal: Palette, theme: ThemePalette, overview: bool, after_pins: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.rows.len();
        let list = uniform_list(
            "start-all-apps",
            n,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let pal = super::super::panel::palette(cx);
                let theme = theme_of(pal);
                let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);
                let wanted: Vec<(usize, Row)> = range.filter_map(|r| this.rows.get(r).cloned().map(|row| (r, row))).collect();
                wanted
                    .into_iter()
                    .map(|(r, row)| match row {
                        Row::Header(h) => rf_ui::a11y::button(div().id(("start-header", r)), h.clone())
                            .h(px(ROW_H))
                            .flex()
                            .items_center()
                            .px(px(10.))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_secondary().hsla())
                            .child(h)
                            .rounded(px(6.))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.open_alphabet(window, cx)))
                            .into_any_element(),
                        Row::App(ai) => {
                            let Some(app) = this.apps.get(ai).cloned() else { return div().h(px(ROW_H)).into_any_element() };
                            let selected = this.cursor == Some(Cursor::App(ai));
                            let icon = this.app_picture(&app, 24.0, pal, cx);
                            let (a1, a2, a3) = (app.clone(), app.clone(), app.clone());
                            rf_ui::a11y::option(h_flex().id(("start-app", r)), app.name.clone(), selected)
                                .relative()
                                .h(px(ROW_H))
                                .px(px(10.))
                                .gap_3()
                                .items_center()
                                .rounded(px(8.))
                                .cursor_pointer()
                                .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
                                .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                                .child(icon)
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(app.name.clone()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.click_allowed() {
                                        this.launch_app(a1.clone(), cx)
                                    }
                                }))
                                // a press that moves picks the app up (to the dock, or out of the panel as a shortcut)
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.drag_press(drag::Picked::Listed { app: a3.clone() }, ev.position, None, cx)))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx)))
                                .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .min_h_0();

        let button = if overview {
            self.page_button("start-index", "A–Z", false, pal, theme, cx, |this, window, cx| this.open_alphabet(window, cx))
        } else {
            self.page_button("start-back", t!("Geri"), true, pal, theme, cx, |this, window, cx| this.set_page(Page::Home, window, cx))
        };
        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .when(after_pins, |d| d.mt(px(page::SECTION_GAP)))
            .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Tüm uygulamalar"), pal.text().hsla())).child(button))
            .child(div().h(px(8.)).flex_shrink_0())
            .child(v_flex().relative().flex_1().min_h_0()
                .child(list)
                .when(cx.global::<crate::settings::Settings>().show_scrollbar, |d| {
                    d.child(Scrollbar::list("start-apps-scrollbar", &self.list_scroll, crate::folder_view::scrollbar_mode()))
                }))
            .child(div().h(px(12.)).flex_shrink_0())
    }

    pub(super) fn render_alphabet(&self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let (hover, text, secondary) = (pal.hover_fill().hsla(), pal.text().hsla(), pal.text_secondary().hsla());
        let cells = startlist::jump_index(&self.rows, self.turkish);
        let mut grid = v_flex().items_center().w_full().py(px(16.));
        for (line, items) in cells.chunks(INDEX_COLS).enumerate() {
            let mut row = h_flex().w(px(44. * INDEX_COLS as f32)).flex_shrink_0();
            for (column, &(label, target)) in items.iter().enumerate() {
                let i = line * INDEX_COLS + column;
                let cell = div().id(("start-index-cell", i)).size(px(44.)).flex().items_center().justify_center().rounded(px(6.));
                row = row.child(if let Some(target) = target {
                    rf_ui::a11y::option(cell, label.to_string(), self.alphabet == Some(i)).text_color(text).cursor_pointer().hover(move |s| s.bg(hover))
                        .when(self.alphabet == Some(i), |d| d.bg(theme.selection))
                        .child(label.to_string())
                        .on_click(cx.listener(move |this, _, window, cx| this.jump_to_header(target, window, cx)))
                } else {
                    cell.text_color(secondary.opacity(0.55)).child(label.to_string())
                });
            }
            grid = grid.child(row);
        }
        v_flex().size_full().px(px(PAD))
            .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Tüm uygulamalar"), text))
                .child(self.page_button("start-index-back", t!("Geri"), true, pal, theme, cx, |this, window, cx| this.close_alphabet(window, cx))))
            .child(div().id("start-alphabet").flex_1().min_h_0().overflow_y_scroll().child(grid))
            .into_any_element()
    }

    // ------------------------------------------------------------------ the bottom row

    /// The bottom row: the account picture and name at the left, the gear (Windows' Settings) and the power button at the right. (While
    /// the island's glass has grown into the panel the panel has no bottom row of its own: the island's row is the glass's, and the same
    /// three stand in a header at the top of the panel, `start_row.rs`.)
    pub(super) fn render_footer(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let (settings_focus, power_focus) = (self.settings_focus.clone(), self.power_focus.clone());
        let power_on = self.power != PowerMenu::Closed;
        let gear = self.row_button("start-settings", L::Settings, false, &settings_focus, t!("Ayarlar"), 36.0, 18.0, 8.0, pal, theme).on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)));
        let power = self.row_button("start-power", L::Power, power_on, &power_focus, t!("Güç"), 36.0, 18.0, 8.0, pal, theme).on_click(cx.listener(|this, _, _, cx| this.toggle_power(cx)));
        h_flex().h(px(BOTTOM_H)).flex_shrink_0().px(px(PAD)).gap_2().items_center().child(self.account(AVATAR, 14.0, 12.0, pal)).child(gear).child(power)
    }
}

#[cfg(test)]
mod tests {
    use super::{AVATAR, Words, avatar_px, keep_icon_on_hide, rec_key, rec_line};
    use rf_win::dock::startrecent::When;
    use rf_win::toasts::Ago;

    fn tr_tr(s: &'static str) -> &'static str {
        s
    }

    fn tr_en(s: &'static str) -> &'static str {
        crate::i18n_en::EN.iter().find(|(k, _)| *k == s).map(|(_, v)| *v).unwrap_or_else(|| panic!("no English pair for {s:?}"))
    }

    const TR: Words = Words { tr: tr_tr, pct: |p| format!("%{p}") };
    const EN: Words = Words { tr: tr_en, pct: |p| format!("{p}%") };

    #[test]
    fn the_second_line_of_a_recommended_entry_is_said_in_both_languages() {
        let say = |w, lang: Words| rec_line(w, "12.11.2026", lang);
        assert_eq!(say(When::Ago(Ago::Now), TR), "Az önce");
        assert_eq!(say(When::Ago(Ago::Now), EN), "Just now");
        assert_eq!(say(When::Ago(Ago::Yesterday), TR), "dün");
        assert_eq!(say(When::Ago(Ago::Yesterday), EN), "yesterday");
        assert_eq!(say(When::Ago(Ago::Date), TR), "12.11.2026");
        assert_eq!(say(When::Ago(Ago::Date), EN), "12.11.2026", "the date is already in the user's own format");
        assert_eq!(say(When::Added, TR), "Son eklenen");
        assert_eq!(say(When::Added, EN), "Recently added");
    }

    /// The counted lines are the file list's own "… ago" texts, because the place of the number and of "ago" is the language's: the
    /// translated words in the Turkish order said "5 Min. her" in German and "5 د منذ" in Arabic.
    #[test]
    fn a_counted_line_puts_the_number_where_the_language_does() {
        let mut wrong = Vec::new();
        for (code, ago, want) in [
            ("tr", Ago::Minutes(5), "5 dakika önce"),
            ("tr", Ago::Hours(3), "3 saat önce"),
            ("en", Ago::Minutes(5), "5 min ago"),
            ("en", Ago::Hours(3), "3 h ago"),
            ("ar", Ago::Minutes(1), "منذ دقيقة"),
            ("ar", Ago::Minutes(5), "منذ 5 دقائق"),
            ("ar", Ago::Hours(2), "منذ ساعتين"),
            ("ar", Ago::Hours(15), "منذ 15 ساعة"),
            ("de-DE", Ago::Minutes(5), "vor 5 Min."),
            ("fr-FR", Ago::Hours(3), "il y a 3 h"),
            ("he-IL", Ago::Minutes(5), "לפני 5 דק׳"),
            ("ja-JP", Ago::Minutes(5), "5 分前"),
        ] {
            crate::i18n::set(crate::i18n::Lang::from_code(code));
            let got = rec_line(When::Ago(ago), "12.11.2026", Words::current());
            if got != want {
                wrong.push(format!("{code} {ago:?}: {got:?}, not {want:?}"));
            }
        }
        crate::i18n::set(crate::i18n::Lang::Tr);
        assert!(wrong.is_empty(), "the Start panel's counted lines:\n{}", wrong.join("\n"));
    }

    #[test]
    fn the_panels_words_have_english_pairs() {
        for key in ["Önerilenler", "Tümü", "Geri", "Sabitlenenler", "Tüm uygulamalar", "Son eklenen", "Az önce", "dk", "sa", "dün", "Başlat'ta önerilenler"] {
            assert!(crate::i18n_en::EN.iter().any(|(k, _)| *k == key), "no English pair for {key:?}");
        }
    }

    #[test]
    fn the_account_picture_is_asked_for_at_the_size_it_is_drawn() {
        assert_eq!(AVATAR, 28.0);
        assert_eq!(avatar_px(1.0), 28);
        assert_eq!(avatar_px(1.5), 42);
        assert_eq!(avatar_px(2.0), 56);
        assert_eq!(avatar_px(0.0), 28, "a scale that was not read is 100 %");
    }

    #[test]
    fn search_home_ignores_stale_ids_and_ambiguous_shortcuts() {
        use super::{AppEntry, Suggestions, FieldAt, Move, Spot};
        let apps: Vec<_> = ["Alpha", "Beta", "One", "Twin", "Twin", "Gamma"].iter().enumerate()
            .map(|(i, name)| AppEntry { id: i.to_string(), name: name.to_string() }).collect();
        let used = vec![(1, "0".into()), (3, "1".into()), (4, "stale".into()), (2, "2".into())];
        let links = vec![(5, "gamma".into()), (7, "Beta".into()), (8, "Twin".into())];
        let view = Suggestions::select(&apps, used, links);
        assert_eq!(view.recent, [apps[1].clone(), apps[2].clone(), apps[0].clone()]);
        assert_eq!(view.added, [apps[5].clone()]);
        let last = view.step(None, Move::Up, FieldAt::Bottom);
        assert_eq!(last, Some(Spot::Rec(0)));
        assert_eq!(view.row(last), Some(4));
        assert_eq!(view.get(last), Some(&apps[5]));
        assert_eq!(view.step(last, Move::Up, FieldAt::Bottom), Some(Spot::Pin(2)));
        assert_eq!(view.step(None, Move::Down, FieldAt::Top), Some(Spot::Pin(0)));
        assert!(Suggestions::default().step(None, Move::Down, FieldAt::Top).is_none());
    }

    #[test]
    fn recent_searches_leave_room_for_the_pins_and_take_no_room_when_empty() {
        use super::{history_height, page};
        assert_eq!(history_height(720., 0, false), 0.);
        assert_eq!(history_height(200., 10, false), 0.);
        assert!(history_height(720., 1, false) > 0.);
        assert_eq!(history_height(720., 4, false), history_height(720., 10, false));
        for room in [380., 480., 600., 720.] {
            let history = history_height(room, 10, false);
            assert!(page::home_layout(room - history, 20, 6).height() + history <= room);
        }
    }

    #[test]
    fn start_searches_are_opt_in_and_separate_from_file_searches() {
        use crate::settings::Settings;
        let mut s = Settings::parse_lenient_pub("search_history = ['folder']").unwrap();
        assert!(!s.dock_search_history && s.start_search_history.is_empty());
        s.dock_search_history = true;
        for i in 0..12 {
            crate::workspace::remember_search(&mut s.start_search_history, &format!("app{i}"));
        }
        crate::workspace::remember_search(&mut s.start_search_history, " APP5 ");
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert!(back.dock_search_history);
        assert_eq!(back.search_history, ["folder"]);
        assert_eq!(back.start_search_history.len(), 10);
        assert_eq!(back.start_search_history[0], "APP5");
        assert_eq!(back.start_search_history[1], "app11");
    }

    #[test]
    fn the_recommended_section_is_on_by_default_and_a_file_from_before_it_reads_as_on() {
        use crate::settings::Settings;
        assert!(Settings::default().dock_start_recommended);
        assert!(Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_start_recommended);
        let off = Settings { dock_start_recommended: false, ..Default::default() };
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&off).unwrap()).unwrap();
        assert!(!back.dock_start_recommended, "off survives a save and a load");
        assert!(Settings::parse_lenient_pub("dock_start_recommended = 3\n").unwrap().dock_start_recommended, "a wrong value falls back to the default");
    }

    #[test]
    fn the_start_overview_is_opt_in() {
        use crate::settings::Settings;
        assert!(!Settings::default().dock_start_app_overview);
        assert!(!Settings::parse_lenient_pub("dock_start_recommended = true\n").unwrap().dock_start_app_overview);
        assert!(Settings::parse_lenient_pub("dock_start_app_overview = true\n").unwrap().dock_start_app_overview);
        // the panel's size: 100 % unless chosen, kept through a save and a load
        assert_eq!(Settings::default().dock_start_size, 100);
        assert_eq!(Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_start_size, 100);
        assert_eq!(Settings::parse_lenient_pub("dock_start_size = 130\n").unwrap().dock_start_size, 130);
    }

    #[test]
    fn a_hidden_panel_keeps_the_apps_and_the_current_recommendations_pictures_only() {
        let key = |p: &str| rec_key(std::path::Path::new(p));
        let now: std::collections::HashSet<String> = [key(r"C:\a\New.docx")].into_iter().collect();
        assert!(keep_icon_on_hide("app:x", &now));
        assert!(keep_icon_on_hide(&key(r"c:\A\new.DOCX"), &now), "the key is case-insensitive like the path");
        assert!(!keep_icon_on_hide(&key(r"C:\a\Old.docx"), &now), "a document that is no longer recommended is let go");
        assert!(!keep_icon_on_hide(r"file:c:\found.txt", &now), "a found file's picture is let go as before");
    }
}
