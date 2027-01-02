//! Disk usage page (Location::DiskUsage): where the space under a folder or drive goes.
//! The walk is [`rf_win::diskusage`] (below-normal priority, closing the tab stops it); this
//! file draws the result: the current folder's children as a list, biggest first, and as a
//! squarified treemap (folders show their own children inside them, one level deep). A second tab finds duplicate files under the
//! folder shown (`disk_dupes`, issue 1378).

use std::path::PathBuf;
use std::sync::Arc;

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::format;
use rf_core::treemap::{Rect, squarify};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::diskusage::{DiskScan, DiskTree, Metric};

use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::icons;
use crate::t;
use crate::theme::{self, Palette};

/// Drag payload of the divider between the list and the map.
#[derive(Clone)]
struct ListResize;
struct ListGhost;
impl Render for ListGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The least the list and the map keep.
const LIST_MIN_W: f32 = 300.;
const MAP_MIN_W: f32 = 200.;

/// Rows in the list (the biggest ones; the treemap shows the rest by area).
const LIST_MAX: usize = 400;
/// Rectangles smaller than this (either side) are not drawn.
const MIN_RECT: f32 = 3.;
/// Height of a folder's name strip inside the treemap.
const HEAD_H: f32 = 17.;
/// A folder rectangle shows its children when it is at least this big.
const NEST_MIN: (f32, f32) = (70., 46.);

/// Tab and breadcrumb title: "Disk kullanımı — Windows".
pub fn title(root: &std::path::Path) -> String {
    format!("{} — {}", t!("Disk kullanımı"), rf_core::history::display_name(root))
}

pub enum DiskEvent {
    /// Open this path's folder in a normal view with the item selected.
    ShowInFolder(PathBuf),
    /// Open this folder in a new tab, and leave this tab on the analysis (issue 35: "investigating a large subfolder ruins your
    /// current analysis progress because you lose the broader disk usage view and have to trigger a rescan all over again").
    OpenInNewTab(PathBuf),
    /// Delete this item, asked about as in a folder (issue 2985).
    Delete(Vec<PathBuf>),
}

impl EventEmitter<DiskEvent> for DiskUsageView {}

/// The page's two tabs: where the space goes, and the files that are there twice (issue 1378).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Usage,
    Duplicates,
}

/// One drawn rectangle of the treemap.
struct Cell {
    id: u32,
    rect: Rect,
    /// A folder's name strip (its children are separate cells inside it).
    head: bool,
    nested: bool,
}

pub struct DiskUsageView {
    root: PathBuf,
    scan: Option<DiskScan>,
    /// (entries, bytes) while walking.
    progress: (u64, u64),
    /// (shared: the Duplicates tab's search reads it on its own thread)
    tree: Option<Arc<DiskTree>>,
    tab: Tab,
    dupes: Option<Entity<crate::disk_dupes::DupesView>>,
    _dupes_sub: Option<Subscription>,
    cur: u32,
    metric: Metric,
    /// Children of `cur`, biggest first.
    kids: Vec<u32>,
    /// The picked items of the analysis, in the order they were picked (Del deletes them all).
    selected: Vec<u32>,
    /// The row a Shift+click stretches from.
    anchor: Option<u32>,
    hover: Option<u32>,
    /// The list's width while its divider is dragged.
    list_width: Option<f32>,
    /// Size of the treemap area, measured while drawing.
    area: Size<Pixels>,
    cells: Option<((u32, Metric, i32, i32), Vec<Cell>)>,
    started: std::time::Instant,
    /// The folders the mouse's Back button came up from, the last one first: its Forward button goes down them again (issue 1495).
    ahead: Vec<u32>,
    /// The folder that was shown when F5 started a new scan: shown again when the new tree arrives (issue 2172).
    reopen: Option<PathBuf>,
    _poll: Option<Task<()>>,
}

impl DiskUsageView {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            // on a spinning NTFS disk with the administrator switch on, the file table comes first (#1155); the walk is the fallback
            scan: Some(DiskScan::start_with(root.clone(), crate::admin_helper::fast_tree)),
            root,
            progress: (0, 0),
            tree: None,
            tab: Tab::Usage,
            dupes: None,
            _dupes_sub: None,
            cur: 0,
            metric: Metric::Logical,
            kids: Vec::new(),
            selected: Vec::new(),
            anchor: None,
            hover: None,
            list_width: None,
            area: size(px(600.), px(400.)),
            cells: None,
            started: std::time::Instant::now(),
            ahead: Vec::new(),
            reopen: None,
            _poll: None,
        };
        this.poll(cx);
        this
    }

    /// F5 in the analysis: the folder is measured again (issue 2172: F5 did nothing here), and the folder on screen is shown again
    /// once the new tree is there. A scan still running is dropped, which stops it.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.scan.is_some() {
            return;
        }
        self.reopen = self.tree.as_ref().map(|t| t.path(self.cur));
        self.scan = Some(DiskScan::start_with(self.root.clone(), crate::admin_helper::fast_tree));
        self.tree = None;
        self.progress = (0, 0);
        self.cur = 0;
        self.kids.clear();
        self.selected.clear();
        self.hover = None;
        self.cells = None;
        self.ahead.clear();
        self.started = std::time::Instant::now();
        self.poll(cx);
        cx.notify();
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Watches the walk: the counters 20 times a second (they are atomics: reading them costs nothing, and four updates a second
    /// looked stuck next to the copy cards, a Discord report), the finished tree when it arrives.
    fn poll(&mut self, cx: &mut Context<Self>) {
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let Some(scan) = &v.scan else { return true };
                    v.progress = scan.progress();
                    if let Some(t) = scan.take() {
                        // (after F5, the folder that was on screen, if it is still there)
                        v.cur = v.reopen.take().and_then(|p| t.find(&p)).unwrap_or(0);
                        v.tree = Some(Arc::new(t));
                        v.scan = None;
                        v.refresh_kids();
                        cx.notify();
                        return true;
                    }
                    cx.notify();
                    false
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    /// What the Duplicates tab searches: the tree, the folder shown, and its path.
    pub(crate) fn search_target(&self) -> Option<(Arc<DiskTree>, u32, PathBuf)> {
        let t = self.tree.as_ref()?;
        Some((t.clone(), self.cur, t.path(self.cur)))
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if tab == Tab::Duplicates && self.dupes.is_none() {
            let me = cx.entity().downgrade();
            let view = cx.new(|_| crate::disk_dupes::DupesView::new(me));
            self._dupes_sub = Some(cx.subscribe(&view, |_, _, ev: &DiskEvent, cx| match ev {
                DiskEvent::ShowInFolder(p) => cx.emit(DiskEvent::ShowInFolder(p.clone())),
                DiskEvent::OpenInNewTab(p) => cx.emit(DiskEvent::OpenInNewTab(p.clone())),
                DiskEvent::Delete(p) => cx.emit(DiskEvent::Delete(p.clone())),
            }));
            self.dupes = Some(view);
        }
        self.tab = tab;
        cx.notify();
    }

    fn refresh_kids(&mut self) {
        self.cells = None;
        self.kids = self.tree.as_ref().map(|t| t.sorted_children(self.cur, self.metric)).unwrap_or_default();
    }

    fn go(&mut self, id: u32, cx: &mut Context<Self>) {
        // a folder picked by hand: the way Back came up no longer leads anywhere
        self.ahead.clear();
        self.cur = id;
        self.selected.clear();
        self.anchor = None;
        self.refresh_kids();
        cx.notify();
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.tree.as_ref().and_then(|t| t.parent(self.cur)) {
            let from = self.cur;
            self.go(p, cx);
            self.selected = vec![from];
        }
    }

    /// Whether Back has a folder to go up to: the toolbar's Back button lights up by it (issue 4227).
    pub(crate) fn can_back(&self) -> bool {
        self.tree.as_ref().and_then(|t| t.parent(self.cur)).is_some()
    }

    /// Whether Forward has a folder to go down into again (issue 4227).
    pub(crate) fn can_forward(&self) -> bool {
        self.ahead.last().is_some_and(|&next| self.tree.as_ref().and_then(|t| t.parent(next)) == Some(self.cur))
    }

    /// The mouse's Back button: up one folder, as the Up button (issue 1495: it did nothing here, while it goes back in a folder view).
    /// The toolbar's Back button and Alt+Left come here too (issue 4227).
    pub(crate) fn back(&mut self, cx: &mut Context<Self>) {
        let from = self.cur;
        let mut ahead = std::mem::take(&mut self.ahead);
        self.up(cx);
        if self.cur != from {
            ahead.push(from);
        }
        self.ahead = ahead;
    }

    /// The mouse's Forward button: down again into the folder Back came up from.
    pub(crate) fn forward(&mut self, cx: &mut Context<Self>) {
        let Some(&next) = self.ahead.last() else { return };
        if self.tree.as_ref().and_then(|t| t.parent(next)) != Some(self.cur) {
            self.ahead.clear();
            return;
        }
        let mut ahead = std::mem::take(&mut self.ahead);
        ahead.pop();
        self.go(next, cx);
        self.ahead = ahead;
    }

    fn set_metric(&mut self, m: Metric, cx: &mut Context<Self>) {
        if self.metric != m {
            self.metric = m;
            self.refresh_kids();
            cx.notify();
        }
    }

    /// Click on a row or rectangle: folders open, files get selected; a double click on a
    /// file opens it.
    fn activate(&mut self, id: u32, clicks: usize, cx: &mut Context<Self>) {
        let Some(t) = &self.tree else { return };
        if t.is_dir(id) {
            self.go(id, cx);
        } else if clicks >= 2 {
            crate::folder_view::open_in_background(t.path(id), cx);
        } else {
            self.selected = vec![id];
            self.anchor = Some(id);
            cx.notify();
        }
    }

    /// A click on a row or rectangle: Ctrl picks or drops one item (a folder too, which is not entered), Shift picks the rows
    /// from the last one picked to this one, and a plain click is `activate`.
    fn click(&mut self, id: u32, ev: &ClickEvent, cx: &mut Context<Self>) {
        let m = ev.modifiers();
        if m.control {
            self.toggle(id, cx);
        } else if m.shift {
            let at = |of: u32| self.kids.iter().position(|&k| k == of);
            match (self.anchor.and_then(at), at(id)) {
                (Some(a), Some(b)) => {
                    self.selected = self.kids[a.min(b)..=a.max(b)].to_vec();
                    cx.notify();
                }
                _ => self.toggle(id, cx),
            }
        } else {
            self.activate(id, ev.click_count(), cx);
        }
    }

    fn toggle(&mut self, id: u32, cx: &mut Context<Self>) {
        match self.selected.iter().position(|&s| s == id) {
            Some(i) => {
                self.selected.remove(i);
            }
            None => self.selected.push(id),
        }
        self.anchor = Some(id);
        cx.notify();
    }

    /// Every row of the list (Ctrl+A, and the box above the list).
    pub(crate) fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.tab != Tab::Usage {
            return;
        }
        self.selected = self.kids.iter().take(LIST_MAX).copied().collect();
        cx.notify();
    }

    fn select_none(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        cx.notify();
    }

    /// The picked items without those inside another picked one (the treemap can pick a folder and a file in it): deleting the
    /// folder takes the file with it, and its size is counted once.
    fn picked(&self) -> Vec<u32> {
        let Some(t) = &self.tree else { return Vec::new() };
        if self.selected.len() <= 32 {
            return self.selected.iter().copied().filter(|&id| !self.selected.iter().any(|&other| other != id && t.lies_in(id, other))).collect();
        }
        // Walk each picked item's parents against a set, instead of checking every picked item against every other.
        let set: std::collections::HashSet<u32> = self.selected.iter().copied().collect();
        self.selected
            .iter()
            .copied()
            .filter(|&id| {
                let mut up = t.parent(id);
                while let Some(p) = up {
                    if set.contains(&p) {
                        return false;
                    }
                    up = t.parent(p);
                }
                true
            })
            .collect()
    }

    fn show_in_folder(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(t) = &self.tree {
            cx.emit(DiskEvent::ShowInFolder(t.path(id)));
        }
    }

    /// A folder of the analysis in a tab of its own: from its menu, or a middle click on its row or rectangle. A file has no tab to
    /// open; its folder is what "show in folder" is for.
    fn open_in_new_tab(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(t) = &self.tree
            && t.is_dir(id)
        {
            cx.emit(DiskEvent::OpenInNewTab(t.path(id)));
        }
    }

    /// What Del deletes here: the selected items, while the tab that shows them is in front.
    pub(crate) fn selected_paths(&self) -> Vec<PathBuf> {
        let Some(t) = self.tree.as_ref().filter(|_| self.tab == Tab::Usage) else { return Vec::new() };
        self.picked().into_iter().map(|id| t.path(id)).collect()
    }

    /// These are gone from the disk: they leave the analysis, and their sizes the folders above them, without a new scan.
    fn drop_gone(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return };
        let ids: Vec<u32> = gone.iter().filter_map(|p| tree.find(p)).filter(|&id| id != 0).collect();
        if ids.is_empty() {
            return;
        }
        let t = Arc::make_mut(tree);
        for id in ids {
            if t.lies_in(self.cur, id) {
                self.cur = t.parent(id).unwrap_or(0);
            }
            t.remove(id);
        }
        self.ahead.clear();
        self.selected.clear();
        self.anchor = None;
        self.hover = None;
        self.refresh_kids();
        cx.notify();
    }

    fn context_menu(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = &self.tree else { return };
        let is_dir = t.is_dir(id);
        // the menu of a picked item is the whole selection's; of another one, that item's alone
        if !self.selected.contains(&id) {
            self.selected = vec![id];
            self.anchor = Some(id);
        }
        cx.notify();
        let me = cx.entity().downgrade();
        let mut items = Vec::new();
        {
            let me = me.clone();
            let label = if is_dir { t!("Bu klasöre git") } else { t!("Aç") };
            items.push(Item::action(label, MenuIcon::Lucide(if is_dir { L::FolderOpen } else { L::SquareArrowOutUpRight }), move |_, cx| {
                let _ = me.update(cx, |v, cx| v.activate(id, 2, cx));
            }));
        }
        if is_dir {
            let me = me.clone();
            items.push(Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), move |_, cx| {
                let _ = me.update(cx, |v, cx| v.open_in_new_tab(id, cx));
            }));
        }
        items.push(Item::action(t!("Klasörde göster"), MenuIcon::Lucide(L::FolderSearch), {
            let me = me.clone();
            move |_, cx| {
                let _ = me.update(cx, |v, cx| v.show_in_folder(id, cx));
            }
        }));
        items.push(Item::Separator);
        let delete = Item::action(t!("Sil"), MenuIcon::Lucide(L::Trash), move |_, cx| {
            let _ = me.update(cx, |v, cx| cx.emit(DiskEvent::Delete(v.selected_paths())));
        });
        items.push(delete.hint("Del"));
        fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    // ---------- treemap layout

    /// Rectangles for the current folder inside `w` x `h`.
    fn layout(&mut self, w: f32, h: f32) -> &[Cell] {
        let key = (self.cur, self.metric, w as i32, h as i32);
        if self.cells.as_ref().is_none_or(|(k, _)| *k != key) {
            let cells = self.tree.as_ref().map(|t| build_cells(t, self.metric, &self.kids, w, h)).unwrap_or_default();
            self.cells = Some((key, cells));
        }
        self.cells.as_ref().map(|(_, c)| c.as_slice()).unwrap_or(&[])
    }
}

/// After a deletion of ours: what is really gone (looked at off this thread) leaves the analyses that are open, which would count
/// it until F5 (issue 2985).
pub(crate) fn forget_deleted(cx: &mut App, paths: Vec<PathBuf>) {
    let open = crate::workspace::open_analyses(cx);
    if open.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let gone: Vec<PathBuf> =
            cx.background_spawn(async move { paths.into_iter().filter(|p| std::fs::symlink_metadata(p).is_err()).collect() }).await;
        for view in open {
            let _ = view.update(cx, |v, cx| v.drop_gone(&gone, cx));
        }
    })
    .detach();
}

fn build_cells(t: &DiskTree, m: Metric, kids: &[u32], w: f32, h: f32) -> Vec<Cell> {
    let mut out = Vec::new();
    let weights: Vec<u64> = kids.iter().map(|&k| t.weight(k, m)).collect();
    let rects = squarify(&weights, Rect::new(0., 0., w, h));
    for (&id, r) in kids.iter().zip(rects) {
        if r.w < MIN_RECT || r.h < MIN_RECT {
            continue;
        }
        let r = r.inset(1.);
        out.push(Cell { id, rect: r, head: false, nested: false });
        if !t.is_dir(id) || r.w < NEST_MIN.0 || r.h < NEST_MIN.1 {
            continue;
        }
        // the folder's children inside it, below its name strip
        let inner = Rect::new(r.x + 3., r.y + HEAD_H, (r.w - 6.).max(0.), (r.h - HEAD_H - 3.).max(0.));
        let sub = t.sorted_children(id, m);
        let sw: Vec<u64> = sub.iter().map(|&k| t.weight(k, m)).collect();
        out.push(Cell { id, rect: Rect::new(r.x, r.y, r.w, HEAD_H), head: true, nested: false });
        for (&c, cr) in sub.iter().zip(squarify(&sw, inner)) {
            if cr.w >= MIN_RECT && cr.h >= MIN_RECT {
                out.push(Cell { id: c, rect: cr.inset(0.5), head: false, nested: true });
            }
        }
    }
    out
}

/// A check box as the file list draws it: ticked, a dash (some of the rows), or empty.
fn check_box(id: impl Into<ElementId>, on: bool, some: bool, p: &Palette, label: impl Into<SharedString>) -> Stateful<Div> {
    rf_ui::a11y::checkbox(div().id(id), label, on)
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .cursor_pointer()
        .when(on || some, |d| d.bg(p.accent).border_color(p.accent))
        .when(!on && !some, |d| d.bg(p.card_bg).border_color(p.text_tertiary))
        .when(on, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text)))
        .when(some, |d| d.child(Icon::new(L::Minus).size(px(11.)).text_color(p.accent_text)))
}

fn category_of(t: &DiskTree, id: u32) -> icons::Category {
    if t.is_dir(id) {
        return icons::Category::Folder;
    }
    let name = t.name(id);
    name.rsplit_once('.').map_or(icons::Category::Other, |(_, e)| icons::category_for_ext(&e.to_ascii_lowercase()))
}

fn count(n: u64) -> String {
    crate::bench_view::count(n)
}

impl Render for DiskUsageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let Some(t) = self.tree.as_ref() else {
            return self.render_scanning(&p).into_any_element();
        };
        let metric = self.metric;
        let cur = self.cur;
        let total = t.weight(cur, metric).max(1);

        // ---- header: up button, path, size, metric switch
        let mut crumbs = Vec::new();
        let mut c = cur;
        loop {
            crumbs.push(c);
            match t.parent(c) {
                Some(par) => c = par,
                None => break,
            }
        }
        crumbs.reverse();
        let root_name = {
            let n = rf_core::history::display_name(&self.root);
            if n.is_empty() { self.root.to_string_lossy().into_owned() } else { n }
        };
        let mut path_row = h_flex().gap_1().items_center().min_w_0().overflow_hidden();
        for (i, &c) in crumbs.iter().enumerate() {
            let label = if i == 0 { root_name.clone() } else { t.name(c).to_string() };
            let last = i + 1 == crumbs.len();
            if i > 0 {
                path_row = path_row.child(Icon::new(L::ChevronRight).size(icon::XS).text_color(p.text_tertiary));
            }
            path_row = path_row.child(
                rf_ui::a11y::link(div().id(("crumb", i)), label.clone())
                    .px_1p5()
                    .py_0p5()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .whitespace_nowrap()
                    .when(last, |d| d.font_weight(FontWeight::SEMIBOLD).text_color(p.text))
                    .when(!last, |d| d.text_color(p.text_secondary).cursor_pointer().hover(|s| s.bg(p.hover)).on_click(cx.listener(move |v, _, _, cx| v.go(c, cx))))
                    .child(label),
            );
        }
        let can_up = t.parent(cur).is_some();
        let up_btn = rf_ui::a11y::menu_button(div().id("du-up"), t!("Üst klasör"), can_up)
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .when(can_up, |d| d.cursor_pointer().hover(|s| s.bg(p.hover)).on_click(cx.listener(|v, _, _, cx| v.up(cx))))
            .child(Icon::new(L::ArrowUp).size(icon::MD).text_color(if can_up { p.text } else { p.text_tertiary }));
        let seg = |id: &'static str, label: &'static str, m: Metric| {
            let on = metric == m;
            rf_ui::a11y::toggle_button(div().id(id), label, on)
                .px_2()
                .py_0p5()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text))
                .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(cx.listener(move |v, _, _, cx| v.set_metric(m, cx)))
                .child(label)
        };
        let tab = self.tab;
        let tab_seg = |id: &'static str, label: &'static str, which: Tab| {
            let on = tab == which;
            rf_ui::a11y::tab(div().id(id), label, on)
                .px_2()
                .py_0p5()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text))
                .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(cx.listener(move |v, _, _, cx| v.set_tab(which, cx)))
                .child(label)
        };
        let tabs = h_flex()
            .gap_0p5()
            .p_0p5()
            .rounded(theme::RADIUS_SM)
            .bg(p.pressed)
            .child(tab_seg("t-usage", t!("Kullanım"), Tab::Usage))
            .child(tab_seg("t-dupes", t!("Kopyalar"), Tab::Duplicates));
        let summary = format!(
            "{} · {}",
            format::size(t.weight(cur, metric)),
            format!("{} {}", count(t.files(cur) as u64), t!("dosya"))
        );
        let header = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(tabs)
            .child(up_btn)
            .child(div().flex_1().min_w_0().child(path_row))
            .child(div().text_xs().text_color(p.text_secondary).whitespace_nowrap().child(summary))
            .when(tab == Tab::Usage, |d| d.child(
                h_flex()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.pressed)
                    .child(seg("m-logical", t!("Boyut"), Metric::Logical))
                    .child(seg("m-disk", t!("Diskteki boyut"), Metric::OnDisk)),
            ));
        // the Duplicates tab: the same header (its path is the folder searched), the tab's own view below
        if tab == Tab::Duplicates
            && let Some(d) = self.dupes.clone()
        {
            return v_flex()
                .size_full()
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|v, _: &MouseDownEvent, _, cx| if v.can_back() { v.back(cx); cx.stop_propagation(); }))
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|v, _: &MouseDownEvent, _, cx| if v.can_forward() { v.forward(cx); cx.stop_propagation(); }))
                .child(header)
                .child(div().flex_1().min_h_0().child(d))
                .into_any_element();
        }

        // ---- list
        // One set for the whole frame, instead of a linear scan per row and per cell.
        let selected: std::collections::HashSet<u32> = self.selected.iter().copied().collect();
        let is_selected = |id: u32| selected.contains(&id);
        let images = crate::look::LookManager::images(cx);
        let folder = t.path(cur);
        let mut list = v_flex().id("du-list").flex_1().min_h_0().overflow_y_scroll().p_1();
        for (i, &id) in self.kids.iter().take(LIST_MAX).enumerate() {
            let w = t.weight(id, metric);
            let frac = w as f32 / total as f32;
            let cat = category_of(t, id);
            let is_dir = t.is_dir(id);
            let sel = is_selected(id);
            let real = images.update(cx, |c, cx| c.path_icon(folder.join(t.name(id)), cx));
            let hov = self.hover == Some(id);
            list = list.child(
                rf_ui::a11y::list_item(h_flex().id(("du-row", i)), t.name(id).to_string(), sel)
                    .relative()
                    .h(theme::ROW_H)
                    .px_2()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(p.selection).child(theme::selection_pill(&p)))
                    .when(!sel && hov, |d| d.bg(p.hover))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        let want = on.then_some(id);
                        if *on && v.hover != want || !*on && v.hover == Some(id) {
                            v.hover = want;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.click(id, ev, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |v, _, _, cx| v.open_in_new_tab(id, cx)))
                    .child(
                        check_box(("du-chk", i), sel, false, &p, t.name(id).to_string())
                            // (the press is the box's alone: the row under it would enter the folder)
                            .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                v.toggle(id, cx);
                            }))
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    )
                    .child(match real {
                        Some(picture) => img(picture).size(px(16.)).flex_shrink_0().into_any_element(),
                        None => Icon::new(icons::icon_for(cat)).size(icon::MD).text_color(theme::kind_color(cat, p.dark)).into_any_element(),
                    })
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(t.name(id).to_string()))
                    // (at least this wide: Arabic's "99.9 ميغابايت" needs more and would wrap into a second line)
                    .child(div().min_w(px(76.)).flex_shrink_0().text_right().whitespace_nowrap().text_color(p.text_secondary).child(format::size(w)))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().h(px(4.)).flex_1().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(p.accent).w(relative(frac.clamp(0.0, 1.0)))))
                            .child(div().w(px(34.)).text_xs().text_right().text_color(p.text_tertiary).child(crate::i18n::pct(frac * 100.))),
                    )
                    .child(div().w(px(54.)).flex_shrink_0().text_xs().text_right().text_color(p.text_tertiary).when(is_dir, |d| d.child(count(t.files(id) as u64)))),
            );
        }
        let hidden = self.kids.len().saturating_sub(LIST_MAX);
        if hidden > 0 {
            list = list.child(div().px_2().py_1().text_xs().text_color(p.text_tertiary).child(format!("+{} {}", count(hidden as u64), t!("öğe daha"))));
        }
        if self.kids.is_empty() {
            list = list.child(div().p_4().text_sm().text_color(p.text_tertiary).child(t!("Bu klasör boş")));
        }

        // ---- the bar above the list: every row at once, and what is picked
        let picked = self.picked();
        let picked_weight: u64 = picked.iter().map(|&id| t.weight(id, metric)).sum();
        let shown = self.kids.len().min(LIST_MAX);
        let all = shown > 0 && self.kids.iter().take(LIST_MAX).all(|&k| is_selected(k));
        let any = !self.selected.is_empty();
        let select_bar = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .text_sm()
            .child(
                check_box("du-chk-all", all, any && !all, &p, t!("Tümünü seç")).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| if all { v.select_none(cx) } else { v.select_all(cx) }),
                ),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(p.text_secondary).child(if any {
                format!("{}  ·  {}", crate::i18n::items_selected(picked.len()), format::size(picked_weight))
            } else {
                t!("Tümünü seç").to_string()
            }))
            .when(any, |d| {
                d.child(
                    rf_ui::a11y::button(h_flex().id("du-delete"), t!("Sil"))
                        .px_2()
                        .py_0p5()
                        .gap_1()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.pressed)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .child(Icon::new(L::Trash).size(px(13.)))
                        .child(t!("Sil"))
                        .on_click(cx.listener(|v, _, _, cx| cx.emit(DiskEvent::Delete(v.selected_paths())))),
                )
            });

        // ---- treemap
        let (aw, ah) = (f32::from(self.area.width), f32::from(self.area.height));
        let hover = self.hover;
        let dark = p.dark;
        let folder_bg = if dark { hsla(0., 0., 1., 0.07) } else { hsla(0., 0., 0., 0.06) };
        let folder_head = if dark { hsla(0., 0., 1., 0.12) } else { hsla(0., 0., 0., 0.10) };
        let cells: Vec<(u32, Rect, bool, bool)> = self.layout(aw, ah).iter().map(|c| (c.id, c.rect, c.head, c.nested)).collect();
        let head_ids: std::collections::HashSet<u32> = cells.iter().filter(|c| c.2).map(|c| c.0).collect();
        let t = self.tree.as_ref().expect("tree");
        let mut map = div().relative().size_full().overflow_hidden();
        // a folder's label is measured as it is drawn, to tell how much of "name  size  share" fits (issue 1217)
        let xs = px(f32::from(window.rem_size()) * 0.75);
        let style = window.text_style();
        let measure = |s: &str| f32::from(window.text_system().layout_line(s, xs, &[style.to_run(s.len())], None).width);
        for (i, &(id, r, head, nested)) in cells.iter().enumerate() {
            let is_dir = t.is_dir(id);
            let cat = category_of(t, id);
            let lit = hover == Some(id) || is_selected(id);
            let base = if is_dir {
                if head { folder_head } else { folder_bg }
            } else {
                let mut c = theme::kind_color(cat, dark);
                c.a = if lit { 1.0 } else { 0.82 };
                c
            };
            let mut cell = rf_ui::a11y::list_item(div().id(("du-cell", i)), t.name(id).to_string(), is_selected(id))
                .absolute()
                .left(px(r.x))
                .top(px(r.y))
                .w(px(r.w))
                .h(px(r.h))
                .rounded(px(if r.w > 14. && r.h > 14. { 4. } else { 1.5 }))
                .overflow_hidden()
                .bg(base)
                // every tile has its 1 px border, clear when it shows none: one added only under the pointer moved the text by a pixel
                // (a Discord report)
                .when(!head, |d| {
                    d.border_1().border_color(if lit {
                        p.text_secondary
                    } else if is_dir && !nested {
                        p.border
                    } else {
                        gpui::transparent_black()
                    })
                })
                .cursor_pointer()
                .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                    let want = on.then_some(id);
                    if *on && v.hover != want || !*on && v.hover == Some(id) {
                        v.hover = want;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.click(id, ev, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |v, _, _, cx| v.open_in_new_tab(id, cx)));
            // a folder's body sits behind its children: only its strip and the empty part take
            // clicks, which is the same folder either way
            let label_color = if is_dir { p.text } else { gpui::white() };
            let weight = t.weight(id, metric);
            let share = || t.parent(id).and_then(|up| share_text(weight, t.weight(up, metric)));
            // a folder shows its size and share after its name as far as they fit, the share first to go (issue 1217); the strip is
            // semibold, measured in the regular weight, hence the slack
            let fits = |room: f32, share: Option<&str>| {
                let (name, size) = (measure(t.name(id)), measure(&format::size(weight)));
                label_parts(name + 4., size, share.map_or(f32::INFINITY, measure), 6., room)
            };
            if head {
                let share = share();
                let (_, with_share) = fits(r.w - 12., share.as_deref());
                cell = cell.px_1p5().flex().items_center().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(label_color).whitespace_nowrap().child(div().min_w_0().overflow_hidden().text_ellipsis().child(t.name(id).to_string()))
                    // (the size keeps its room: in a narrow column it was the part cut off, issue 1217)
                    .child(div().flex_shrink_0().ml_1p5().child(format::size(weight)))
                    .when_some(share.filter(|_| with_share), |d, s| d.child(div().flex_shrink_0().ml_1p5().opacity(0.7).child(s)));
            } else if !is_dir && r.w > 44. && r.h > 20. {
                // the size first and the name under it when there is room: a small tile showed a cut name and no size (issue 1217)
                let two = r.h > 36.;
                cell = cell
                    .p_1()
                    .text_xs()
                    .text_color(label_color)
                    .child(div().overflow_hidden().whitespace_nowrap().child(format::size(t.weight(id, metric))))
                    .when(two, |d| d.child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().opacity(0.85).child(t.name(id).to_string())));
            } else if is_dir && !head && !head_ids.contains(&id) && r.w > 44. && r.h > 20. {
                // a folder without room for its children (or one inside another folder): its name, and its size and share when they fit
                // (issue 1217: a 40 px high folder read just "z")
                let share = share();
                let (with_size, with_share) = fits(r.w - 10., share.as_deref());
                cell = cell
                    .p_1()
                    .flex()
                    .items_start()
                    .text_xs()
                    .text_color(label_color)
                    .whitespace_nowrap()
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().child(t.name(id).to_string()))
                    .when(with_size, |d| d.child(div().flex_shrink_0().ml_1p5().child(format::size(weight))))
                    .when_some(share.filter(|_| with_share), |d, s| d.child(div().flex_shrink_0().ml_1p5().opacity(0.7).child(s)));
            }
            // every tile tells its name, size and share of its folder under the pointer, however small it is (issue 1217)
            // Keep the scan free to change in place. Only the hovered tile needs its text.
            let tree = Arc::downgrade(t);
            cell = cell.tooltip(move |_, cx| {
                let Some(t) = tree.upgrade() else { return cx.new(|_| gpui::EmptyView).into() };
                let tip = match t.parent(id).and_then(|up| share_text(weight, t.weight(up, metric))) {
                    Some(share) => format!("{}\n{}  ·  {share}", t.name(id), format::size(weight)),
                    None => format!("{}\n{}", t.name(id), format::size(weight)),
                };
                rf_ui::tooltip::text(tip, cx)
            });
            map = map.child(cell);
        }
        let this = cx.entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |v, cx| {
                    let ch = v.area != bounds.size;
                    if ch {
                        v.area = bounds.size;
                        cx.notify();
                    }
                    ch
                });
                if changed {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // ---- footer: what is under the pointer
        let focus = hover.or(self.selected.last().copied()).unwrap_or(cur);
        let foot = {
            let path = t.path(focus);
            let mut s = format!("{}  ·  {}", path.to_string_lossy(), crate::rtl::size_after_name(&format::size(t.weight(focus, metric))));
            if t.is_dir(focus) {
                s.push_str(&format!("  ·  {}", format!("{} {}", count(t.files(focus) as u64), t!("dosya"))));
            }
            if t.skipped() > 0 && focus == 0 {
                s.push_str(&format!("  ·  {} {}", t.skipped(), t!("klasör okunamadı")));
            }
            s
        };

        v_flex()
            .size_full()
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|v, _: &MouseDownEvent, _, cx| if v.can_back() { v.back(cx); cx.stop_propagation(); }))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|v, _: &MouseDownEvent, _, cx| if v.can_forward() { v.forward(cx); cx.stop_propagation(); }))
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move(cx.listener(|v, e: &DragMoveEvent<ListResize>, _, cx| {
                        let wanted = f32::from(e.event.position.x - e.bounds.left());
                        let most = (f32::from(e.bounds.size.width) - MAP_MIN_W).max(LIST_MIN_W);
                        let width = wanted.clamp(LIST_MIN_W, most).round();
                        if v.list_width != Some(width) {
                            v.list_width = Some(width);
                            cx.notify();
                        }
                    }))
                    // (kept once the divider is let go, not at every move of the mouse)
                    .on_drop(cx.listener(|v, _: &ListResize, _, cx| {
                        if let Some(width) = v.list_width.take() {
                            crate::settings::update(cx, |s| s.disk_list_width = width);
                        }
                    }))
                    .child(v_flex().w(px(self.list_width.unwrap_or(cx.global::<crate::settings::Settings>().disk_list_width))).flex_shrink_0().h_full().border_r_1().border_color(p.divider).child(select_bar).child(list))
                    .child(
                        div()
                            .id("du-divider")
                            .w(px(5.))
                            .ml(px(-3.))
                            .flex_shrink_0()
                            .h_full()
                            .cursor_col_resize()
                            .hover(|s| s.bg(p.accent))
                            .on_drag(ListResize, |_, _, _, cx| cx.new(|_| ListGhost)),
                    )
                    .child(div().relative().flex_1().min_w_0().h_full().p_2().child(div().relative().size_full().child(probe).child(map))),
            )
            .child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(p.divider)
                    .text_xs()
                    .text_color(p.text_secondary)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(foot),
            )
            .into_any_element()
    }
}

impl DiskUsageView {
    fn render_scanning(&self, p: &Palette) -> impl IntoElement {
        let (entries, bytes) = self.progress;
        let secs = self.started.elapsed().as_secs();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Icon::new(L::ChartPie).size(px(40.)).text_color(p.accent))
            .child(div().text_color(p.text).child(t!("Disk kullanımı hesaplanıyor…")))
            .child(div().text_sm().text_color(p.text_secondary).child(format!("{} {} · {} · {} s", count(entries), t!("öğe"), format::size(bytes), secs)))
            .child(div().text_xs().text_color(p.text_tertiary).child(t!("Sekmeyi kapatmak taramayı durdurur")))
    }
}

/// Which of a folder label's size and share fit in `room` px after its name (widths in px, `gap` before each): the size when the
/// name and it fit, the share only when all three do; a label too short for the size keeps just the name (issue 1217). Pure.
fn label_parts(name: f32, size: f32, share: f32, gap: f32, room: f32) -> (bool, bool) {
    let with_size = name + gap + size;
    let size_fits = with_size <= room;
    (size_fits, size_fits && with_size + gap + share <= room)
}

/// The share `part` has of `whole`, for a tile's tooltip: whole percents written as the list beside writes them (`i18n::pct`), and
/// "<1%" for a sliver that would read 0%.
fn share_text(part: u64, whole: u64) -> Option<String> {
    if whole == 0 {
        return None;
    }
    let pct = part as f64 * 100.0 / whole as f64;
    Some(if part > 0 && pct < 1.0 { format!("<{}", crate::i18n::pct(1.0)) } else { crate::i18n::pct(pct.round() as f32) })
}

#[cfg(test)]
mod share_tests {
    #[test]
    fn a_tile_share_is_in_whole_percents_and_a_sliver_is_not_zero() {
        use super::share_text;
        use crate::i18n::pct;
        assert_eq!(share_text(9, 100), Some(pct(9.0)));
        assert_eq!(share_text(1, 1000), Some(format!("<{}", pct(1.0))));
        assert_eq!(share_text(0, 1000), Some(pct(0.0)));
        assert_eq!(share_text(5, 5), Some(pct(100.0)));
        assert_eq!(share_text(994, 1000), Some(pct(99.0)), "rounded, not cut");
        assert_eq!(share_text(5, 0), None);
    }

    #[test]
    fn a_folder_label_drops_the_share_then_the_size_and_keeps_the_name() {
        use super::label_parts;
        // name 20, size 40, share 20, gaps 6: name+size needs 66, all three 92
        assert_eq!(label_parts(20., 40., 20., 6., 200.), (true, true));
        assert_eq!(label_parts(20., 40., 20., 6., 92.), (true, true), "exactly enough");
        assert_eq!(label_parts(20., 40., 20., 6., 91.), (true, false));
        assert_eq!(label_parts(20., 40., 20., 6., 66.), (true, false));
        assert_eq!(label_parts(20., 40., 20., 6., 65.), (false, false), "too short for both keeps the name");
        assert_eq!(label_parts(20., 40., f32::INFINITY, 6., 1000.), (true, false), "no share to show");
    }
}
