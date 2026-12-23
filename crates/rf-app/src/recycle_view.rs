//! Recycle Bin page: list deleted items, restore, empty. All shell work off the UI thread.
//! The list sorts by any column (a click on its header; again for the other direction) and
//! filters by a text typed in the search box (name or original location).
//! "Kalıcı olarak sil" removes the selected items from the bin for good (Delete or Shift+Delete, the
//! menu, the button) after a confirmation of ours; the bin's own settings open as a small dialog
//! (`recycle_settings_view`). Right click opens our menu.

use crate::t;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures::{SinkExt, StreamExt};
use rf_ui::input::{InputEvent, InputState};
use rf_ui::scrollbar::Scrollbar;
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::format;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::recycle::RecycleItem;

use crate::actions::{CutItems, DeleteItems, DeletePermanently, ExtendFirst, ExtendLast, ExtendLeft, ExtendNext, ExtendPageDown, ExtendPageUp, ExtendPrev, ExtendRight, InvertSelection, PageDown, PageUp, SelectAll, SelectFirst, SelectLast, SelectLeft, SelectNext, SelectPrev, SelectRight};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::image_cache::ImageCache;
use crate::recycle_settings_view::{BinDialogEvent, BinSettingsDialog, Store};
use crate::recycle_text;
use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Location,
    Deleted,
    Size,
}

const MIN_NAME_WIDTH: f32 = 120.;

struct ResizeColumn {
    column: Col,
    start_x: Pixels,
    width: f32,
    name_width: f32,
}

/// The state the command bar over the page is drawn from, read off the page in one go.
pub(crate) struct BinBar {
    /// A shown row is selected (the same rule the commands act by).
    pub has_sel: bool,
    pub busy: bool,
    /// The bin is still being read: the count so far is not all of it yet.
    pub loading: bool,
    /// The bin listed nothing.
    pub empty: bool,
    /// All the items the bin listed, and the rows the search lets through.
    pub count: usize,
    pub shown: usize,
    pub total: u64,
    /// What the last command did, and whether it is a problem.
    pub status: Option<(String, bool)>,
}

struct ResizeGhost;

impl Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn name_cell(cell: Div, width: Option<f32>) -> Div {
    match width {
        Some(width) => cell.w(px(width)).flex_shrink_0(),
        None => cell.flex_1().min_w(px(MIN_NAME_WIDTH)),
    }
}

/// A selection box: where the press was and where the pointer is, in the list's content coordinates (scrolled with the rows), and the
/// selection it adds to.
struct Band {
    start: Point<Pixels>,
    cur: Point<Pixels>,
    base: HashSet<usize>,
}

pub struct RecycleView {
    /// Shared with the background task that puts the rows in order (the search box asks for it at every key, and a bin of 130,000
    /// items takes a moment to filter and sort: that must not hold the interface thread).
    items: Rows,
    /// The rows shown: indices into `items`, filtered and in sort order.
    order: Vec<usize>,
    /// Indices into `items`.
    selected: HashSet<usize>,
    /// The row a Shift+click counts from (the last row clicked plainly or with Ctrl).
    anchor: Option<usize>,
    /// The row the keyboard is on (issue 4440): the last row clicked or landed on by an arrow key. A Shift+arrow counts
    /// its step from here while the anchor stays where the run began.
    cursor: Option<usize>,
    /// A plain press on a row, while the button is held: the place in `order` it was on. Moving over other rows selects the run
    /// between (`rf_core::recycle_bin::sweep_selection`).
    sweep: Option<usize>,
    /// A plain press on a row that was already selected, while the button is held: that row and where the press was. Moving the
    /// pointer a few pixels drags the selection out of the bin (issue 1817); let go without that, the row alone is selected.
    drag_from: Option<(usize, Point<Pixels>)>,
    /// A selection box drawn from the list's empty space (issue 200), while the button is held.
    band: Option<Band>,
    /// A row took the press now being handled (the list under it does not start a box then).
    row_hit: bool,
    scroll: UniformListScrollHandle,
    sort: (Col, bool),
    name_width: Option<f32>,
    location_width: f32,
    deleted_width: f32,
    size_width: f32,
    column_scroll: ScrollHandle,
    column_resize: Option<ResizeColumn>,
    /// The search box (made at the first draw: it needs the window).
    search: Option<Entity<InputState>>,
    _search_sub: Option<Subscription>,
    activity: Activity,
    incomplete: bool,
    sort_lock: Arc<futures::lock::Mutex<()>>,
    _task: Option<Task<()>>,
    /// Tells the reading of the bin that is still going to stop (a new `reload` replaces it).
    cancel: Option<Arc<AtomicBool>>,
    /// Counts the readings of the bin, so that what an older one sends is not taken for the newer one's.
    load_gen: u64,
    /// Rejects obsolete search results, including those waiting for the previous sort to finish.
    arrange_gen: Arc<AtomicU64>,
    /// The view takes the keyboard once, so Delete and Shift+Delete reach it (and not the folder list behind it).
    focus: FocusHandle,
    took_focus: bool,
    /// What the last command did, under the title; `true` = it is a problem.
    status: Option<(String, bool)>,
    /// The bin's settings dialog, while it is open.
    settings: Option<Entity<BinSettingsDialog>>,
    _settings_sub: Option<Subscription>,
    /// The shared cache of the shell's own icons: a row asks it for the picture of the item's stored copy.
    images: Entity<ImageCache>,
    _images_sub: Subscription,
    /// Watches on the bin's folders while this page lives, so that a bin emptied or filled from anywhere (the Dock's menu, the desktop
    /// icon, Explorer, another program) shows here at once (issue 3193).
    _bin_watches: Vec<rf_win::watch::DirWatch>,
    _bin_task: Option<Task<()>>,
}

/// The rows to show: those matching `query` (name or original location, case-insensitive), by
/// `col` (`desc` = the other way round; names break ties).
fn arrange(items: &Rows, query: &str, col: Col, desc: bool) -> Vec<usize> {
    let q = rf_core::entry::fold_case(query.trim());
    let mut v: Vec<usize> = (0..items.len()).filter(|&i| matches(&items[i], &q)).collect();
    v.sort_by(|&a, &b| {
        let (x, y) = (&items[a], &items[b]);
        let o = match col {
            Col::Name => std::cmp::Ordering::Equal,
            Col::Location => rf_core::sort::natural_cmp(&x.original_location, &y.original_location),
            Col::Deleted => x.deleted_ms.cmp(&y.deleted_ms),
            Col::Size => x.size.cmp(&y.size),
        }
        .then_with(|| rf_core::sort::natural_cmp(&x.name, &y.name));
        if desc { o.reverse() } else { o }
    });
    v
}

/// Whether the search box's text `q` (already folded and trimmed) lets the row of `it` through.
fn matches(it: &RecycleItem, q: &str) -> bool {
    q.is_empty() || rf_core::entry::fold_case(&it.name).contains(q) || rf_core::entry::fold_case(&it.original_location).contains(q)
}

/// How many items the reading of the bin hands to the page at a time.
const BATCH: usize = 1000;

#[derive(Default)]
struct Activity {
    loading: bool,
    busy: bool,
    arranging: bool,
}

impl Activity {
    fn begin_load(&mut self) {
        self.loading = true;
        self.arranging = false;
    }

    fn blocked(&self) -> bool {
        self.busy || self.arranging
    }
}

/// A search snapshot shares immutable batches with the list. Only the last batch can be short (issue 2113).
#[derive(Clone, Default)]
struct Rows {
    batches: Vec<Arc<[RecycleItem]>>,
    len: usize,
    total: u64,
}

impl Rows {
    fn push(&mut self, batch: Vec<RecycleItem>) {
        debug_assert!(self.len % BATCH == 0 && batch.len() <= BATCH);
        self.len += batch.len();
        self.total = batch.iter().fold(self.total, |sum, item| sum.saturating_add(item.size));
        self.batches.push(batch.into());
    }

    fn append_visible(&mut self, batch: Vec<RecycleItem>, query: &str, shown: &mut Vec<usize>) {
        let q = rf_core::entry::fold_case(query.trim());
        let from = self.len;
        self.push(batch);
        shown.extend((from..self.len).filter(|&i| matches(&self[i], &q)));
    }

    fn len(&self) -> usize { self.len }
    fn is_empty(&self) -> bool { self.len == 0 }

    fn get(&self, i: usize) -> Option<&RecycleItem> {
        self.batches.get(i / BATCH)?.get(i % BATCH)
    }
}

impl std::ops::Index<usize> for Rows {
    type Output = RecycleItem;
    fn index(&self, i: usize) -> &Self::Output {
        &self.batches[i / BATCH][i % BATCH]
    }
}

/// Batches appended since the snapshot already used this query. An older request may never publish its rows.
fn apply_order(current: u64, turn: u64, shown: &mut Vec<usize>, previous_len: usize, mut order: Vec<usize>) -> bool {
    if current != turn {
        return false;
    }
    order.extend_from_slice(&shown[previous_len..]);
    *shown = order;
    true
}

impl RecycleView {
    pub fn new(images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        // (an icon arrives later than the row: the page draws again when the cache has news)
        let _images_sub = cx.observe(&images, |_, _, cx| cx.notify());
        let mut this = Self {
            items: Rows::default(),
            order: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            sweep: None,
            drag_from: None,
            band: None,
            row_hit: false,
            scroll: UniformListScrollHandle::new(),
            // newest deleted first, as before
            sort: (Col::Deleted, true),
            name_width: None,
            location_width: 260.,
            deleted_width: 130.,
            size_width: 90.,
            column_scroll: ScrollHandle::new(),
            column_resize: None,
            search: None,
            _search_sub: None,
            activity: Activity::default(),
            incomplete: false,
            sort_lock: Arc::new(futures::lock::Mutex::new(())),
            _task: None,
            cancel: None,
            load_gen: 0,
            arrange_gen: Arc::new(AtomicU64::new(0)),
            focus: cx.focus_handle(),
            took_focus: false,
            status: None,
            settings: None,
            _settings_sub: None,
            images,
            _images_sub,
            _bin_watches: Vec::new(),
            _bin_task: None,
        };
        this.reload(cx);
        this.watch_bin(cx);
        this
    }

    /// Reads the bin again whenever its folders change (issue 3193: after the Recycle Bin was emptied from the Dock or the desktop
    /// icon, the page that was already open kept listing the old items; only our own buttons and a tab switch read the bin again, and
    /// the bin sends no notice we listen to). The folders are those the Dock and the desktop icon watch (`existing_bin_dirs`); a drive
    /// whose bin folder does not exist yet has nothing to show.
    fn watch_bin(&mut self, cx: &mut Context<Self>) {
        let (tx, mut pokes) = futures::channel::mpsc::unbounded::<()>();
        self._bin_task = Some(cx.spawn(async move |this, cx| {
            // (looking at the drives is not for the interface thread)
            let dirs = cx.background_spawn(async { rf_win::desktop::binwatch::existing_bin_dirs() }).await;
            let watches: Vec<rf_win::watch::DirWatch> = dirs
                .iter()
                .filter_map(|dir| {
                    let poke = tx.clone();
                    rf_win::watch::watch_dir(dir, std::time::Duration::from_millis(400), move || {
                        let _ = poke.unbounded_send(());
                    })
                    .map_err(|e| log::warn!("recycle bin: {} not watched: {e}", dir.display()))
                    .ok()
                })
                .collect();
            drop(tx);
            if this.update(cx, |v, _| v._bin_watches = watches).is_err() {
                return;
            }
            while pokes.next().await.is_some() {
                // (a command of this page reads the bin again itself when it is done)
                if this.update(cx, |v, cx| if !v.activity.busy { v.reload(cx) }).is_err() {
                    return;
                }
            }
        }));
    }

    /// Reads the bin again, off the UI thread and a batch at a time (issue 2113): the rows of what has been read so far are shown while the
    /// rest is still coming (the shell's own listing of a bin of 125,000 items took half an hour, and nothing was drawn until it
    /// was over). The order the rows are shown in is made off the UI thread too, once the reading is over.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.cancel.take() {
            old.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(Arc::clone(&cancel));
        self.load_gen += 1;
        let reading = self.load_gen;
        // (an ordering still on its way is for rows that are gone now)
        self.arrange_gen.fetch_add(1, Ordering::Relaxed);
        self.activity.begin_load();
        self.incomplete = false;
        self.items = Rows::default();
        self.order.clear();
        self.selected.clear();
        self.reset_gesture();
        // Bound the queue when disk reads run ahead of painting. Closing the receiver releases a blocked send.
        let (mut tx, mut rx) = futures::channel::mpsc::channel(3);
        let work = cx.background_spawn(async move {
            rf_win::recycle::load_records(BATCH, &|| cancel.load(Ordering::Relaxed), &mut |batch| {
                if futures::executor::block_on(tx.send(batch)).is_err() {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                if this.update(cx, |v, cx| {
                    if v.load_gen == reading {
                        v.push_batch(batch, cx);
                    }
                }).is_err() {
                    return;
                }
            }
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != reading {
                    return;
                }
                v.activity.loading = false;
                // A command may have started while the first rows were visible. Only its completion clears busy.
                let complete = match result {
                    Ok(report) => {
                        if report.skipped + report.errors > 0 {
                            log::warn!("recycle bin: {} invalid pairs, {} read errors", report.skipped, report.errors);
                        }
                        report.errors == 0
                    }
                    Err(e) => {
                        log::warn!("recycle bin: {e:#}");
                        false
                    }
                };
                if complete || !v.items.is_empty() {
                    crate::workspace::set_recycle_full(!v.items.is_empty(), cx);
                }
                v.incomplete = !complete;
                v.rearrange(false, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn reset_gesture(&mut self) {
        self.anchor = None;
        self.cursor = None;
        self.sweep = None;
        self.drag_from = None;
        self.band = None;
    }

    fn query(&self, cx: &App) -> String {
        self.search.as_ref().map(|s| s.read(cx).value().to_string()).unwrap_or_default()
    }

    fn push_batch(&mut self, batch: Vec<RecycleItem>, cx: &mut Context<Self>) {
        self.items.append_visible(batch, &self.query(cx), &mut self.order);
        cx.notify();
    }

    fn display_status(&self) -> Option<(String, bool)> {
        self.status.clone().or_else(|| self.incomplete.then(|| (t!("Geri Dönüşüm Kutusu'nun tamamı okunamadı").to_string(), true)))
    }

    // Issue 2113: re-filter the existing rows even during loading. Do not act on an old selection
    // while the query is changing. A final pass sorts the whole list after the last batch.
    fn rearrange(&mut self, typing: bool, cx: &mut Context<Self>) {
        let turn = self.arrange_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.activity.arranging = true;
        self.reset_gesture();
        if typing {
            self.order.clear();
            self.selected.clear();
        }
        let previous_len = self.order.len();
        let items = self.items.clone();
        let (query, sort) = (self.query(cx), self.sort);
        let newest = Arc::clone(&self.arrange_gen);
        let lock = Arc::clone(&self.sort_lock);
        cx.spawn(async move |this, cx| {
            if typing {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            }
            if newest.load(Ordering::Relaxed) != turn {
                return;
            }
            let order = cx.background_spawn(async move {
                // At most one full sort per view. Waiting requests check their generation again.
                let _guard = lock.lock().await;
                (newest.load(Ordering::Relaxed) == turn).then(|| arrange(&items, &query, sort.0, sort.1))
            }).await;
            let Some(order) = order else { return };
            let _ = this.update(cx, |v, cx| {
                if apply_order(v.arrange_gen.load(Ordering::Relaxed), turn, &mut v.order, previous_len, order) {
                    v.activity.arranging = false;
                    v.reset_gesture();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The search box over the list, made at the first ask (it needs the window): by the page, or by the command bar over it, which is
    /// drawn before the page.
    pub(crate) fn search_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        match &self.search {
            Some(s) => s.clone(),
            None => {
                let s = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Kutuda ara")));
                self._search_sub = Some(cx.subscribe(&s, |this, _, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        this.rearrange(true, cx);
                        cx.notify();
                    }
                }));
                self.search = Some(s.clone());
                s
            }
        }
    }

    /// What the command bar over the page shows: while that bar is up the page keeps no header of its own (the bar carries the page's
    /// commands, its search box, its count and the last command's answer).
    pub(crate) fn bar(&self) -> BinBar {
        BinBar {
            has_sel: !self.selected.is_empty(),
            busy: self.activity.blocked(),
            loading: self.activity.loading,
            empty: self.items.is_empty(),
            count: self.items.len(),
            shown: self.order.len(),
            total: self.items.total,
            status: self.display_status(),
        }
    }

    /// An arrow key on this page (issue 4440): the selection moves over the shown rows and the row it lands on is
    /// brought into view. The folder list behind the page has the same actions for its own rows; the page is asked
    /// first through `FolderView::bin_key_move` and through its own handlers below, whichever of the two has the
    /// keyboard.
    pub(crate) fn key_move(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        if let Some((selected, anchor, cursor, place)) = rf_core::recycle_bin::key_selection(&self.order, &self.selected, self.anchor, self.cursor, delta, extend) {
            self.selected = selected;
            self.anchor = anchor;
            self.cursor = Some(cursor);
            self.scroll.scroll_to_item(place, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// The keyboard came to the list with Tab (issue 4440, as in a folder): the row it is on is brought into view and
    /// with nothing picked the first row is selected so the move of the keyboard can be seen.
    pub(crate) fn keyboard_entered(&mut self, cx: &mut Context<Self>) {
        if self.order.is_empty() {
            return;
        }
        let place = self.cursor.and_then(|row| self.order.iter().position(|r| *r == row)).or_else(|| self.anchor.and_then(|row| self.order.iter().position(|r| *r == row))).or_else(|| self.order.iter().position(|r| self.selected.contains(r)));
        let place = match place {
            Some(place) => place,
            None => {
                let row = self.order[0];
                self.selected = HashSet::from([row]);
                self.anchor = Some(row);
                self.cursor = Some(row);
                0
            }
        };
        self.scroll.scroll_to_item(place, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Ctrl+A on this page: every row that is shown (what the search box hides is left alone).
    pub(crate) fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        self.selected = self.order.iter().copied().collect();
        cx.notify();
    }

    /// Invert selection on this page: every shown row that is not selected.
    pub(crate) fn invert_selection(&mut self, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        self.selected = rf_core::recycle_bin::inverted(&self.order, &self.selected);
        cx.notify();
    }

    /// A click on a column's header: sorts by it; again for the other direction (dates and
    /// sizes start with the newest / biggest).
    fn sort_by(&mut self, col: Col, cx: &mut Context<Self>) {
        self.sort = if self.sort.0 == col { (col, !self.sort.1) } else { (col, matches!(col, Col::Deleted | Col::Size)) };
        self.rearrange(false, cx);
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>, f: impl FnOnce() -> anyhow::Result<()> + Send + 'static) {
        self.activity.busy = true;
        let work = cx.background_spawn(async move {
            rf_win::shell::ensure_com();
            f()
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                if let Err(e) = result {
                    log::warn!("recycle: {e:#}");
                    v.status = Some((e.to_string(), true));
                }
                v.activity.busy = false;
                v.reload(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn restore_selected(&mut self, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        // (only rows that are shown: the same rule as the deletion's)
        let items: Vec<RecycleItem> = rf_core::recycle_bin::command_targets(&self.order, &self.selected).into_iter().filter_map(|i| self.items.get(i).cloned()).collect();
        if !items.is_empty() {
            self.status = None;
            self.run(cx, move || rf_win::recycle::restore(&items));
        }
    }

    /// Drags the selected rows out of the bin, as File Explorer does (issue 1817): let go over a folder (ours or Explorer's), they are
    /// restored there under their own names. The bin is read again when the drag is over, and once more a moment later (a drop on one
    /// of our windows restores on the shell's thread after the drag has ended).
    fn drag_rows_out(&mut self, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        let keys: Vec<String> = rf_core::recycle_bin::command_targets(&self.order, &self.selected)
            .into_iter()
            .filter_map(|i| self.items.get(i))
            .map(|it| it.parsing_path.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        #[cfg(windows)]
        let ui_thread = unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            tid
        };
        #[cfg(not(windows))]
        let ui_thread = 0u32;
        self.activity.busy = true;
        cx.notify();
        rf_win::dnd::drag_asked();
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        rf_win::sta::run_drag(move |owner| {
            if let Err(e) = rf_win::recycle::drag_out(owner, ui_thread, &keys) {
                log::warn!("recycle bin: drag: {e:#}");
            }
            let _ = tx.send(());
        });
        cx.spawn(async move |this, cx| {
            let completed = rx.await.is_ok();
            let Ok(reading) = this.update(cx, |v, cx| {
                v.activity.busy = false;
                v.reload(cx);
                v.load_gen
            }) else { return };
            if completed {
                cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
                let _ = this.update(cx, |v, cx| {
                    if v.load_gen == reading && !v.activity.busy {
                        v.reload(cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Ctrl+X: the selected items go to the clipboard to be pasted into another folder (`rf_win::recycle::cut`).
    fn cut_selected(&mut self, cx: &mut Context<Self>) {
        if self.activity.blocked() {
            return;
        }
        let items: Vec<RecycleItem> = rf_core::recycle_bin::command_targets(&self.order, &self.selected).into_iter().filter_map(|i| self.items.get(i).cloned()).collect();
        if items.is_empty() {
            return;
        }
        self.status = None;
        self.activity.busy = true;
        let (tx, rx) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |_| {
            let _ = tx.send(rf_win::recycle::cut(&items));
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.activity.busy = false;
                if let Ok(Err(e)) = result {
                    v.status = Some((e.to_string(), true));
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    /// Asks with our own dialog (issue 870: Windows' own question and progress window froze, empty, over the glass), then empties.
    pub(crate) fn empty_bin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.items.is_empty() || self.activity.blocked() {
            return;
        }
        let me = cx.entity().downgrade();
        confirm_empty(window, cx, move |cx| {
            let _ = me.update(cx, |v, cx| {
                if v.activity.blocked() {
                    return;
                }
                v.status = None;
                // (asked already: no Windows dialog, no progress window; `run` is off the interface thread)
                v.run(cx, || rf_win::recycle::empty(false));
            });
        });
    }

    /// Delete, Shift+Delete and Ctrl+D reach the page also while the search box has the keyboard (the box does not take the
    /// two last ones); typing there is not a command on the rows, so it is ignored then.
    fn delete_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // (the action is handled here either way, so that it does not travel on to the folder list behind the page)
        cx.stop_propagation();
        if self.search.as_ref().is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)) {
            return;
        }
        self.delete_selected(window, cx);
    }

    /// "Kalıcı olarak sil": asks (our dialog: how many items, that it cannot be undone), then deletes exactly the selected, shown items.
    pub fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.activity.blocked() || self.settings.is_some() {
            return;
        }
        let rows = rf_core::recycle_bin::command_targets(&self.order, &self.selected);
        if rows.is_empty() {
            return;
        }
        let facts = rf_core::recycle_bin::delete_facts(rows.iter().map(|&i| (self.items[i].is_dir, self.items[i].size)));
        let name = (rows.len() == 1).then(|| self.items[rows[0]].name.clone());
        let keys: Vec<String> = rows.iter().map(|&i| self.items[i].parsing_path.clone()).collect();
        let reading = self.load_gen;
        let query = self.query(cx);
        let me = cx.entity().downgrade();
        crate::prompt::show(
            recycle_text::delete_title(),
            Some(recycle_text::delete_message(facts, name.as_deref())),
            None,
            vec![
                crate::prompt::Button::new(t!("Kalıcı olarak sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                    // Sorting the last batch may have completed while the prompt was open. The same
                    // query and listing still identify the confirmed paths, even in a different order.
                    me.update(cx, |v, cx| {
                        if v.activity.busy || v.load_gen != reading || v.query(cx) != query {
                            return Err(t!("Liste değişti. Öğeleri yeniden seçin.").to_string());
                        }
                        v.delete_now(keys.clone(), cx);
                        Ok(())
                    }).unwrap_or(Ok(()))
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// The deletion itself, off the UI thread; the list is read again and the status line says what happened (counted from the
    /// bin's listing before and after, not from the shell's answer alone).
    fn delete_now(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        self.activity.busy = true;
        self.status = None;
        let work = cx.background_spawn(async move { rf_core::recycle_bin::delete_through(&rf_win::recycle::ShellBin::new(&keys), &keys) });
        cx.spawn(async move |this, cx| {
            let report = work.await;
            if report.error.is_some() || report.collateral > 0 {
                log::warn!("recycle delete: requested {}, deleted {}, left {}, collateral {}, error {:?}", report.requested, report.deleted, report.left, report.collateral, report.error);
            }
            let _ = this.update(cx, |v, cx| {
                v.activity.busy = false;
                v.status = Some(recycle_text::delete_status(&report));
                v.reload(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        let store: Store = std::sync::Arc::new(rf_win::recycle_settings::SystemBinSettings);
        let dlg = cx.new(|cx| BinSettingsDialog::new(store, window, cx));
        self._settings_sub = Some(cx.subscribe_in(&dlg, window, |this, _, ev: &BinDialogEvent, window, cx| {
            let BinDialogEvent::Closed(saved) = ev;
            this.settings = None;
            this.status = match saved {
                Some(rf_core::recycle_bin::SaveOutcome::Saved { .. }) => Some((t!("Geri Dönüşüm Kutusu ayarları kaydedildi").to_string(), false)),
                Some(rf_core::recycle_bin::SaveOutcome::Unchanged) => Some((t!("Ayarlarda değişiklik yok").to_string(), false)),
                None => this.status.take(),
            };
            window.focus(&this.focus, cx);
            cx.notify();
        }));
        self.settings = Some(dlg);
        cx.notify();
    }

    /// Our menu: on a row, for the rows selected; on the background, the bin's own commands.
    fn context_menu(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        if let Some(i) = row {
            if !self.selected.contains(&i) {
                self.selected.clear();
                self.selected.insert(i);
            }
            cx.notify();
        }
        let has_sel = !self.selected.is_empty() && !self.activity.blocked();
        let me = cx.entity().downgrade();
        let mut items = Vec::new();
        {
            let me = me.clone();
            items.push(
                Item::action(t!("Geri yükle"), MenuIcon::Lucide(L::Undo2), move |_, cx| {
                    let _ = me.update(cx, |v, cx| v.restore_selected(cx));
                })
                .enabled(has_sel),
            );
        }
        {
            let me = me.clone();
            items.push(
                Item::action(t!("Kes"), MenuIcon::Lucide(L::Scissors), move |_, cx| {
                    let _ = me.update(cx, |v, cx| v.cut_selected(cx));
                })
                .hint("Ctrl+X")
                .enabled(has_sel),
            );
        }
        {
            let me = me.clone();
            items.push(
                Item::action(t!("Kalıcı olarak sil"), MenuIcon::Lucide(L::TrashOff), move |window, cx| {
                    let _ = me.update(cx, |v, cx| v.delete_selected(window, cx));
                })
                .hint("Shift+Del")
                .enabled(has_sel),
            );
        }
        items.push(Item::Separator);
        items.push(Item::action(t!("Geri Dönüşüm Kutusu ayarları…"), MenuIcon::Lucide(L::Settings), move |window, cx| {
            let _ = me.update(cx, |v, cx| v.open_settings(window, cx));
        }));
        fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }
}

fn button(id: &'static str, icon: L, label: &'static str, enabled: bool, p: &Palette) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(30.))
        .px_3()
        .gap_2()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .bg(p.hover)
        .when(enabled, |d| d.hover(|s| s.bg(p.pressed)).cursor_pointer())
        .when(!enabled, |d| d.opacity(0.5))
        .child(Icon::new(icon).size(icon::SM))
        .child(label)
}

/// The kind of a row by its name, for the glyph drawn until the shell's own icon has arrived (or when it cannot be had): a folder only
/// for a real folder, otherwise the file's own kind (a zip is an archive, not a folder).
fn row_category(it: &RecycleItem) -> crate::icons::Category {
    if it.is_dir {
        return crate::icons::Category::Folder;
    }
    let ext = it.name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    crate::icons::category_for_ext(&ext)
}

fn row_icon(it: &RecycleItem) -> L {
    crate::icons::icon_for(row_category(it))
}

/// The shell's own icon for an item, asked of the shared cache for the item's stored copy in the bin (`$R...`, which keeps the
/// extension, so a zip gets the zip icon). `None` while it is being made, or when the item has no stored path.
fn bin_icon(images: &Entity<ImageCache>, it: &RecycleItem, cx: &mut Context<RecycleView>) -> Option<std::sync::Arc<RenderImage>> {
    let path = std::path::Path::new(&it.parsing_path);
    let (dir, name) = (path.parent()?, path.file_name()?.to_str()?);
    let kind = if it.is_dir { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
    let entry = rf_core::Entry::new(name, kind, 0, 0, 0, 0);
    images.update(cx, |c, cx| c.icon(dir, &entry, cx))
}

/// The side of a row's picture or icon slot: a little larger than an icon, so that a deleted photo's thumbnail can be told (discussion
/// 1249: "a small thumbnail so they can see how the graphic looks before restoring"), and the same for every row, so the names line up.
const ROW_PICTURE: f32 = 24.;

/// A deleted picture's or video's own small thumbnail for its row, from its stored copy (`$R...`) through the shared cache; `None` for
/// other items, while it is being made, and with thumbnails switched off.
fn bin_thumb(images: &Entity<ImageCache>, it: &RecycleItem, cx: &mut Context<RecycleView>) -> Option<std::sync::Arc<RenderImage>> {
    use crate::icons::Category;
    if it.is_dir || !matches!(row_category(it), Category::Image | Category::Video) || !cx.global::<crate::settings::Settings>().show_thumbnails {
        return None;
    }
    let path = std::path::Path::new(&it.parsing_path);
    let (dir, name) = (path.parent()?, path.file_name()?.to_str()?);
    let entry = rf_core::Entry::new(name, rf_core::EntryKind::File, 0, 0, 0, 0);
    // (twice the slot: sharp on a high-DPI screen)
    images.update(cx, |c, cx| c.thumbnail(dir, &entry, (ROW_PICTURE * 2.) as u32, cx))
}

/// The picture of a deleted picture or video, under the pointer on its row (discussion 1235: a name alone does not tell which photo it
/// was). Made from the item's stored copy in the bin (`$R...`) by the shared cache; the tip draws again when the picture arrives.
struct BinPictureTip {
    images: Entity<ImageCache>,
    dir: std::path::PathBuf,
    entry: rf_core::Entry,
    name: SharedString,
}

/// The picture's longest side in the tip.
const TIP_PICTURE: u32 = 192;

impl Render for BinPictureTip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use rf_ui::tokens::{space, typography};
        let picture = self.images.update(cx, |c, cx| c.thumbnail(&self.dir, &self.entry, TIP_PICTURE, cx));
        typography::CAPTION.apply(rf_ui::tooltip::card(cx))
            .flex()
            .flex_col()
            .py(space::SM)
            .gap(space::XS)
            .max_w(px(TIP_PICTURE as f32) + space::SM.to_pixels(window.rem_size()) * 2.)
            .text_color(cx.global::<rf_ui::Theme>().text_secondary)
            .child(match picture {
                Some(im) => img(im).max_w(px(TIP_PICTURE as f32)).max_h(px(TIP_PICTURE as f32)).object_fit(ObjectFit::Contain).into_any_element(),
                None => div().size(px(TIP_PICTURE as f32 / 2.)).into_any_element(),
            })
            .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(self.name.clone()))
    }
}

/// The tip for a row, when its item is a picture or a video with a stored copy and thumbnails are on.
fn picture_tip(images: &Entity<ImageCache>, rows: &Rows, i: usize, cx: &App) -> Option<impl Fn(&mut Window, &mut App) -> AnyView + 'static> {
    use crate::icons::Category;
    let it = &rows[i];
    if it.is_dir || !matches!(row_category(it), Category::Image | Category::Video) || !cx.global::<crate::settings::Settings>().show_thumbnails {
        return None;
    }
    // The immutable batch keeps the right item through a sort. Build the cache key only on hover.
    let batch = rows.batches[i / BATCH].clone();
    let images = images.clone();
    Some(move |_: &mut Window, cx: &mut App| -> AnyView {
        let item = &batch[i % BATCH];
        let path = std::path::Path::new(&item.parsing_path);
        let (Some(dir), Some(file)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
            return cx.new(|_| gpui::EmptyView).into();
        };
        let entry = rf_core::Entry::new(file, rf_core::EntryKind::File, 0, 0, 0, 0);
        cx.new(|cx| {
            cx.observe(&images, |_, _, cx| cx.notify()).detach();
            BinPictureTip { images: images.clone(), dir: dir.to_path_buf(), entry, name: SharedString::from(&item.name) }
        })
        .into()
    })
}

impl RecycleView {
    /// The selection box of item `i` (issue 3096): ticked while it is selected and shown while the pointer is over its row.
    /// A press on it adds the item to the selection or takes it out. The bin has its own list so it never drew this box.
    fn selection_check(&self, i: usize, selected: bool, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(("rb-chk", i))
            .size(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .when(selected, |d| d.bg(p.accent).border_color(p.accent))
            .when(!selected, |d| d.bg(p.card_bg).border_color(p.text_tertiary).invisible().group_hover("rbrow", |s| s.visible()))
            .when(selected, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.row_hit = true;
                    if !this.selected.remove(&i) {
                        this.selected.insert(i);
                    }
                    this.anchor = Some(i);
                    this.drag_from = None;
                    this.sweep = None;
                    cx.notify();
                }),
            )
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// Opens DirectLook on the one selected item's stored copy (`$R...`), or closes the DirectLook that is open. False when there was
    /// nothing to do (no single item, a folder, DirectLook switched off).
    fn look_selected(&mut self, cx: &mut Context<Self>) -> bool {
        use std::sync::atomic::Ordering;
        if !cx.global::<crate::settings::Settings>().directlook_enabled {
            return false;
        }
        if crate::folder_view::QUICK_LOOK_OPEN.load(Ordering::Relaxed) {
            crate::look::ipc::send(crate::look::ipc::Msg::Close, false);
            crate::folder_view::QUICK_LOOK_OPEN.store(false, Ordering::Relaxed);
            return true;
        }
        let mut sel = self.selected.iter().copied();
        let (Some(i), None) = (sel.next(), sel.next()) else { return false };
        let Some(it) = self.items.get(i).filter(|it| !it.is_dir && !it.parsing_path.is_empty()) else { return false };
        crate::archive_view::look_send(std::path::PathBuf::from(&it.parsing_path), it.size, false);
        crate::folder_view::QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
        true
    }

    /// Window position -> the list's content coordinates (the rows scroll under it).
    fn content_point(&self, pos: Point<Pixels>) -> Point<Pixels> {
        let st = self.scroll.0.borrow();
        let b = st.base_handle.bounds();
        let off = st.base_handle.offset();
        point(pos.x - b.origin.x - off.x, pos.y - b.origin.y - off.y)
    }

    fn band_moved(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.band.is_none() {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            // the button came up where this view did not hear it
            self.band = None;
            cx.notify();
            return;
        }
        let cur = self.content_point(ev.position);
        let Some(b) = self.band.as_mut() else { return };
        b.cur = cur;
        // (the rows start under the list's padding)
        let pad = f32::from(LIST_PAD);
        let now = rf_core::recycle_bin::band_selection(&self.order, &b.base, f32::from(b.start.y) - pad, f32::from(cur.y) - pad, f32::from(theme::ROW_H));
        self.selected = now;
        cx.notify();
    }

    fn end_press(&mut self, cx: &mut Context<Self>) {
        self.sweep = None;
        // a press on a selected row that never became a drag: a plain click, the row alone
        if let Some((i, _)) = self.drag_from.take() {
            (self.selected, self.anchor) = rf_core::recycle_bin::click_selection(&self.order, &self.selected, self.anchor, i, false, false);
            self.cursor = Some(i);
            cx.notify();
        }
        if self.band.take().is_some() {
            cx.notify();
        }
    }

    fn render_band(&self, p: &Palette) -> Option<AnyElement> {
        let b = self.band.as_ref()?;
        let off = self.scroll.0.borrow().base_handle.offset();
        let (w, h) = ((b.start.x - b.cur.x).abs(), (b.start.y - b.cur.y).abs());
        if w < px(3.) && h < px(3.) {
            return None;
        }
        Some(
            div()
                .absolute()
                .left(b.start.x.min(b.cur.x) + off.x)
                .top(b.start.y.min(b.cur.y) + off.y)
                .w(w)
                .h(h)
                .bg(p.selection)
                .border_1()
                .border_color(p.selection_border)
                .into_any_element(),
        )
    }
}

/// The list's padding (`p_1p5`): the first row's top edge is this far under the list's.
const LIST_PAD: Pixels = px(6.);

impl Render for RecycleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.row_hit = false;
        let p = Palette::for_window(window);
        let total: u64 = self.items.total;
        let has_sel = !self.selected.is_empty();
        let search = self.search_box(window, cx);
        let filtered = self.order.len() != self.items.len();
        let checkboxes = cx.global::<crate::settings::Settings>().show_checkboxes;
        let (sort_col, sort_desc) = self.sort;
        let name_width = Rc::new(Cell::new(self.name_width.unwrap_or(MIN_NAME_WIDTH)));
        let measure_name = Rc::clone(&name_width);
        let col_head = |id: &'static str, label: &'static str, col: Col, width: Option<f32>, cx: &mut Context<Self>| {
            let name_width = Rc::clone(&name_width);
            let resize = div()
                .id(("rb-column-resize", col as usize))
                .absolute()
                .right_0()
                .top_0()
                .w(px(8.))
                .h_full()
                .flex()
                .justify_end()
                .cursor_col_resize()
                .child(div().w(px(1.)).h_full().bg(p.divider))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let name_width = name_width.get();
                    this.column_resize = Some(ResizeColumn { column: col, start_x: ev.position.x, width: width.unwrap_or(name_width), name_width });
                }))
                .on_drag(col, |_, _, _, cx| cx.new(|_| ResizeGhost));
            let label = h_flex()
                .id(id)
                .size_full()
                .pr(px(8.))
                .gap_1()
                .items_center()
                .when(col == Col::Size, |d| d.justify_end())
                .cursor_pointer()
                .hover(|s| s.text_color(p.text))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
                .when(sort_col == col, |d| d.child(Icon::new(if sort_desc { L::ChevronDown } else { L::ChevronUp }).size(icon::XS)))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(col, cx)));
            let cell = div().relative().h_full().child(label).child(resize);
            if col == Col::Name {
                name_cell(cell, width)
            } else {
                cell.w(px(width.unwrap_or_default())).flex_shrink_0()
            }
        };
        let columns = h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .mx_1p5()
            .px_3()
            .gap_2()
            .items_center()
            .text_xs()
            .text_color(p.text_secondary)
            .border_b_1()
            .border_color(p.divider)
            .when(checkboxes, |d| d.child(div().w(px(16.)).flex_shrink_0()))
            .child(div().w(px(ROW_PICTURE)).flex_shrink_0())
            .child(col_head("rb-h-name", t!("Ad"), Col::Name, self.name_width, cx).child(
                canvas(move |bounds, _, _| measure_name.set(f32::from(bounds.size.width)), |_, _, _, _| {}).absolute().inset_0(),
            ))
            .child(col_head("rb-h-loc", t!("Özgün konum"), Col::Location, Some(self.location_width), cx))
            .child(col_head("rb-h-del", t!("Silinme tarihi"), Col::Deleted, Some(self.deleted_width), cx))
            .child(col_head("rb-h-size", t!("Boyut"), Col::Size, Some(self.size_width), cx));
        // (while the command bar over the page is up it carries these, and the page keeps nothing above its columns, so that a folder's
        // list and the bin's start at the same place)
        let header = (!cx.global::<crate::settings::Settings>().show_toolbar).then(|| h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::Trash).size(icon::LG).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Geri Dönüşüm Kutusu")))
                    .child(div().text_xs().text_color(p.text_secondary).child(if self.activity.loading {
                        // (the bin is still being read: what it says is what has been read so far)
                        format!("{} · {}", t!("Yükleniyor…"), crate::i18n::items(self.items.len()))
                    } else if filtered {
                        format!("{} / {} · {}", self.order.len(), crate::i18n::items(self.items.len()), format::size(total))
                    } else {
                        format!("{} · {}", crate::i18n::items(self.items.len()), format::size(total))
                    }))
                    .children(self.display_status().as_ref().map(|(s, problem)| {
                        div().text_xs().text_color(if *problem { p.danger } else { p.text_secondary }).child(s.clone())
                    })),
            )
            .child(crate::text_menu::bin_search(&search, &p))
            .child(
                button("rb-restore", L::Undo2, t!("Geri yükle"), has_sel && !self.activity.blocked(), &p)
                    .when(has_sel && !self.activity.blocked(), |b| b.on_click(cx.listener(|this, _, _, cx| this.restore_selected(cx)))),
            )
            .child(
                button("rb-delete", L::TrashOff, t!("Kalıcı olarak sil"), has_sel && !self.activity.blocked(), &p)
                    .when(has_sel && !self.activity.blocked(), |b| b.on_click(cx.listener(|this, _, window, cx| this.delete_selected(window, cx)))),
            )
            .child(
                // (a greyed button takes no click: an empty bin asked whether to empty it, issue 409)
                button("rb-empty", L::Trash, t!("Kutuyu boşalt"), !self.items.is_empty() && !self.activity.blocked(), &p)
                    .when(!self.items.is_empty() && !self.activity.blocked(), |b| b.on_click(cx.listener(|this, _, window, cx| this.empty_bin(window, cx)))),
            )
            .child(
                button("rb-settings", L::Settings, t!("Ayarlar"), true, &p).on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            ));

        let body: AnyElement = if (self.activity.loading && self.items.is_empty()) || (self.activity.arranging && self.order.is_empty()) {
            div().p_6().text_sm().text_color(p.text_secondary).child(t!("Yükleniyor…")).into_any_element()
        } else if self.items.is_empty() && self.incomplete {
            div().p_6().text_sm().text_color(p.text_secondary).child(t!("Geri Dönüşüm Kutusu'nun tamamı okunamadı")).into_any_element()
        } else if self.items.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Icon::new(L::Trash).size(px(40.)).text_color(p.text_tertiary))
                .child(div().text_color(p.text_secondary).child(t!("Geri dönüşüm kutusu boş")))
                .into_any_element()
        } else if self.order.is_empty() {
            div().p_6().text_sm().text_color(p.text_secondary).child(t!("Eşleşen öğe yok")).into_any_element()
        } else {
            let n = self.order.len();
            let images = self.images.clone();
            let list = uniform_list(
                "recycle-rows",
                n,
                cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                    let p = Palette::for_window(window);
                    range
                        .filter_map(|row| this.order.get(row).copied().map(|i| (row, i)))
                        .map(|(row, i)| {
                            let it = &this.items[i];
                            let sel = this.selected.contains(&i);
                            let shell_icon = bin_icon(&images, it, cx);
                            let thumb = bin_thumb(&images, it, cx);
                            let tip = picture_tip(&images, &this.items, i, cx);
                            h_flex()
                                .id(("rb", i))
                                .group("rbrow")
                                .when_some(tip, |d, tip| d.tooltip(tip))
                                .w_full()
                                .h(theme::ROW_H)
                                .px_3()
                                .gap_2()
                                .items_center()
                                .rounded(theme::RADIUS_SM)
                                .text_sm()
                                .when(sel, |d| d.bg(p.selection))
                                .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
                                .when(checkboxes, |d| d.child(this.selection_check(i, sel, &p, cx)))
                                .child(
                                    div().size(px(ROW_PICTURE)).flex_shrink_0().flex().items_center().justify_center().child(match (thumb, shell_icon) {
                                        (Some(im), _) => img(im)
                                            .max_w(px(ROW_PICTURE))
                                            .max_h(px(ROW_PICTURE))
                                            .object_fit(ObjectFit::Contain)
                                            .rounded(px(3.))
                                            .into_any_element(),
                                        (None, Some(im)) => img(im).size(px(16.)).flex_shrink_0().into_any_element(),
                                        (None, None) => {
                                            Icon::new(row_icon(it)).size(icon::MD).text_color(theme::kind_color(row_category(it), p.dark)).into_any_element()
                                        }
                                    }),
                                )
                                .child(name_cell(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(it.name.clone()), this.name_width))
                                .child(
                                    div()
                                        .w(px(this.location_width))
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(p.text_secondary)
                                        .child(it.original_location.clone()),
                                )
                                .child(div().w(px(this.deleted_width)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(p.text_secondary).child(format::datetime(it.deleted_ms)))
                                .child(
                                    div()
                                        .w(px(this.size_width))
                                        .pr(px(8.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .flex_shrink_0()
                                        .flex()
                                        .justify_end()
                                        .text_color(p.text_secondary)
                                        .child(format::size(it.size)),
                                )
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                        // the page's own right click (the background menu) must not open a second menu over this one
                                        cx.stop_propagation();
                                        window.focus(&this.focus, cx);
                                        this.context_menu(Some(i), window, cx);
                                    }),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                        this.row_hit = true;
                                        window.focus(&this.focus, cx);
                                        // a plain press on a selected row may begin a drag of the selection (issue 1817): it is kept until the
                                        // pointer moves or the button is let go (`drag_rows_out`, `end_press`)
                                        let plain = !ev.modifiers.control && !ev.modifiers.shift;
                                        if plain && this.selected.contains(&i) {
                                            this.drag_from = Some((i, ev.position));
                                            this.sweep = None;
                                            return;
                                        }
                                        // plain, Ctrl (one more or one less) and Shift (the run from the last clicked row), as in the folder list
                                        let (selected, anchor) = rf_core::recycle_bin::click_selection(&this.order, &this.selected, this.anchor, i, ev.modifiers.control, ev.modifiers.shift);
                                        (this.selected, this.anchor) = (selected, anchor);
                                        this.cursor = Some(i);
                                        this.sweep = (!ev.modifiers.control && !ev.modifiers.shift).then_some(row);
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                                    if let Some((_, at)) = this.drag_from {
                                        if ev.pressed_button != Some(MouseButton::Left) {
                                            this.drag_from = None;
                                        } else if (ev.position.x - at.x).abs() > px(4.) || (ev.position.y - at.y).abs() > px(4.) {
                                            this.drag_from = None;
                                            this.drag_rows_out(cx);
                                        }
                                        return;
                                    }
                                    let Some(from) = this.sweep else { return };
                                    if ev.pressed_button != Some(MouseButton::Left) {
                                        this.sweep = None;
                                        return;
                                    }
                                    let now = rf_core::recycle_bin::sweep_selection(&this.order, from, row);
                                    if now != this.selected {
                                        this.selected = now;
                                        cx.notify();
                                    }
                                }))
                                .into_any_element()
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .p_1p5();
            div()
                .id("recycle-list")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                // a press on the empty space under the rows starts a selection box (a press on a row is the row's: `row_hit`)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        if std::mem::take(&mut this.row_hit) {
                            return;
                        }
                        window.focus(&this.focus, cx);
                        let at = this.content_point(ev.position);
                        let base = if ev.modifiers.control || ev.modifiers.shift { this.selected.clone() } else { HashSet::new() };
                        this.selected = base.clone();
                        this.band = Some(Band { start: at, cur: at, base });
                        cx.notify();
                    }),
                )
                .child(list)
                .children(self.render_band(&p))
                .into_any_element()
        };
        if !self.took_focus {
            // once, when the view first shows: the keys of this page are its own
            self.took_focus = true;
            window.focus(&self.focus, cx);
        }
        v_flex()
            .id("recycle-view")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            // Space: DirectLook on the selected item's stored copy, as in a folder (a request in issue 1192's thread: "I have to restore
            // files back to see what they are"); Space again closes it. The file list's own Space does not see the bin's selection.
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let m = &ev.keystroke.modifiers;
                if ev.keystroke.key != "space" || m.control || m.alt || m.shift || m.platform || ev.is_held {
                    return;
                }
                if this.look_selected(cx) {
                    cx.stop_propagation();
                }
            }))
            // the folder list's own Delete / Shift+Delete bindings reach here first, because the view has the focus
            .on_action(cx.listener(|this, _: &DeleteItems, window, cx| this.delete_key(window, cx)))
            .on_action(cx.listener(|this, _: &CutItems, _, cx| this.cut_selected(cx)))
            .on_action(cx.listener(|this, _: &DeletePermanently, window, cx| this.delete_key(window, cx)))
            // Ctrl+A and "invert selection": every row that is shown (what the search box hides is left alone)
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| this.invert_selection(cx)))
            // The arrow keys move this page's own selection (issue 4440). The list is one column so Left and Right step
            // through it as Up and Down do. A page step is the folder list's twenty rows.
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.key_move(1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.key_move(-1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.key_move(1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.key_move(-1, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.key_move(1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrev, _, cx| this.key_move(-1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendRight, _, cx| this.key_move(1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendLeft, _, cx| this.key_move(-1, true, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.key_move(20, false, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.key_move(-20, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendPageDown, _, cx| this.key_move(20, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendPageUp, _, cx| this.key_move(-20, true, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.key_move(isize::MIN / 2, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.key_move(isize::MAX / 2, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| this.key_move(isize::MIN / 2, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendLast, _, cx| this.key_move(isize::MAX / 2, true, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.context_menu(None, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.band_moved(ev, cx)))
            // While a selection box is drawn it follows the pointer anywhere in the window, as a folder's does: the list's own
            // listener only heard moves over the list, so the box stopped at its edge and jumped when the pointer came back (issue 556).
            .when(self.band.is_some(), |d| {
                let me = cx.entity().downgrade();
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let view = me.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                                // (over the list its own listener hears the move again: the same point twice changes nothing)
                                if phase == gpui::DispatchPhase::Capture {
                                    let _ = view.update(cx, |v, cx| v.band_moved(ev, cx));
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_press(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_press(cx)))
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<Col>, _, cx| {
                let Some(drag) = &this.column_resize else { return };
                let width = drag.width + f32::from(ev.event.position.x - drag.start_x);
                // Keep the Name width at the start of the drag so growing a column moves the columns after it.
                this.name_width.get_or_insert(drag.name_width);
                match drag.column {
                    Col::Name => this.name_width = Some(width.clamp(MIN_NAME_WIDTH, 4000.).round()),
                    Col::Location => this.location_width = width.clamp(70., 1000.).round(),
                    Col::Deleted => this.deleted_width = width.clamp(70., 1000.).round(),
                    Col::Size => this.size_width = width.clamp(70., 1000.).round(),
                }
                cx.notify();
            }))
            .children(header)
            .child(if self.items.is_empty() {
                body
            } else {
                // Scroll the headers and rows together so widening a column keeps later columns reachable.
                // (the wheel stays on its own axis: a plain wheel turned the rows AND moved the columns sideways, which GPUI does for a box
                // that scrolls only sideways)
                let width = self.name_width.unwrap_or(MIN_NAME_WIDTH) + self.location_width + self.deleted_width + self.size_width;
                let show_rows = cx.global::<crate::settings::Settings>().show_scrollbar;
                let mode = crate::folder_view::scrollbar_mode();
                let columns_bar = Scrollbar::horizontal("recycle-column-scrollbar", &self.column_scroll, mode);
                let padding = 2. * (6. + 12.) + 4. * 8. + ROW_PICTURE + if checkboxes { 16. + 8. } else { 0. };
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div().id("recycle-column-scroll").size_full().overflow_x_scroll().restrict_scroll_to_axis().track_scroll(&self.column_scroll).child(
                            v_flex().size_full().min_w(px(width + padding)).child(columns).child(body),
                        ),
                    )
                    .child(if show_rows { columns_bar.beside_rows(&self.scroll) } else { columns_bar })
                    // The rows are as wide as all the columns. Keep their bar on the visible edge (issue 1442).
                    .when(show_rows, |d| {
                        d.child(Scrollbar::list("recycle-scrollbar", &self.scroll, mode).within_columns(&self.column_scroll))
                    })
                    .into_any_element()
            })
            .children(self.settings.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{Col, arrange};
    use rf_win::recycle::RecycleItem;

    fn item(name: &str, from: &str, deleted_ms: i64, size: u64) -> RecycleItem {
        RecycleItem { name: name.into(), original_location: from.into(), deleted_ms, size, parsing_path: String::new(), is_dir: false }
    }

    #[test]
    fn a_new_query_excludes_old_rows_and_keeps_matches_arriving_during_the_search() {
        use super::{BATCH, Rows, apply_order};
        let mut items = Rows::default();
        let mut shown = Vec::new();
        let mut batch = vec![item("old.log", "", 0, 3); BATCH];
        batch[5].name = "old.txt".to_string();
        items.append_visible(batch, "", &mut shown);
        let snapshot = items.clone();
        let previous_len = shown.len();
        items.append_visible(vec![item("new.txt", "", 1, 5), item("new.log", "", 2, 4)], "txt", &mut shown);
        assert_eq!(items.total, 3 * BATCH as u64 + 9);
        assert_eq!(snapshot.len(), BATCH);
        assert!(apply_order(2, 2, &mut shown, previous_len, arrange(&snapshot, "txt", Col::Name, false)));
        let selected = shown.iter().copied().collect();
        assert_eq!(rf_core::recycle_bin::command_targets(&shown, &selected), [5, BATCH]);
        assert!(!apply_order(2, 1, &mut shown, previous_len, vec![0]));
        assert_eq!(shown, [5, BATCH]);
        assert_eq!(arrange(&items, "txt", Col::Name, false), [BATCH, 5]);
    }

    #[test]
    fn a_large_listing_can_be_filtered_and_cleared_across_batch_boundaries() {
        use super::{BATCH, Rows, apply_order};
        let mut items = Rows::default();
        let mut shown = Vec::new();
        let count = 132_609;
        for start in (0..count).step_by(BATCH) {
            let batch = (start..(start + BATCH).min(count)).map(|i| {
                item(if i % BATCH == 0 { "match.txt" } else { "other.log" }, "", i as i64, 7)
            }).collect();
            items.append_visible(batch, "txt", &mut shown);
        }
        assert_eq!(shown.len(), 133);
        assert_eq!(items.total, count as u64 * 7);
        assert_eq!(items[count - 1].deleted_ms, (count - 1) as i64);
        let previous_len = shown.len();
        assert!(apply_order(3, 3, &mut shown, previous_len, arrange(&items, "", Col::Deleted, true)));
        assert_eq!(shown.len(), count);
        assert_eq!(shown[0], count - 1);
    }

    #[test]
    fn a_reload_and_late_sort_cannot_release_an_active_command() {
        let mut activity = super::Activity::default();
        activity.begin_load();
        assert!(!activity.blocked());
        activity.busy = true;
        activity.begin_load();
        activity.loading = false;
        assert!(activity.blocked());
        activity.arranging = true;
        activity.busy = false;
        assert!(activity.blocked());
        activity.arranging = false;
        assert!(!activity.blocked());
        let mut shown = Vec::new();
        assert!(!super::apply_order(9, 8, &mut shown, 100, vec![99]));
        assert!(shown.is_empty());
    }

    #[test]
    fn a_zip_in_the_bin_is_drawn_as_an_archive_and_a_folder_as_a_folder() {
        use super::row_icon;
        use rf_ui::IconName as L;
        let mut z = item("belgeler.zip", r"C:\x", 1, 1);
        assert!(matches!(row_icon(&z), L::FileArchive));
        z.name = "foto.JPG".into();
        assert!(matches!(row_icon(&z), L::FileImage));
        z.name = "README".into();
        assert!(matches!(row_icon(&z), L::File));
        z.name = "klasör".into();
        z.is_dir = true;
        assert!(matches!(row_icon(&z), L::Folder));
    }

    #[test]
    fn the_list_sorts_by_a_column_and_filters_by_name_or_location() {
        let mut items = super::Rows::default();
        items.push(vec![item("rapor 10.pdf", r"C:\Belgeler", 300, 5), item("Rapor 2.pdf", r"D:\İş", 100, 50), item("foto.jpg", r"C:\Resimler", 200, 500)]);
        assert_eq!(arrange(&items, "", Col::Deleted, true), vec![0, 2, 1]);
        assert_eq!(arrange(&items, "", Col::Size, false), vec![0, 1, 2]);
        // names the natural way: 2 before 10, whatever the case
        assert_eq!(arrange(&items, "", Col::Name, false), vec![2, 1, 0]);
        assert_eq!(arrange(&items, "", Col::Location, false), vec![0, 2, 1]);
        assert_eq!(arrange(&items, "RAPOR", Col::Name, false), vec![1, 0]);
        // (the Turkish dotted İ of the location)
        assert_eq!(arrange(&items, "iş", Col::Name, false), vec![1]);
        assert!(arrange(&items, "yok", Col::Name, false).is_empty());
    }
}

/// "Empty the Recycle Bin?": our dialog, so the bin's button, the sidebar menu and the Desktop's icon ask the same way and none of them
/// shows Windows' progress window (issue 870). `on_yes` runs when the user agrees.
pub(crate) fn confirm_empty(window: &mut Window, cx: &mut App, on_yes: impl Fn(&mut App) + 'static) {
    let on_yes = std::rc::Rc::new(on_yes);
    crate::prompt::show(
        t!("Geri Dönüşüm Kutusu boşaltılsın mı?"),
        Some(t!("Kutudaki tüm öğeler kalıcı olarak silinecek. Bu geri alınamaz.").to_string()),
        None,
        vec![
            crate::prompt::Button::new(t!("Boşalt"), crate::prompt::Kind::Danger, move |_, _, cx| {
                on_yes(cx);
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}
