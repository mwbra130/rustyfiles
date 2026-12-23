//! Select box: a bordered field showing the current value with up/down chevrons; its options
//! open in an Acrylic popup right under it (the material of the context menus), at least as
//! wide as the field, the chosen one ticked on the right. More than [`SEARCH_FROM`] options get
//! a search box. Keys: ↑ ↓, PgUp/PgDn, Home/End, Enter, Esc. Clicking elsewhere closes it.
//!
//! Opened from a window that shows glass, it is the liquid look instead (`liquid`): a capsule button with a chevron-down, and a list
//! on real glass whose chosen option is ticked at the leading edge and whose highlight is one capsule that glides between the rows.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rf_ui::input::{InputEvent, InputState};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::look::Popup;
use rf_ui::tokens::{radius, space, typography};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::glass_watch::{self, PopupGlass};
#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use crate::liquid::{self, Glide};
use crate::t;
use crate::theme::{self, Palette};

/// More options than this: a search box on top.
pub const SEARCH_FROM: usize = 10;
const SEARCH_H: f32 = 40.;
const LIST_MAX: f32 = 320.;

/// The tick of the list's chosen option: 16 px at the usual text size, growing and shrinking with the text (Settings › Appearance ›
/// "Text size").
fn icon_px() -> f32 {
    (16. * crate::settings::text_scale()).round()
}

/// The search box's band, which grows with its text (Settings › Appearance › "Text size").
fn search_h() -> f32 {
    (SEARCH_H * crate::settings::text_scale()).round()
}
const EDGE: f32 = 8.;
const PAGE: usize = 8;

pub struct Choice {
    pub label: SharedString,
    pub selected: bool,
    pub disabled: bool,
    /// A row that stands out from the others (the built-in font among the installed ones): its label is written in this
    /// typeface, in the accent colour, with a small "Built in" mark after it.
    pub featured: Option<SharedString>,
    pub run: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl Choice {
    pub fn new(label: impl Into<SharedString>, selected: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), selected, disabled: false, featured: None, run: Rc::new(run) }
    }

    /// Makes the row stand out: its label in the typeface `face`, accent coloured, with the "Built in" mark.
    pub fn featured(mut self, face: impl Into<SharedString>) -> Self {
        self.featured = Some(face.into());
        self
    }

    /// Marks this choice as unavailable (dimmed, unclickable, skipped by keyboard navigation).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

struct OpenPopup {
    window: AnyWindowHandle,
    owner: AnyWindowHandle,
    key: SharedString,
    field: Bounds<Pixels>,
    owner_origin: Point<Pixels>,
}

/// The open popup (one at a time), and which field closed one last: a click on the field that
/// owns the open popup first deactivates the popup (closing it); that same click must not
/// reopen it.
#[derive(Default)]
struct Host {
    open: Option<OpenPopup>,
    closed: Option<(SharedString, Instant)>,
}
impl Global for Host {}

/// Whether a dropdown trigger or its parent window moved enough (> 1 logical px) that an anchored popup would detach.
fn anchor_moved(open_field: Bounds<Pixels>, now_field: Bounds<Pixels>, open_origin: Point<Pixels>, now_origin: Point<Pixels>) -> bool {
    (f32::from(open_field.origin.x) - f32::from(now_field.origin.x)).abs() > 1.0
        || (f32::from(open_field.origin.y) - f32::from(now_field.origin.y)).abs() > 1.0
        || (f32::from(open_field.size.width) - f32::from(now_field.size.width)).abs() > 1.0
        || (f32::from(open_field.size.height) - f32::from(now_field.size.height)).abs() > 1.0
        || (f32::from(open_origin.x) - f32::from(now_origin.x)).abs() > 1.0
        || (f32::from(open_origin.y) - f32::from(now_origin.y)).abs() > 1.0
}

fn popup_moved_for(key: &SharedString, owner: AnyWindowHandle, field: Bounds<Pixels>, owner_origin: Point<Pixels>, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.open.as_ref()).is_some_and(|p| {
        p.owner == owner && p.key == *key && anchor_moved(p.field, field, p.owner_origin, owner_origin)
    })
}

/// The field. `choices` is asked when it is clicked.
pub fn select_box(id: impl Into<SharedString>, p: &Palette, label: impl Into<SharedString>, choices: impl Fn(&App) -> Vec<Choice> + 'static) -> AnyElement {
    select_box_h(id, p, label, 32., choices)
}

/// [`select_box`] at a given height (to line up with other controls in a row).
pub fn select_box_h(id: impl Into<SharedString>, p: &Palette, label: impl Into<SharedString>, height: f32, choices: impl Fn(&App) -> Vec<Choice> + 'static) -> AnyElement {
    field(id, p, label, height, false, choices)
}

/// [`select_box_h`] as wide as the box it is put in, for a column of a row that has a width of its own. The field's usual smallest
/// width ([`MIN_W`]) is wider than a narrow column: there the field stood out of its column and over what was beside it (issue 12, a
/// user's picture of the rule editor: "Extension" lay over "is one of").
pub fn select_box_fill(id: impl Into<SharedString>, p: &Palette, label: impl Into<SharedString>, height: f32, choices: impl Fn(&App) -> Vec<Choice> + 'static) -> AnyElement {
    field(id, p, label, height, true, choices)
}

/// The smallest and the largest width of a field that sizes itself.
pub const MIN_W: f32 = 180.0;
const MAX_W: f32 = 320.0;

fn field(id: impl Into<SharedString>, p: &Palette, label: impl Into<SharedString>, height: f32, fill: bool, choices: impl Fn(&App) -> Vec<Choice> + 'static) -> AnyElement {
    let key: SharedString = id.into();
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let seen = bounds.clone();
    let base = h_flex().id(ElementId::Name(key.clone())).relative().h(px(height)).gap_2().items_center().text_sm().cursor_pointer()
        // Tab reaches the field, Enter / Space opens it
        .tab_index(0);
    let base = if fill { base.w_full().min_w_0() } else { base.min_w(px(MIN_W)).max_w(px(MAX_W)) };
    // over glass: a capsule with a chevron-down, a wash of white or black and no border; otherwise the bordered field
    let (field, chevron) = if p.liquid {
        let dark = p.dark;
        (
            base.px(px(14.)).rounded(px(height / 2.)).bg(liquid::dropdown_fill(dark, false)).hover(move |s| s.bg(liquid::dropdown_fill(dark, true))),
            L::ChevronDown,
        )
    } else {
        (base.px_3().rounded(theme::RADIUS_SM).bg(p.hover).border_1().border_color(p.border).hover(|s| s.border_color(p.text_tertiary)), L::ChevronsUpDown)
    };
    let key_seen = key.clone();
    field
        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label.into()))
        .child(Icon::new(chevron).size(icon::SM).text_color(p.text_secondary))
        .child(
            canvas(
                move |b, window, cx| {
                    seen.set(b);
                    if popup_moved_for(&key_seen, window.window_handle(), b, window.bounds().origin, cx) {
                        close_open(cx);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .on_click(move |_, window, cx| {
            let key = key.clone();
            let just_closed = cx
                .try_global::<Host>()
                .and_then(|h| h.closed.clone())
                .is_some_and(|(k, at)| k == key && at.elapsed() < Duration::from_millis(250));
            if !just_closed {
                open(key, bounds.get(), choices(cx), window, cx);
            }
        })
        .into_any_element()
}

/// Turkish-insensitive search key: case, dotted/dotless i and common accents don't matter.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'ı' | 'í' | 'ì' | 'î' | 'ï' => 'i',
            'ç' | 'ć' | 'č' => 'c',
            'ğ' => 'g',
            'ö' | 'ó' | 'ò' | 'ô' | 'õ' | 'ø' => 'o',
            'ş' | 'ś' | 'š' => 's',
            'ü' | 'ú' | 'ù' | 'û' => 'u',
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'ñ' | 'ń' => 'n',
            'ž' | 'ź' | 'ż' => 'z',
            other => other,
        })
        .filter(|c| *c != '\u{307}') // the dot left over from lowercasing "İ"
        .collect()
}

/// Indices of `labels` matching `query`: prefix matches first, then the rest that contain it.
fn filter(labels: &[SharedString], query: &str) -> Vec<usize> {
    let q = fold(query.trim());
    if q.is_empty() {
        return (0..labels.len()).collect();
    }
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    for (i, l) in labels.iter().enumerate() {
        let f = fold(l);
        if f.starts_with(&q) {
            starts.push(i);
        } else if f.contains(&q) {
            contains.push(i);
        }
    }
    starts.extend(contains);
    starts
}

fn first_enabled_index(shown: &[usize], choices: &[Choice]) -> usize {
    shown.iter().position(|&ix| !choices[ix].disabled).unwrap_or(0)
}

fn initial_hl(shown: &[usize], choices: &[Choice]) -> usize {
    shown.iter().position(|&ix| choices[ix].selected && !choices[ix].disabled).unwrap_or_else(|| first_enabled_index(shown, choices))
}

fn next_enabled(shown: &[usize], choices: &[Choice], from: usize, dir: isize) -> Option<usize> {
    let n = shown.len();
    if n == 0 || dir == 0 {
        return None;
    }
    let step = if dir > 0 { 1 } else { n - 1 };
    let mut pos = from.min(n - 1);
    for _ in 0..n {
        pos = (pos + step) % n;
        if !choices[shown[pos]].disabled {
            return Some(pos);
        }
    }
    None
}

fn nearest_enabled(shown: &[usize], choices: &[Choice], target: usize, forward: bool) -> Option<usize> {
    let n = shown.len();
    if n == 0 {
        return None;
    }
    let target = target.min(n - 1);
    if forward {
        (target..n).chain((0..target).rev()).find(|&pos| !choices[shown[pos]].disabled)
    } else {
        (0..=target).rev().chain((target + 1)..n).find(|&pos| !choices[shown[pos]].disabled)
    }
}

/// Reserve the badge and its padding too, so it doesn't push the recommendation into the ellipsis.
fn label_width(label: &str, badge: Option<&str>) -> f32 {
    let extra = badge.map_or(0., |s| {
        let padding = (space::SM.0 + 2. * space::BADGE_X.0) * 16.;
        let caption = typography::CAPTION.size.0 / typography::BODY.size.0;
        padding + 7.4 * caption * s.chars().count() as f32
    });
    7.4 * label.chars().count() as f32 + extra
}

fn open(key: SharedString, field: Bounds<Pixels>, choices: Vec<Choice>, window: &mut Window, cx: &mut App) {
    if choices.is_empty() {
        return;
    }
    close_open(cx);
    let search = choices.len() > SEARCH_FROM;
    let palette = Palette::for_window(window);
    let surface = theme::popup(cx, palette.liquid, false);
    let liquid = surface.glass();
    let m = liquid::metrics(liquid);
    // wide enough for the longest label (estimated: the popup is sized before it is drawn); the leading tick column adds its width
    let longest = choices.iter().map(|c| {
        let badge = (c.featured.is_some() && !c.disabled).then(|| t!("Yerleşik"));
        label_width(&c.label, badge)
    }).fold(0., f32::max);
    let column = liquid::has_tick_column(liquid, choices.iter().any(|c| c.selected));
    let fw = f32::from(field.size.width);
    // (the text, and so the letters' width, follows Settings › Appearance › "Text size")
    let scale = crate::settings::text_scale();
    let w = ((longest + 64.) * scale + if column { liquid::TICK_COL } else { 0. }).clamp(fw.max(180.), fw.max(440. * scale));
    let list_h = (choices.len() as f32 * m.row_h).min(LIST_MAX);
    let h = list_h + 2. * m.pad_y + if search { search_h() } else { 0. };

    let win = window.bounds();
    let area = window.display(cx).map(|d| d.bounds()).unwrap_or(win);
    let (ax, ay) = (f32::from(area.origin.x), f32::from(area.origin.y));
    let (right, bottom) = (ax + f32::from(area.size.width), ay + f32::from(area.size.height));
    let fx = f32::from(win.origin.x + field.origin.x);
    let ftop = f32::from(win.origin.y + field.origin.y);
    let fbottom = ftop + f32::from(field.size.height);
    let x = fx.clamp(ax + EDGE, (right - EDGE - w).max(ax + EDGE));
    let y = if fbottom + 4. + h <= bottom - EDGE { fbottom + 4. } else { (ftop - 4. - h).max(ay + EDGE) };

    let dark = palette.dark;
    let main = window.window_handle();
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))),
        display_id: crate::theme::popup_display(window, cx),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        // over glass the window is see-through and the glass engine draws behind it (the view paints its own fill until it does)
        window_background: surface.background(false),
        ..Default::default()
    };
    let key_open = key.clone();
    let opened = cx.open_window_sync(opts, move |w, cx| {
        let hwnd = theme::style_popup(w, cx, dark, liquid);
        crate::glass::keep_out_of_capture(hwnd);
        cx.new(|cx| SelectView::new(key_open, choices, search, main, surface, dark, w, cx))
    });
    match opened {
        Ok(h) => {
            // the app window keeps its active look while the popup has the keyboard
            gpui_platform_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
            cx.default_global::<Host>().open = Some(OpenPopup {
                window: h.into(),
                owner: main,
                key,
                field,
                owner_origin: win.origin,
            });
        }
        Err(e) => log::warn!("select popup: {e:#}"),
    }
}

/// Closes the open popup if it belongs to `owner` (used when a scrollable container moves).
pub(crate) fn close_open_for(owner: AnyWindowHandle, cx: &mut App) {
    if cx.try_global::<Host>().and_then(|h| h.open.as_ref()).is_some_and(|p| p.owner == owner) {
        close_open(cx);
    }
}

/// Closes the open popup (if any), after the current update.
fn close_open(cx: &mut App) {
    let Some(p) = cx.default_global::<Host>().open.take() else { return };
    let w = p.window;
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
    cx.defer(move |cx| {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    });
}

struct SelectView {
    key: SharedString,
    choices: Rc<Vec<Choice>>,
    labels: Vec<SharedString>,
    /// Indices into `choices`, in display order.
    shown: Vec<usize>,
    /// Highlighted position in `shown`.
    hl: usize,
    search: Option<Entity<InputState>>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    main: AnyWindowHandle,
    done: bool,
    /// The liquid look: the list sits on real glass (`glass`), its rows are 34 high and one capsule (`glide`) is the highlight.
    surface: Popup,
    glass: Option<PopupGlass>,
    glide: Glide,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl SelectView {
    #[allow(clippy::too_many_arguments)]
    fn new(key: SharedString, choices: Vec<Choice>, search: bool, main: AnyWindowHandle, surface: Popup, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let labels: Vec<SharedString> = choices.iter().map(|c| c.label.clone()).collect();
        let shown: Vec<usize> = (0..choices.len()).collect();
        let hl = initial_hl(&shown, &choices);
        let focus = cx.focus_handle();
        // Settings › Appearance › "Text size": a window of its own does not get the main window's base size, which its texts are given in
        window.set_rem_size(px(crate::settings::text_rem()));
        // (not while a screenshot is being taken: see `fluent_menu::observe_lost`)
        let mut subs = vec![crate::fluent_menu::observe_lost(window, cx, |this: &mut Self, window, cx| {
            let wid = window.window_handle().window_id();
            if crate::fluent_menu::is_open_for(wid, cx) {
                let weak = cx.entity().downgrade();
                crate::fluent_menu::on_dismiss_for(
                    wid,
                    move |cx| {
                        let _ = weak.update(cx, |this, cx| this.dismiss(cx));
                    },
                    cx,
                );
                return;
            }
            this.dismiss(cx);
        })];
        let search = search.then(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ara")));
            subs.push(cx.subscribe_in(&input, window, |this: &mut Self, input, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    let q = input.read(cx).value().to_string();
                    this.shown = filter(&this.labels, &q);
                    this.hl = first_enabled_index(&this.shown, &this.choices);
                    this.scroll.scroll_to_item(this.item_ix(this.hl));
                    // the list changed under the capsule: it appears at the first enabled row, it does not glide there
                    let m = liquid::metrics(this.surface.glass());
                    this.glide.jump(liquid::highlight_top(this.hl as f32 * m.row_h, &m));
                    cx.notify();
                }
            }));
            input
        });
        match &search {
            Some(input) => input.update(cx, |s, cx| s.focus(window, cx)),
            None => window.focus(&focus, cx),
        }
        let scroll = ScrollHandle::new();
        let is_liquid = surface.glass();
        let has_capsule = is_liquid && shown.get(hl).is_some_and(|&ix| !choices[ix].disabled);
        // (the highlight capsule is the list's first child in the liquid look: the rows come one place later)
        scroll.scroll_to_item(hl + usize::from(has_capsule));
        let m = liquid::metrics(is_liquid);
        let glide = Glide::at(liquid::highlight_top(hl as f32 * m.row_h, &m));
        // the glass of the popup: attached to its window, which is marked as a liquid one so its controls look the part
        let glass = is_liquid.then(|| PopupGlass::start(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        Self {
            key,
            shown,
            choices: Rc::new(choices),
            labels,
            hl,
            search,
            focus,
            scroll,
            main,
            done: false,
            surface,
            glass,
            glide,
            _watch: watch,
            _subs: subs,
        }
    }

    fn has_capsule(&self) -> bool {
        self.surface.glass() && self.shown.get(self.hl).is_some_and(|&ix| !self.choices[ix].disabled)
    }

    /// The scroll handle's index of the list's child for the row at `pos` (the highlight capsule is the first child in the liquid look).
    fn item_ix(&self, pos: usize) -> usize {
        pos + usize::from(self.has_capsule())
    }

    /// Closes without choosing (Esc, a click elsewhere).
    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.done {
            return;
        }
        self.done = true;
        cx.default_global::<Host>().closed = Some((self.key.clone(), Instant::now()));
        close_open(cx);
    }

    fn pick(&mut self, pos: usize, cx: &mut Context<Self>) {
        let Some(&ix) = self.shown.get(pos) else { return };
        if self.choices[ix].disabled {
            return;
        }
        let run = self.choices[ix].run.clone();
        let main = self.main;
        self.dismiss(cx);
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                window.activate_window();
                run(window, cx);
                window.refresh();
            });
        });
    }

    fn move_hl(&mut self, to: usize, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        self.hl = to.min(self.shown.len() - 1);
        let ix = self.item_ix(self.hl);
        if self.surface.glass() {
            // A row that is not wholly in view scrolls the list under the capsule at once; a capsule that glided from the old row
            // would start a row away from where its row now is. So it goes there without gliding (a row in view gets the glide).
            let (view, row) = (self.scroll.bounds(), self.scroll.bounds_for_item(ix));
            let in_view = row.is_some_and(|r| liquid::row_in_view(f32::from(view.top()), f32::from(view.bottom()), f32::from(r.top()), f32::from(r.bottom())));
            if !in_view {
                let m = liquid::metrics(true);
                self.glide.jump(liquid::highlight_top(self.hl as f32 * m.row_h, &m));
            }
        }
        self.scroll.scroll_to_item(ix);
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let n = self.shown.len();
        match ev.keystroke.key.as_str() {
            "escape" => self.dismiss(cx),
            "enter" => self.pick(self.hl, cx),
            "down" => {
                if let Some(to) = next_enabled(&self.shown, &self.choices, self.hl, 1) {
                    self.move_hl(to, cx);
                }
            }
            "up" => {
                if let Some(to) = next_enabled(&self.shown, &self.choices, self.hl, -1) {
                    self.move_hl(to, cx);
                }
            }
            "pagedown" => {
                if let Some(to) = nearest_enabled(&self.shown, &self.choices, self.hl.saturating_add(PAGE), true) {
                    self.move_hl(to, cx);
                }
            }
            "pageup" => {
                if let Some(to) = nearest_enabled(&self.shown, &self.choices, self.hl.saturating_sub(PAGE), false) {
                    self.move_hl(to, cx);
                }
            }
            // with a search box, Home/End move in the text
            "home" if self.search.is_none() => {
                if let Some(to) = nearest_enabled(&self.shown, &self.choices, 0, true) {
                    self.move_hl(to, cx);
                }
            }
            "end" if self.search.is_none() => {
                if let Some(to) = nearest_enabled(&self.shown, &self.choices, n.saturating_sub(1), false) {
                    self.move_hl(to, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for SelectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let liquid = self.surface.glass();
        let m = liquid::metrics(liquid);
        let mut list = v_flex().id("select-list").relative().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll);
        if self.shown.is_empty() {
            list = list.child(div().h(px(m.row_h)).flex().items_center().justify_center().text_sm().text_color(p.text_secondary).child(t!("Eşleşen öğe yok")));
        }
        let column = liquid::has_tick_column(liquid, self.choices.iter().any(|c| c.selected));
        if self.has_capsule() {
            // One capsule for the highlight (the first child: behind the rows, and before them for the scroll handle's indices). It
            // glides to the row the pointer or the keyboard is on over about 120 ms; a frame is asked for only while it moves.
            let (now, animate) = (Instant::now(), crate::settings::animations());
            let top = liquid::highlight_top(self.hl.min(self.shown.len() - 1) as f32 * m.row_h, &m);
            let y = self.glide.aim(top, now, animate);
            if self.glide.running(now, animate) {
                window.request_animation_frame();
            }
            list = list.child(liquid::highlight_capsule(y, &m, p.dark));
        }
        for (pos, &ix) in self.shown.iter().enumerate() {
            let c = &self.choices[ix];
            let disabled = c.disabled;
            let row = h_flex()
                .id(("opt", ix))
                .flex_shrink_0()
                .h(px(m.row_h))
                .gap_2()
                .items_center()
                .text_sm()
                .when(!disabled, |d| {
                    d.on_hover(cx.listener(move |this, on: &bool, _, cx| {
                        if *on && this.hl != pos {
                            this.hl = pos;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(pos, cx)))
                });
            let label = div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .when(disabled, |d| d.text_color(p.text_tertiary))
                .child(c.label.clone());
            // a featured row: its own typeface, the accent colour, and a mark after the name
            let label = match &c.featured {
                Some(face) if !disabled => h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::SM)
                    .child(typography::LABEL.apply(label).font_family(face.clone()).text_color(p.accent))
                    .child(
                        typography::CAPTION.apply(div())
                            .flex_shrink_0()
                            .px(space::BADGE_X)
                            .rounded(radius::PILL)
                            .bg(p.accent.opacity(0.14))
                            .text_color(p.accent)
                            .child(crate::t!("Yerleşik")),
                    )
                    .into_any_element(),
                _ => label.flex_1().into_any_element(),
            };
            list = list.child(if liquid {
                // the tick at the leading edge, the others make room for it; no fill of its own: the capsule behind is the highlight
                row.px_3()
                    .children(liquid::tick_cell(liquid::tick_slot(column, c.selected), if disabled { p.text_tertiary } else { p.text }))
                    .child(label)
            } else {
                row.px_3()
                    .rounded(px(4.))
                    .when(!disabled && pos == self.hl, |d| d.bg(p.hover))
                    .when(!disabled, |d| d.active(|s| s.bg(p.pressed)))
                    .child(label)
                    .child(
                        div()
                            .w(px(icon_px()))
                            .flex_shrink_0()
                            .when(c.selected, |d| d.child(Icon::new(L::Check).size(px(icon_px())).text_color(if disabled { p.text_tertiary } else { p.accent }))),
                    )
            });
        }
        v_flex()
            .size_full()
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .bg(p.popup_fill(self.surface, self.glass.as_ref()))
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(cx.global::<rf_ui::Theme>().font_family.clone())
            .text_color(p.text)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.on_key(ev, cx)))
            .children(self.search.as_ref().map(|input| {
                div()
                    .flex_shrink_0()
                    .h(px(search_h() - m.pad_y))
                    .mb(px(m.pad_y))
                    .child(crate::text_menu::input(input).prefix(Icon::new(L::Search).size(px((14. * crate::settings::text_scale()).round())).text_color(p.text_secondary)))
            }))
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, anchor_moved, filter, first_enabled_index, fold, initial_hl, nearest_enabled, next_enabled};
    use gpui::SharedString;

    #[test]
    fn featured_label_has_room_for_its_badge() {
        let name = "Inal Sans (önerilen)";
        assert!(super::label_width(name, Some("Yerleşik")) > super::label_width(name, None) + super::label_width("Yerleşik", None));
        assert_eq!(super::label_width("İ", None), super::label_width("I", None));
    }

    #[test]
    fn search_ignores_case_and_turkish_letters() {
        assert_eq!(fold("İngilizce"), "ingilizce");
        assert_eq!(fold("Türkçe"), "turkce");
        assert_eq!(fold("Français"), "francais");
        let labels: Vec<SharedString> = ["English", "Türkçe", "Deutsch", "Português (Brasil)"].into_iter().map(Into::into).collect();
        assert_eq!(filter(&labels, "tur"), vec![1]);
        assert_eq!(filter(&labels, "SC"), vec![2]); // contains
        assert_eq!(filter(&labels, "p"), vec![3]);
        assert_eq!(filter(&labels, ""), vec![0, 1, 2, 3]);
        assert_eq!(filter(&labels, "e"), vec![0, 1, 2, 3]); // "English" starts, the rest contain
    }

    #[test]
    fn disabled_choices_are_skipped_by_initial_highlight_and_navigation() {
        let choice = |label: &'static str, selected: bool, disabled: bool| Choice::new(label, selected, |_, _| {}).disabled(disabled);
        assert!(!Choice::new("Enabled", false, |_, _| {}).disabled);

        let choices = vec![
            choice("Off", false, true),
            choice("MergeBar", false, false),
            choice("Blur", true, false),
            choice("Solid", false, false),
        ];
        let shown = vec![0, 1, 2, 3];

        assert_eq!(first_enabled_index(&shown, &choices), 1);
        assert_eq!(initial_hl(&shown, &choices), 2);

        // Selected item that is disabled falls back to the first enabled item
        let disabled_selected = vec![
            choice("Off", true, true),
            choice("MergeBar", false, false),
            choice("Blur", false, false),
            choice("Solid", false, false),
        ];
        assert_eq!(initial_hl(&shown, &disabled_selected), 1);

        // Circular stepping wraps over the disabled first choice in both directions
        assert_eq!(next_enabled(&shown, &choices, 1, 1), Some(2));
        assert_eq!(next_enabled(&shown, &choices, 3, 1), Some(1));
        assert_eq!(next_enabled(&shown, &choices, 1, -1), Some(3));
        assert_eq!(next_enabled(&shown, &choices, 2, -1), Some(1));

        // Home/End and PageUp/PageDown skip disabled edges and fall back to the opposite direction
        assert_eq!(nearest_enabled(&shown, &choices, 0, true), Some(1));
        assert_eq!(nearest_enabled(&shown, &choices, 3, false), Some(3));
        let disabled_edges = vec![
            choice("Off", false, true),
            choice("MergeBar", false, false),
            choice("Blur", false, false),
            choice("Solid", false, true),
        ];
        assert_eq!(nearest_enabled(&shown, &disabled_edges, 0, true), Some(1));
        assert_eq!(nearest_enabled(&shown, &disabled_edges, 0, false), Some(1));
        assert_eq!(nearest_enabled(&shown, &disabled_edges, 3, false), Some(2));
        assert_eq!(nearest_enabled(&shown, &disabled_edges, 9, true), Some(2));

        // All-disabled and empty fallback
        let all_disabled = vec![choice("Off", true, true), choice("Solid", false, true)];
        let two = vec![0, 1];
        assert_eq!(first_enabled_index(&two, &all_disabled), 0);
        assert_eq!(initial_hl(&two, &all_disabled), 0);
        assert_eq!(next_enabled(&two, &all_disabled, 0, 1), None);
        assert_eq!(next_enabled(&two, &all_disabled, 0, -1), None);
        assert_eq!(nearest_enabled(&two, &all_disabled, 0, true), None);
        assert_eq!(nearest_enabled(&two, &all_disabled, 1, false), None);
        assert_eq!(first_enabled_index(&[], &choices), 0);
        assert_eq!(initial_hl(&[], &choices), 0);
        assert_eq!(next_enabled(&[], &choices, 0, 1), None);
        assert_eq!(nearest_enabled(&[], &choices, 0, true), None);
    }

    #[test]
    fn anchor_moved_ignores_subpixel_jitter_and_catches_scroll_or_move() {
        use gpui::{Bounds, point, px, size};
        let field = Bounds::new(point(px(600.), px(220.)), size(px(180.), px(32.)));
        let origin = point(px(100.), px(80.));
        assert!(!anchor_moved(field, field, origin, origin));
        // Sub-pixel rounding never dismisses a freshly opened popup
        assert!(!anchor_moved(
            field,
            Bounds::new(point(px(600.5), px(220.75)), size(px(180.5), px(32.25))),
            origin,
            point(px(100.5), px(80.5)),
        ));
        // Scrolling the parent page moves the trigger vertically
        assert!(anchor_moved(
            field,
            Bounds::new(point(px(600.), px(160.)), size(px(180.), px(32.))),
            origin,
            origin,
        ));
        // Resizing the trigger or moving the parent window also detaches the popup
        assert!(anchor_moved(
            field,
            Bounds::new(point(px(600.), px(220.)), size(px(220.), px(32.))),
            origin,
            origin,
        ));
        assert!(anchor_moved(field, field, origin, point(px(140.), px(80.))));
    }
}
