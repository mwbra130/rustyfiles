//! All focus is drawn. The native keyboard focus stays in the document.

use std::sync::Arc;
use std::time::Instant;

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_ui::look::Popup;
use rf_ui::scrollbar::vertical_indicator;
use rf_ui::tokens::{BORDER, icon, input, radius, space, typography};
use rf_ui::tooltip;
use rf_win::dock::panel;
use rf_win::winkey::ClipKey;
use rf_win::inputlang::search::{Layout as Keyboard, Stroke};
use super::query::Query;

use super::data::Index;
use super::grid::{CELL, FOOT, Grid, HEAD, PAD, SEARCH, STRIP, TITLE};
use super::history::worker::History;
use super::host;
use super::tabs::{Tab, TextGrid};
use super::grid::Layout;
mod clipboard;
mod text;
use clipboard::Clipboard;
use crate::glass_watch::{self, PopupGlass};
use crate::theme::Palette;
use crate::t;

fn categories(recent: bool) -> Vec<(L, &'static str)> {
    let mut groups = vec![
        (L::FaceGrinning, t!("Yüzler ve duygular")),
        (L::Users, t!("İnsanlar ve vücut")),
        (L::PawPrint, t!("Hayvanlar ve doğa")),
        (L::Coffee, t!("Yiyecek ve içecek")),
        (L::Plane, t!("Seyahat ve yerler")),
        (L::Trophy, t!("Etkinlikler")),
        (L::Lightbulb, t!("Nesneler")),
        (L::Heart, t!("Simgeler")),
        (L::Flag, t!("Bayraklar")),
    ];
    if recent {
        groups.insert(0, (L::Clock, t!("Son kullanılanlar")));
    }
    groups
}

fn tones() -> [(&'static str, &'static str); 6] {
    [
        ("👋", t!("Varsayılan")),
        ("👋🏻", t!("Açık cilt tonu")),
        ("👋🏼", t!("Orta açık cilt tonu")),
        ("👋🏽", t!("Orta cilt tonu")),
        ("👋🏾", t!("Orta koyu cilt tonu")),
        ("👋🏿", t!("Koyu cilt tonu")),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum Preview {
    Cell(usize),
    Category(usize),
    Clear,
    ClearRecent,
    Tone,
    Sample(u8),
    Empty,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Tabs,
    Field,
    Action,
    Tone,
    Picker(u8),
    ClearRecent,
    Grid,
}

impl Focus {
    fn cycle(self, back: bool, searching: bool, cells: bool, recent: bool) -> Self {
        use Focus::*;
        let mut stops = if searching { vec![Tabs, Field, Action, Tone] } else { vec![Tabs, Field, Tone, Action] };
        if recent { stops.push(ClearRecent); }
        if cells { stops.push(Grid); }
        let here = if matches!(self, Picker(_)) { Tone } else { self };
        let pos = stops.iter().position(|&f| f == here).unwrap_or(0);
        let step = if back { stops.len() - 1 } else { 1 };
        stops[(pos + step) % stops.len()]
    }
}

struct Content {
    index: Arc<Index>,
    grid: Grid,
    browse: Option<Grid>,
    focus: Focus,
    tone: u8,
    keyboard: Keyboard,
    query: Query,
    generation: u64,
    hover: Option<Preview>,
    opening: bool,
}

impl Content {
    fn choice(&self, pos: usize) -> usize {
        self.grid.choice(&self.index, pos, self.tone)
    }

    fn toggle_picker(&mut self) {
        self.focus = if matches!(self.focus, Focus::Picker(_)) { Focus::Tone } else { Focus::Picker(self.tone) };
        self.grid.strip = false;
        self.hover = None;
        self.query.accent = None;
        self.query.waiting.clear();
    }
}

struct Pages {
    generation: u64,
    layout: Layout,
    tab: Tab,
    tabs: bool,
    loading: bool,
    opening: bool,
    since: Instant,
    kaomoji: TextGrid,
    symbols: TextGrid,
    clipboard: Clipboard,
    preview: Option<usize>,
}

pub(super) struct Panel {
    pages: Option<Pages>,
    note: Option<&'static str>,
    surface: Popup,
    content: Option<Content>,
    glass: Option<PopupGlass>,
    watch: Option<Task<()>>,
}

impl Panel {
    pub fn new(surface: Popup) -> Self {
        Self { surface, pages: None, note: None, content: None, glass: None, watch: None }
    }

    fn attach(&mut self, hwnd: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.surface.glass() && self.glass.is_none() {
            self.glass = Some(PopupGlass::start_dock_panel(hwnd, Palette::for_window(window).dark));
            self.watch = Some(glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        }
    }

    pub fn note(&mut self, note: &'static str, hwnd: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.attach(hwnd, window, cx);
        self.note = Some(note);
        cx.notify();
    }

    pub fn show(&mut self, layout: Layout, tab: Tab, ready: Option<host::Ready>, generation: u64, hwnd: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.attach(hwnd, window, cx);
        self.pages = Some(Pages {
            generation, layout, tab, tabs: false, loading: true, opening: true, since: Instant::now(),
            kaomoji: TextGrid::new(layout, true), symbols: TextGrid::new(layout, false),
            clipboard: Clipboard::new(layout, cx), preview: None,
        });
        if ready.is_some() { self.loaded(ready, cx); }
        if tab == Tab::Clipboard { self.refresh_clipboard(cx); }
        cx.notify();
    }

    pub fn loading(&self) -> bool {
        self.pages.as_ref().is_some_and(|p| p.loading)
    }

    pub fn loaded(&mut self, ready: Option<host::Ready>, cx: &mut Context<Self>) {
        let Some(p) = &mut self.pages else { return };
        p.loading = false;
        self.content = ready.map(|(index, mut grid, tone, keyboard)| {
            if grid.layout != p.layout { grid.resize(p.layout); }
            Content {
                index, grid, tone, generation: p.generation, keyboard, browse: None, query: Query::default(),
                focus: Focus::Field, hover: None, opening: true,
            }
        });
        cx.notify();
    }

    pub fn select(&mut self, tab: Tab, keyboard: bool, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.pages.as_mut().filter(|p| p.opening) else { return false };
        if !host::switch(p.generation, tab, keyboard, cx) { return false; }
        if let Some(c) = &mut self.content {
            c.query.accent = None;
            c.query.waiting.clear();
            c.grid.strip = false;
            c.focus = if keyboard { Focus::Tabs } else { Focus::Field };
            c.hover = None;
        }
        p.tab = tab;
        p.tabs = keyboard;
        p.preview = None;
        p.kaomoji.grid.strip = false;
        p.symbols.grid.strip = false;
        if tab == Tab::Clipboard {
            p.clipboard.enter();
            self.refresh_clipboard(cx);
        }
        cx.notify();
        true
    }

    pub fn resize(&mut self, layout: super::grid::Layout, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.pages {
            p.layout = layout;
            p.kaomoji.resize(layout);
            p.symbols.resize(layout);
            p.clipboard.resize(layout);
            p.preview = None;
            cx.notify();
        }
        if let Some(c) = &mut self.content {
            c.grid.resize(layout);
            if let Some(browse) = &mut c.browse {
                browse.resize(layout);
            }
            c.hover = None;
            cx.notify();
        }
    }

    pub fn closing(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.content.as_mut() {
            c.opening = false;
        }
        if let Some(p) = &mut self.pages {
            p.opening = false;
            p.since = Instant::now();
            cx.notify();
        }
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.watch = None;
        self.glass = None;
        self.pages = None;
        self.note = None;
        self.content = None;
        cx.notify();
    }

    fn preview(&mut self, item: Preview, on: bool, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut() else { return };
        if on != (c.hover == Some(item)) {
            c.hover = on.then_some(item);
            cx.notify();
        }
    }

    fn choose(&self, id: usize, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_ref().filter(|c| c.opening) else { return };
        let generation = c.generation;
        let text = c.index.entries()[id].sequence.to_string();
        cx.defer(move |cx| host::choose(generation, Tab::Emoji, host::Choice::Text(text, Some(id)), cx));
    }

    fn set_tone(&mut self, tone: u8, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut().filter(|c| c.opening && matches!(c.focus, Focus::Picker(_))) else { return };
        c.tone = tone;
        c.toggle_picker();
        cx.global::<History>().tone(tone);
        cx.notify();
    }

    fn clear_recent(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut().filter(|c| c.opening && c.grid.has_recent()) else { return };
        c.grid.clear_recent();
        c.grid.strip = false;
        c.focus = Focus::Grid;
        c.hover = None;
        c.query.edited();
        cx.global::<History>().clear();
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut() else { return };
        c.query.text.clear();
        c.query.accent = None;
        self.edited(cx);
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut() else { return };
        c.focus = Focus::Field;
        c.hover = None;
        c.query.edited();
        c.grid.strip = false;
        if c.query.text.is_empty() {
            if let Some(grid) = c.browse.take() {
                c.grid = grid;
            }
        } else {
            // Remove the previous choices before the next frame, including their mouse targets.
            let empty = Grid::results(c.grid.layout, Vec::new());
            let old = std::mem::replace(&mut c.grid, empty);
            c.browse.get_or_insert(old);
            if !c.query.running {
                self.scan(cx);
            }
        }
        cx.notify();
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut() else { return };
        let (generation, revision) = (c.generation, c.query.revision);
        let (index, query) = (c.index.clone(), c.query.text.clone());
        c.query.running = true;
        cx.spawn(async move |this, cx| {
            let ids = cx.background_executor().spawn(async move { super::search::find(&index, &query) }).await;
            let _ = this.update(cx, |panel, cx| {
                let Some(c) = panel.content.as_mut() else { return };
                if !c.opening || generation != c.generation || c.index.code != rf_i18n::active().code() {
                    return;
                }
                c.query.running = false;
                if !c.query.accepts(revision) {
                    // Only the newest edit needs another scan, however many arrived during this one.
                    if !c.query.text.is_empty() {
                        panel.scan(cx);
                    }
                    return;
                }
                c.grid = Grid::results(c.grid.layout, ids);
                for key in std::mem::take(&mut c.query.waiting) {
                    panel.navigate(key, cx);
                    if key == ClipKey::Enter {
                        break;
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    pub fn input(&mut self, keyboard: Option<Keyboard>, stroke: Stroke, cx: &mut Context<Self>) {
        let Some(p) = self.pages.as_mut().filter(|p| p.opening) else { return };
        let generation = p.generation;
        p.preview = None;
        if p.tabs && let Stroke::Nav(key) = &stroke {
            let key = *key;
            let rtl = rf_i18n::active().is_rtl();
            let mut next = p.tab.step(key, rtl);
            if next == Tab::Emoji && self.content.is_none() {
                next = next.step(key, rtl);
                if next == Tab::Emoji { next = Tab::Kaomoji; }
            }
            if next != p.tab {
                self.select(next, true, cx);
                return;
            }
            if matches!(key, ClipKey::Down | ClipKey::Enter) {
                p.tabs = false;
                if let Some(c) = &mut self.content { c.focus = Focus::Field; }
                p.clipboard.enter();
                cx.notify();
                return;
            }
            if !matches!(key, ClipKey::Tab | ClipKey::Esc) { return; }
        }
        if p.tab != Tab::Emoji {
            if matches!(stroke, Stroke::Nav(ClipKey::Esc)) {
                cx.defer(move |cx| host::dismiss(generation, cx));
            } else if p.tab == Tab::Clipboard {
                self.clip_key(stroke, cx);
            } else {
                self.text_key(stroke, cx);
            }
            return;
        }
        let Some(c) = self.content.as_mut().filter(|c| c.opening) else { return };
        if let Some(keyboard) = keyboard && c.keyboard != keyboard {
            c.query.accent = None;
            c.keyboard = keyboard;
        }
        c.hover = None;
        match stroke {
            Stroke::Ignore => {}
            Stroke::Dead(accent) => {
                c.focus = Focus::Field;
                c.grid.strip = false;
                if let Some(previous) = c.query.accent.replace(accent) {
                    c.query.text.push(previous);
                    self.edited(cx);
                }
            }
            Stroke::Text(text) => {
                c.query.append(&text);
                self.edited(cx);
            }
            Stroke::Backspace => {
                if matches!(c.focus, Focus::Picker(_)) { c.focus = Focus::Field; }
                if c.query.backspace() {
                    self.edited(cx);
                }
            }
            Stroke::Nav(ClipKey::Esc) => {
                if matches!(c.focus, Focus::Picker(_)) {
                    c.toggle_picker();
                } else if c.query.text.is_empty() && c.query.accent.is_none() {
                    cx.defer(move |cx| host::dismiss(generation, cx));
                } else {
                    self.clear(cx);
                }
            }
            Stroke::Nav(ClipKey::Tab) | Stroke::BackTab => {
                c.query.accent = None;
                c.query.waiting.clear();
                let clear_recent = c.grid.has_recent() && c.grid.scroll == 0.;
                c.focus = c.focus.cycle(matches!(stroke, Stroke::BackTab), c.browse.is_some(), !c.grid.ids.is_empty(), clear_recent);
                c.grid.strip = c.focus == Focus::Action && c.browse.is_none();
            }
            Stroke::Nav(ClipKey::Enter) if c.focus == Focus::Tone => c.toggle_picker(),
            Stroke::Nav(ClipKey::Enter) if c.focus == Focus::ClearRecent => self.clear_recent(cx),
            Stroke::Nav(ClipKey::Enter) if c.focus == Focus::Action && c.browse.is_some() => self.clear(cx),
            Stroke::Nav(key) => {
                c.query.accent = None;
                if let Focus::Picker(tone) = c.focus {
                    if key == ClipKey::Enter {
                        self.set_tone(tone, cx);
                    } else {
                        c.focus = Focus::Picker(move_tone(tone, key, rf_i18n::active().is_rtl()));
                    }
                } else if c.query.running && c.browse.is_some() {
                    c.query.waiting.push(key);
                } else {
                    self.navigate(key, cx);
                }
            }
        }
        self.sync_focus();
        cx.notify();
    }

    fn sync_focus(&mut self) {
        if let Some(p) = &mut self.pages && p.tab == Tab::Emoji && let Some(c) = &self.content {
            p.tabs = c.focus == Focus::Tabs;
        }
    }

    fn navigate(&mut self, key: ClipKey, cx: &mut Context<Self>) {
        let Some(c) = self.content.as_mut() else { return };
        if c.grid.ids.is_empty() {
            return;
        }
        if key == ClipKey::Enter && !c.grid.strip {
            let id = c.choice(c.grid.selected);
            self.choose(id, cx);
            return;
        }
        let key = match (rf_i18n::active().is_rtl(), key) {
            (true, ClipKey::Left) => ClipKey::Right,
            (true, ClipKey::Right) => ClipKey::Left,
            _ => key,
        };
        c.grid.navigate(key);
        c.focus = if c.grid.strip { Focus::Action } else { Focus::Grid };
    }
}

fn move_tone(tone: u8, key: ClipKey, rtl: bool) -> u8 {
    use ClipKey::*;
    match key {
        Home | PageUp => 0,
        End | PageDown => 5,
        Left | Right if (key == Left) != rtl => tone.saturating_sub(1),
        Up => tone.saturating_sub(1),
        Left | Right | Down => (tone + 1).min(5),
        _ => tone,
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_focus();
        let p = Palette::for_window(window);
        let fill = if self.glass.as_ref().is_some_and(PopupGlass::fallback) {
            // A flat dock needs its solid fallback even when the menu material is glass.
            glass_watch::dock_panel_fill(p.dark, true)
        } else {
            p.popup_fill(self.surface, self.glass.as_ref())
        };
        let rem = px(crate::settings::text_rem());
        if window.rem_size() != rem { window.set_rem_size(rem); }
        let font = cx.global::<rf_ui::Theme>().font_family.clone();
        let text = typography::BODY.size.to_pixels(rem);
        let root = div().size_full().bg(fill).overflow_hidden().font_family(font.clone()).text_size(text).text_color(p.text);
        if let Some(note) = self.note {
            let line = if note == "elevated" { t!("Kopyalandı. Bu pencere yönetici olarak çalışıyor, Ctrl+V'ye kendiniz basın.") }
                else { t!("Kopyalandı. Yapıştırmak için Ctrl+V'ye basın.") };
            return root.flex().items_center().px(space::LG).child(line).into_any_element();
        }
        let Some(pages) = &self.pages else { return div().into_any_element() };
        let generation = pages.generation;
        let frame = panel::frame(pages.since.elapsed().as_millis() as u32, pages.opening, crate::settings::animations());
        if !frame.done { window.request_animation_frame(); }
        let mut header = h_flex().w_full().h(px(HEAD)).flex_none().items_center().gap(space::XXS);
        let close_side = px(30.);
        let available = pages.layout.width - 2. * PAD - f32::from(close_side + space::XXS.to_pixels(rem) * 4.);
        let widths = Tab::ALL.map(|tab| measure(tab.label(), text, &font, window) + 14.);
        let total = widths.iter().sum::<f32>();
        let icons = total > available;
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            let selected = pages.tab == tab;
            let enabled = tab != Tab::Emoji || self.content.is_some();
            let label = if enabled { tab.label() } else if pages.loading { t!("Emoji yükleniyor…") } else { t!("Emoji kullanılamıyor") };
            let width = if icons { available / 4. } else { widths[i] + (available - total) / 4. };
            let button = div().id(("panel-tab", i)).relative().h(px(34.)).w(px(width)).flex_none()
                .flex().items_center().justify_center().rounded(radius::MEDIUM)
                .text_color(if selected { p.text } else { p.text_secondary })
                .when(selected, |d| d.font_weight(FontWeight::MEDIUM)
                    .child(div().absolute().bottom(px(1.)).w(px(20.)).h(px(2.)).rounded(radius::PILL).bg(p.accent)))
                .when(selected && pages.tabs, |d| d.border_2().border_color(p.accent).bg(p.selection))
                .when(!enabled, |d| d.opacity(0.55))
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.pages.as_ref().is_some_and(|p| p.generation == generation) { v.select(tab, false, cx); }
                    })))
                .tooltip(move |_, cx| tooltip::label(label, cx));
            header = header.child(if !icons {
                button.child(div().truncate().child(tab.label()))
            } else if tab == Tab::Kaomoji || tab == Tab::Symbols {
                button.child(if tab == Tab::Kaomoji { "ツ" } else { "Ω" })
            } else {
                button.child(Icon::new(if tab == Tab::Emoji { L::FaceGrinning } else { L::ClipboardPaste })
                    .size(icon::LG).text_color(if selected { p.accent } else { p.text_secondary }))
            });
        }
        let close = div().id("emoji-close").size(close_side).flex_none().flex().items_center().justify_center()
            .rounded(radius::MEDIUM).cursor_pointer().hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
            .child(Icon::new(L::X).size(icon::MD).text_color(p.text_secondary))
            .tooltip(|_, cx| tooltip::label(t!("Kapat"), cx))
            .on_click(cx.listener(move |_, _, _, cx| cx.defer(move |cx| host::dismiss(generation, cx))));
        let body = v_flex().size_full().p(px(PAD)).opacity(frame.opacity).mt(px(frame.drop_px)).child(header.child(close));
        let page = match pages.tab {
            Tab::Emoji => self.emoji(p, cx),
            Tab::Kaomoji | Tab::Symbols => self.text_page(pages, &p, window, cx),
            Tab::Clipboard => self.clip_page(pages, &p, cx),
        };
        root.child(body.child(page)).into_any_element()
    }
}

fn measure(label: &str, size: Pixels, font: &SharedString, window: &Window) -> f32 {
    let mut run = window.text_style().to_run(label.len());
    run.font.family = font.clone();
    run.font.weight = FontWeight::MEDIUM;
    window.text_system().shape_line(label.to_owned().into(), size, &[run], None).width.into()
}

impl Panel {
    fn emoji(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(c) = &self.content else { return div().into_any_element() };
        let generation = c.generation;
        let grid = &c.grid;
        let l = grid.layout;
        let groups = categories(grid.has_recent());
        let tones = tones();
        let picking = matches!(c.focus, Focus::Picker(_));
        let active = grid.active();
        let searching = c.browse.is_some();
        let typing = c.focus == Focus::Field;
        let revision = c.query.revision;
        // The keyboard hook supplies strokes while the document keeps native focus.
        let mut field = h_flex().id("emoji-field").flex_1().min_w_0().h(input::FORM_HEIGHT).items_center().pl(input::FIELD_X).pr(space::XXS)
            .gap(space::SM).bg(p.address_bg).rounded(radius::MEDIUM).border(BORDER).border_color(if typing { p.accent } else { p.border })
            .on_mouse_down(MouseButton::Left, cx.listener(|v, _, _, cx| {
                if let Some(c) = &mut v.content {
                    c.focus = Focus::Field;
                    c.grid.strip = false;
                    c.hover = None;
                    cx.notify();
                }
            }))
            .child(Icon::new(L::Search).size(icon::MD).text_color(if typing { p.accent } else { p.text_secondary }));
        let mut line = h_flex().flex_1().min_w_0().items_center().overflow_hidden().whitespace_nowrap();
        let caret = div().w(BORDER).h(px(16.)).flex_none().bg(p.accent);
        if !searching && c.query.accent.is_none() {
            let prompt = if c.keyboard.ime { t!("Doğrudan yazın veya İngilizce arayın") } else { t!("Emoji ara") };
            line = line.when(typing, |d| d.child(caret))
                .child(div().truncate().text_color(p.text_secondary).child(prompt));
        } else {
            // A right-aligned inner row grows from the left until its text overflows the field.
            let mut value = c.query.text.clone();
            if let Some(accent) = c.query.accent {
                value.push(accent);
            }
            line = line.child(h_flex().min_w_0().justify_end().items_center().overflow_hidden()
                .child(div().flex_none().child(value)).when(typing, |d| d.child(caret)));
        }
        field = field.child(line);
        if searching {
            field = field.child(div().id("emoji-clear").size(px(28.)).flex_none().flex().items_center().justify_center()
                .rounded(radius::SMALL).cursor_pointer().hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                .when(c.focus == Focus::Action, |d| d.border_2().border_color(p.accent))
                .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                .on_hover(cx.listener(|v, on: &bool, _, cx| v.preview(Preview::Clear, *on, cx)))
                .on_click(cx.listener(|v, _, _, cx| v.clear(cx))));
        }
        let tone = div().id("emoji-tone").size(input::FORM_HEIGHT).flex_none().flex().items_center().justify_center()
            .rounded(radius::MEDIUM).bg(if picking { p.selection } else { p.address_bg }).cursor_pointer()
            .when(c.focus == Focus::Tone, |d| d.border_2().border_color(p.accent))
            .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
            .child(div().font_family("Segoe UI Emoji").text_size(px(19.)).child(tones[c.tone as usize].0))
            .on_hover(cx.listener(|v, on: &bool, _, cx| v.preview(Preview::Tone, *on, cx)))
            .on_click(cx.listener(|v, _, _, cx| {
                if let Some(c) = v.content.as_mut().filter(|c| c.opening) {
                    c.toggle_picker();
                    cx.notify();
                }
            }));
        let search = h_flex().w_full().h(px(SEARCH)).flex_none().items_center().px(space::XS).gap(space::SM).child(field).child(tone);

        let slots = if searching || picking { 0 } else { (((l.width - PAD * 2.) / 32.) as usize).min(groups.len()) };
        let start = active.saturating_sub(slots / 2).min(groups.len() - slots);
        let mut strip = h_flex().w_full().h(px(STRIP)).flex_shrink_0().justify_between().items_center();
        if picking {
            // Borrow the strip so the grid, scroll position and caret stay still.
            let width = ((l.width - PAD * 2.) / 6.).min(48.);
            strip = strip.justify_center();
            for (i, (hand, label)) in tones.into_iter().enumerate() {
                let tone = i as u8;
                let saved = tone == c.tone;
                let focused = c.focus == Focus::Picker(tone);
                strip = strip.child(div().id(("emoji-sample", i)).relative().w(px(width)).h(px(34.))
                    .flex().items_center().justify_center().rounded(radius::MEDIUM).cursor_pointer()
                    .when(saved, |d| d.bg(p.selection))
                    .when(focused, |d| d.border_2().border_color(p.accent))
                    .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                    .child(div().font_family("Segoe UI Emoji").text_size(px(20.)).child(hand))
                    .when(saved, |d| d.child(div().absolute().right(px(0.)).bottom(px(0.)).size(px(13.))
                        .rounded(radius::PILL).bg(p.accent).flex().items_center().justify_center()
                        .child(Icon::new(L::Check).size(px(10.)).text_color(p.accent_text))))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| v.preview(Preview::Sample(tone), *on, cx)))
                    .tooltip(move |_, cx| tooltip::label(label, cx))
                    .on_click(cx.listener(move |v, _, _, cx| v.set_tone(tone, cx))));
            }
        } else if searching {
            let status = if c.query.running { t!("Emoji aranıyor…").to_owned() } else {
                format!("{} {}", t!("Sonuçlar:"), grid.ids.len())
            };
            strip = strip.px(space::MD).text_color(p.text_secondary)
                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(status))
                .when(l.width > 280., |d| d.child(div().truncate().child(t!("Esc ile temizle"))));
        }
        for group in start..start + slots {
            let selected = active == group;
            let focused = selected && grid.strip;
            let mark = Preview::Category(group);
            strip = strip.child(div().id(("emoji-group", group)).size(px(32.)).flex().items_center().justify_center()
                .rounded(radius::MEDIUM).cursor_pointer()
                .when(selected, |d| d.bg(p.selection))
                .when(focused, |d| d.border_2().border_color(p.accent))
                .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                .child(Icon::new(groups[group].0).size(icon::LG).text_color(if selected { p.accent } else { p.text_secondary }))
                .on_hover(cx.listener(move |v, on: &bool, _, cx| v.preview(mark, *on, cx)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(c) = v.content.as_mut().filter(|c| c.browse.is_none() && c.query.revision == revision && c.generation == generation) {
                        c.focus = Focus::Grid;
                        c.query.accent = None;
                        c.grid.jump(group);
                        c.grid.strip = false;
                        c.hover = None;
                        cx.notify();
                    }
                })));
        }

        let mut viewport = div().id("emoji-grid").relative().w_full().h(px(l.viewport())).flex_shrink_0().overflow_hidden()
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                if let Some(c) = &mut v.content {
                    if c.focus == Focus::ClearRecent { c.focus = Focus::Grid; }
                    c.grid.scroll_to(c.grid.scroll - f32::from(ev.delta.pixel_delta(px(CELL)).y));
                    c.hover = None;
                    cx.notify();
                }
            }));
        if searching && !c.query.running && grid.ids.is_empty() {
            viewport = viewport.child(v_flex().size_full().items_center().justify_center().gap(space::SM).px(space::MD)
                .when(l.viewport() > 116., |d| d.child(Icon::new(L::SearchSlash).size(px(24.)).text_color(p.text_secondary)))
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(t!("Emoji bulunamadı")))
                .when(l.viewport() > 76., |d| d.child(div().text_center().text_color(p.text_secondary)
                    .child(t!("Daha kısa bir sözcük veya İngilizce deneyin.")))));
        }
        for row in &grid.rows[grid.visible()] {
            let top = row.y - grid.scroll;
            if row.heading {
                let mut title = div().absolute().top(px(top - TITLE)).left(px(l.inset())).right(space::XS)
                    .h(px(TITLE)).flex().items_center().justify_between().text_color(p.text_secondary)
                    .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(groups[row.group].1));
                if grid.has_recent() && row.group == 0 {
                    title = title.child(div().id("emoji-clear-recent").h(px(TITLE)).px(space::SM).flex_none()
                        .flex().items_center().rounded(radius::SMALL).cursor_pointer()
                        .when(c.focus == Focus::ClearRecent, |d| d.border_2().border_color(p.accent))
                        .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                        .when(l.width > 280., |d| d.child(t!("Temizle")))
                        .when(l.width <= 280., |d| d.child(Icon::new(L::ListX).size(icon::SM).text_color(p.text_secondary)))
                        .on_hover(cx.listener(|v, on: &bool, _, cx| v.preview(Preview::ClearRecent, *on, cx)))
                        .on_click(cx.listener(|v, _, _, cx| v.clear_recent(cx))));
                }
                viewport = viewport.child(title);
            }
            for col in 0..row.len {
                let pos = row.first + col;
                let id = c.choice(pos);
                let selected = pos == grid.selected;
                let mark = Preview::Cell(id);
                let ring = selected && c.focus == Focus::Grid;
                let index = c.index.clone();
                let key = if grid.recent(pos) { "emoji-recent" } else { "emoji-cell" };
                let cell = div().id((key, id)).absolute().top(px(top)).left(px(l.inset() + col as f32 * CELL))
                    .size(px(CELL)).flex().items_center().justify_center().cursor_pointer().rounded(radius::MEDIUM)
                    .when(selected, |d| d.bg(p.selection))
                    .when(ring, |d| d.border_2().border_color(p.accent)
                        .child(div().absolute().inset_0().rounded(radius::SMALL).border(BORDER).border_color(p.card_bg)))
                    .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                    .child(div().font_family("Segoe UI Emoji").text_size(px(24.)).line_height(px(32.))
                        .whitespace_nowrap().child(c.index.entries()[id].sequence.to_string()))
                    // A row scrolling under a stationary pointer must not replace the keyboard preview.
                    .on_mouse_move(cx.listener(move |v, _: &MouseMoveEvent, _, cx| v.preview(mark, true, cx)))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        if !*on {
                            v.preview(mark, false, cx);
                        }
                    }))
                    .tooltip(move |_, cx| {
                        let name = index.words(id).map_or("", |(words, _)| words.name);
                        tooltip::text(name.to_owned(), cx)
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.content.as_ref().is_some_and(|c| c.generation == generation && c.query.revision == revision
                            && pos < c.grid.ids.len() && c.choice(pos) == id) {
                            v.choose(id, cx);
                        }
                    }));
                viewport = viewport.child(cell);
            }
        }
        let full = grid.rows.last().map_or(0., |r| r.y + CELL);
        if l.inset() >= 4. && let Some(bar) = vertical_indicator(px(l.viewport()), px(full), px(grid.scroll), px(18.), p.text_secondary) {
            viewport = viewport.child(bar.right(BORDER));
        }
        let current = match c.focus {
            Focus::Tabs => Preview::Empty,
            Focus::Tone => Preview::Tone,
            Focus::Picker(tone) => Preview::Sample(tone),
            Focus::ClearRecent => Preview::ClearRecent,
            Focus::Action if searching => Preview::Clear,
            Focus::Action => Preview::Category(active),
            _ if grid.ids.is_empty() => Preview::Empty,
            _ => Preview::Cell(c.choice(grid.selected)),
        };
        let name = match c.hover.unwrap_or(current) {
            Preview::Category(i) => groups.get(i).map_or("", |group| group.1),
            Preview::Clear => t!("Emoji aramasını temizle"),
            Preview::ClearRecent => t!("Son kullanılan emojileri temizle"),
            Preview::Tone => t!("Cilt tonu"),
            Preview::Sample(tone) => tones[tone as usize].1,
            Preview::Empty if c.focus == Focus::Tabs => t!("Emoji"),
            Preview::Empty => "",
            Preview::Cell(id) => c.index.words(id).map_or("", |(words, _)| words.name),
        };
        let footer = div().w_full().h(px(FOOT)).flex_shrink_0().px(space::MD).border_t(BORDER).border_color(p.divider)
            .flex().items_center().overflow_hidden();
        let footer = if searching && !c.query.running && grid.ids.is_empty() && !picking
            && c.focus != Focus::Tone && c.hover != Some(Preview::Tone) {
            footer.id("emoji-reset").justify_center().cursor_pointer().rounded(radius::MEDIUM)
                .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(t!("Emoji aramasını temizle")))
                .on_click(cx.listener(|v, _, _, cx| v.clear(cx))).into_any_element()
        } else {
            footer.child(div().w_full().line_height(px(17.)).line_clamp(2).text_ellipsis().child(name.to_owned())).into_any_element()
        };
        v_flex().flex_1().min_h_0().w_full().child(search).child(strip).child(viewport).child(footer).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::Focus::*;
    use super::{move_tone, ClipKey};

    #[test]
    fn tab_and_shift_tab_skip_a_grid_without_choices() {
        for (searching, cells, recent, stops) in [
            (false, true, false, vec![Tabs, Field, Tone, Action, Grid]),
            (false, true, true, vec![Tabs, Field, Tone, Action, ClearRecent, Grid]),
            (true, true, false, vec![Tabs, Field, Action, Tone, Grid]),
            (true, false, false, vec![Tabs, Field, Action, Tone]),
        ] {
            for (i, &stop) in stops.iter().enumerate() {
                let next = stops[(i + 1) % stops.len()];
                assert!(stop.cycle(false, searching, cells, recent) == next);
                assert!(next.cycle(true, searching, cells, recent) == stop);
            }
        }
    }

    #[test]
    fn picker_clamps_at_the_edges_and_mirrors_horizontal_arrows() {
        assert_eq!(move_tone(0, ClipKey::Left, false), 0);
        assert_eq!(move_tone(5, ClipKey::Right, false), 5);
        assert_eq!(move_tone(1, ClipKey::Left, true), 2);
        assert_eq!(move_tone(1, ClipKey::Right, true), 0);
        assert_eq!(move_tone(1, ClipKey::End, true), 5);
        assert_eq!(move_tone(4, ClipKey::Home, false), 0);
    }
}
