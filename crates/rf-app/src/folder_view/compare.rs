//! Comparing the folders of a split tab's two panes ("Panelleri karşılaştır", Shift+F2 as in Total Commander).
//!
//! Each pane of a compared tab keeps a link to the other one, and the marks of both are worked out from the two listings whenever
//! one of them changed (`entries_gen`), off the UI thread: the marks follow a copy, a delete or a visit to another folder without
//! being asked for again. The comparison is `rf_core::panecompare`. The contents check reads files, so it runs as a Status Center
//! job ([`check_contents`]).
//!
//! When asked for ("Alt klasörleri de karşılaştır"), the subfolders are compared too (`rf_core::treecompare`): both trees are walked
//! in the background from the two folders shown, a folder both sides have gets a mark when something inside it differs, and
//! opening such a folder (or going up) in one pane opens the same folder in the other, so that what differs in there can be
//! selected and copied over the same way.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_core::Location;
use rf_core::panecompare::{self, ContentCheck, ContentChecks, Item, Mark, Marks};
use rf_core::treecompare::{self, Side, TreeItem, TreeSource};

use super::FolderView;
use crate::t;
use crate::theme::Palette;

/// The contents checks of a compared tab, shared by its two panes, with the pair of folders they were made in.
#[derive(Default)]
pub(crate) struct SharedChecks {
    /// (left folder, right folder).
    folders: Option<(PathBuf, PathBuf)>,
    map: ContentChecks,
    /// Grows with every answer added (part of the marks' cache key).
    generation: u64,
}

impl SharedChecks {
    /// The checks made in these two folders (none when they were made in others).
    fn for_folders(&self, left: &Path, right: &Path) -> Option<&ContentChecks> {
        self.folders.as_ref().filter(|(l, r)| l == left && r == right).map(|_| &self.map)
    }

    /// Adds answers found in `left` and `right`; those of another pair of folders go first.
    fn add(&mut self, left: PathBuf, right: PathBuf, answers: Vec<(String, ContentCheck)>) {
        if self.folders.as_ref().is_none_or(|(l, r)| *l != left || *r != right) {
            self.map.clear();
            self.folders = Some((left, right));
        }
        self.map.extend(answers);
        self.generation += 1;
    }
}

/// What marks were worked out from: the left and the right listing's generations, the checks' and the subfolder walks' generations
/// and the two folders.
type MarksKey = (u64, u64, u64, u64, PathBuf, PathBuf);

/// At most this many folders with something different inside are kept from one walk of the subfolders; past it the walk stops,
/// and the status bar says so. A folder's key is some tens of bytes, so the hugest trees cost some tens of megabytes at most.
const MAX_FOLDERS_KEPT: usize = 250_000;

/// The comparison of the subfolders, shared by a compared tab's two panes. Off until the user asks for it.
pub(crate) struct SharedTree {
    on: bool,
    /// The two folders the walks start from: those the panes showed when it was asked for, or when they went to two folders that
    /// are not the same place under these.
    roots: Option<(PathBuf, PathBuf)>,
    found: Option<Arc<TreeFound>>,
    /// The walk going on, or waiting to start.
    pending: Option<Task<()>>,
    /// The two folders shown at the last look and their listings' generations: a listing that changed in the same two folders (a
    /// copy, a delete) has the trees walked again, a visit to other folders does not.
    seen: Option<(PathBuf, PathBuf, u64, u64)>,
    /// A walk is wanted (asked for, or the listings changed since the last one).
    stale: bool,
    /// When the last walk ended and how long it took: the next one waits as long, so that a folder that keeps changing does not
    /// keep the disk busy with walks more than half of the time.
    last: Option<(Instant, Duration)>,
    /// Grows with every walk's answer and with every switch on or off (part of the marks' cache key).
    generation: u64,
    /// Set when the walks are no longer wanted (switched off, comparison ended): a walk going on stops at its next folder.
    cancel: Arc<AtomicBool>,
    panes: [WeakEntity<FolderView>; 2],
}

impl Drop for SharedTree {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What a walk of the subfolders found.
pub(crate) struct TreeFound {
    /// The (left, right) folders it started from.
    roots: (PathBuf, PathBuf),
    /// The keys (`treecompare::Found::key`) of the folders under the roots that have something different inside.
    differs: HashSet<String>,
    outcome: treecompare::Outcome,
    /// It stopped at [`MAX_FOLDERS_KEPT`].
    too_many: bool,
}

impl TreeFound {
    /// The key of the two folders the panes show when they are the same place under the roots.
    fn key_of(&self, left: &Path, right: &Path) -> Option<String> {
        same_place(&self.roots, left, right)
    }
}

/// The key of `left` and `right` when they are the same place under `roots` (left root, right root): the same names one under the
/// other, whatever their case.
fn same_place(roots: &(PathBuf, PathBuf), left: &Path, right: &Path) -> Option<String> {
    let k = treecompare::key_under(&roots.0, left)?;
    (treecompare::key_under(&roots.1, right)? == k).then_some(k)
}

/// The disk as the walk of the subfolders reads it: each folder listed as a pane lists it.
struct DiskTree {
    roots: (PathBuf, PathBuf),
    cancel: Arc<AtomicBool>,
}

impl TreeSource for DiskTree {
    fn list(&mut self, side: Side, rel: &str) -> std::io::Result<Vec<TreeItem>> {
        let root = if side == Side::Left { &self.roots.0 } else { &self.roots.1 };
        let dir = if rel.is_empty() { root.clone() } else { root.join(rel) };
        let mut items = Vec::new();
        let cancel = &self.cancel;
        rf_win::listing::list_dir(&dir, 4096, &|| cancel.load(Ordering::Relaxed), &mut |batch| {
            items.extend(batch.into_iter().map(|e| TreeItem { name: e.name.to_string(), dir: e.is_dir(), size: e.size, modified_ms: e.modified_ms, link: e.link }))
        })
        .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(items)
    }
}

/// Walks the two trees from `roots` (on a background thread): `None` when the walks were no longer wanted before it ended.
fn walk_disk(roots: (PathBuf, PathBuf), cancel: Arc<AtomicBool>) -> Option<TreeFound> {
    let mut source = DiskTree { roots: roots.clone(), cancel: cancel.clone() };
    let mut differs = HashSet::new();
    let too_many = Cell::new(false);
    let stop = || cancel.load(Ordering::Relaxed) || too_many.get();
    let outcome = treecompare::walk(&mut source, &treecompare::Options::default(), &stop, &mut |f| {
        // (the folders above are still added once it stopped: a few more than the limit, and the top ones keep their marks)
        if f.left_mark == Some(Mark::DiffersInside) {
            differs.insert(f.key.to_string());
            if differs.len() >= MAX_FOLDERS_KEPT {
                too_many.set(true);
            }
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    if !outcome.unreadable.is_empty() {
        for u in &outcome.unreadable {
            log::warn!("pane compare: {:?} {}: {}", u.side, u.path, u.error);
        }
    }
    Some(TreeFound { roots, differs, outcome, too_many: too_many.get() })
}

/// Looks at the two folders the panes show (both listed) and starts a walk of the subfolders when one is wanted and none is going
/// on.
fn look_at_tree(tree: &Rc<RefCell<SharedTree>>, left_dir: &Path, right_dir: &Path, gens: (u64, u64), cx: &App) {
    let start = {
        let mut t = tree.borrow_mut();
        if !t.on {
            return;
        }
        if t.roots.as_ref().and_then(|r| same_place(r, left_dir, right_dir)).is_none() {
            t.roots = Some((left_dir.to_path_buf(), right_dir.to_path_buf()));
            t.stale = true;
        } else if let Some((l, r, lg, rg)) = &t.seen
            && l == left_dir
            && r == right_dir
            && (*lg, *rg) != gens
        {
            t.stale = true;
        }
        t.seen = Some((left_dir.to_path_buf(), right_dir.to_path_buf(), gens.0, gens.1));
        t.stale && t.pending.is_none()
    };
    if start {
        walk_trees(tree, cx);
    }
}

/// Starts a walk of the subfolders from the roots, after the wait the last walk asks for; the panes are told when it is done.
fn walk_trees(tree: &Rc<RefCell<SharedTree>>, cx: &App) {
    let (roots, cancel, wait) = {
        let mut t = tree.borrow_mut();
        let Some(roots) = t.roots.clone() else { return };
        t.stale = false;
        let wait = t.last.map_or(Duration::ZERO, |(ended, took)| took.saturating_sub(ended.elapsed()));
        (roots, t.cancel.clone(), wait)
    };
    let weak = Rc::downgrade(tree);
    let task = cx.spawn(async move |cx| {
        if !wait.is_zero() {
            cx.background_executor().timer(wait).await;
        }
        let started = Instant::now();
        let found = cx.background_spawn(async move { walk_disk(roots, cancel) }).await;
        let Some(tree) = weak.upgrade() else { return };
        let panes = {
            let mut t = tree.borrow_mut();
            t.pending = None;
            t.last = Some((Instant::now(), started.elapsed()));
            if let Some(found) = found {
                t.found = Some(Arc::new(found));
                t.generation += 1;
            }
            t.panes.clone()
        };
        // (a listing that changed meanwhile has the next walk started when the panes draw)
        for pane in &panes {
            let _ = pane.update(cx, |_, cx| cx.notify());
        }
    });
    tree.borrow_mut().pending = Some(task);
}

/// Marks worked out for both panes at once.
struct WorkedOut {
    key: MarksKey,
    left: Rc<Marks>,
    right: Rc<Marks>,
}

/// The marks of a compared tab, shared by its two panes. They are worked out off the UI thread (two folders of 100,000 files
/// take tens of milliseconds), one piece of work at a time: when a listing changed meanwhile, the next one starts once it is done.
struct SharedMarks {
    done: Option<WorkedOut>,
    /// The piece of work going on (dropping it gives its answer up).
    pending: Option<Task<()>>,
    /// The tab's left and right pane want what is worth copying selected once the marks are up to date ("Farklı olanları seç"
    /// run while they were being worked out): until then they would select from old marks, or none.
    select_when_ready: [bool; 2],
    /// The tab's left and right pane, told when new marks are there.
    panes: [WeakEntity<FolderView>; 2],
}

/// The facts of an item the comparison needs, owned so that the background work can take them.
struct OwnedItem {
    name: String,
    dir: bool,
    size: u64,
    modified_ms: i64,
}

impl OwnedItem {
    fn of(e: &rf_core::Entry) -> Self {
        let i = Item::of(e);
        OwnedItem { name: i.name.to_string(), dir: i.dir, size: i.size, modified_ms: i.modified_ms }
    }

    fn item(&self) -> Item<'_> {
        Item { name: &self.name, dir: self.dir, size: self.size, modified_ms: self.modified_ms }
    }
}

/// One pane's side of a comparison.
pub(crate) struct CompareLink {
    other: WeakEntity<FolderView>,
    /// This is the tab's first pane (left or top): the side it takes in the shared checks and marks.
    left: bool,
    checks: Rc<RefCell<SharedChecks>>,
    marks: Rc<RefCell<SharedMarks>>,
    tree: Rc<RefCell<SharedTree>>,
}

impl CompareLink {
    /// The links of a tab's two panes, `first` being its left (or top) pane.
    pub(crate) fn pair(first: &Entity<FolderView>, second: &Entity<FolderView>) -> (CompareLink, CompareLink) {
        let checks = Rc::new(RefCell::new(SharedChecks::default()));
        let marks = Rc::new(RefCell::new(SharedMarks { done: None, pending: None, select_when_ready: [false; 2], panes: [first.downgrade(), second.downgrade()] }));
        let tree = Rc::new(RefCell::new(SharedTree {
            on: false,
            roots: None,
            found: None,
            pending: None,
            seen: None,
            stale: false,
            last: None,
            generation: 0,
            cancel: Arc::default(),
            panes: [first.downgrade(), second.downgrade()],
        }));
        let link = |other: &Entity<FolderView>, left| CompareLink { other: other.downgrade(), left, checks: checks.clone(), marks: marks.clone(), tree: tree.clone() };
        (link(second, true), link(first, false))
    }

    /// This pane's place in `SharedMarks`' pairs: 0 left (or top), 1 right (or bottom).
    fn side(&self) -> usize {
        if self.left { 0 } else { 1 }
    }
}

/// Works out the marks of both panes in the background, and tells the panes when they are there.
/// `inside`: what the walk of the subfolders found, with the key of the two folders compared, to mark the folders in them that
/// differ inside.
fn work_out_marks(shared: &Rc<RefCell<SharedMarks>>, key: MarksKey, left: &FolderView, right: &FolderView, checks: ContentChecks, inside: Option<(Arc<TreeFound>, String)>, cx: &App) {
    // (copying the facts here costs a few milliseconds for 100,000 items; comparing them costs ten times that)
    let owned = |v: &FolderView| v.entries.iter().map(OwnedItem::of).collect::<Vec<_>>();
    let (left, right) = (owned(left), owned(right));
    let work = cx.background_spawn(async move {
        let l: Vec<Item> = left.iter().map(OwnedItem::item).collect();
        let r: Vec<Item> = right.iter().map(OwnedItem::item).collect();
        let c = match &inside {
            Some((found, at)) => panecompare::compare_with_inside(&l, &r, &checks, &|k| found.differs.contains(&treecompare::child_key(at, k))),
            None => panecompare::compare(&l, &r, &checks),
        };
        (c.left, c.right)
    });
    let weak = Rc::downgrade(shared);
    let task = cx.spawn(async move |cx| {
        let (left, right) = work.await;
        let Some(shared) = weak.upgrade() else { return };
        let (panes, select) = {
            let mut s = shared.borrow_mut();
            s.done = Some(WorkedOut { key, left: Rc::new(left), right: Rc::new(right) });
            s.pending = None;
            (s.panes.clone(), std::mem::take(&mut s.select_when_ready))
        };
        // (a pane whose listing changed meanwhile starts the next piece of work when it draws, or asks again to select)
        for (pane, select) in panes.iter().zip(select) {
            let _ = pane.update(cx, |v, cx| if select { v.select_compare_differences(cx) } else { cx.notify() });
        }
    });
    shared.borrow_mut().pending = Some(task);
}

/// The colour, the icon and the words of a mark.
fn look(mark: Mark) -> (L, Hsla, &'static str) {
    let c = |x: u32| -> Hsla { rgb(x).into() };
    match mark {
        Mark::Unique => (L::Plus, c(0x0A84FF), t!("Diğer panelde yok")),
        Mark::Newer => (L::ArrowUp, c(0x30D158), t!("Diğer paneldekinden yeni")),
        Mark::Older => (L::ArrowDown, c(0x8E8E93), t!("Diğer paneldekinden eski")),
        Mark::Differs => (L::Diff, c(0xFF9F0A), t!("Tarihi aynı, boyutu farklı")),
        Mark::KindDiffers => (L::TriangleAlert, c(0xBF5AF2), t!("Bir panelde dosya, diğerinde klasör")),
        Mark::ContentDiffers => (L::FileDiff, c(0xFF453A), t!("Boyutu ve tarihi aynı, içeriği farklı")),
        Mark::DiffersInside => (L::FolderTree, c(0xFF9F0A), t!("İçinde diğer paneldekinden farklı olan var")),
    }
}

/// The mark beside an item's name (`vi`: the item's place in the list, for the tooltip's id).
pub(crate) fn badge(mark: Mark, vi: usize) -> Stateful<Div> {
    let (icon, color, words) = look(mark);
    div()
        .id(("cmp", vi))
        .flex_shrink_0()
        .px_0p5()
        .child(Icon::new(icon).size(px(13.)).text_color(color))
        .tooltip(move |_, cx| rf_ui::tooltip::label(words, cx))
}

/// The two files DirectLook compares for an item with `mark` (issue 1912), the left (or top) pane's on the left whichever pane
/// Space was pressed in, as the panes are laid out; none when the other side has no file of that name to compare it with.
fn diff_pair(mark: Mark, here_is_left: bool, here: PathBuf, there: PathBuf) -> Option<(PathBuf, PathBuf)> {
    match mark {
        Mark::Newer | Mark::Older | Mark::Differs | Mark::ContentDiffers => Some(if here_is_left { (here, there) } else { (there, here) }),
        Mark::Unique | Mark::KindDiffers | Mark::DiffersInside => None,
    }
}

/// The marks' counts for the status bar: one icon and number per kind of mark that is there; "the folders are the same" when none
/// is, unless the subfolders are still being compared (`busy`).
pub(crate) fn summary_chips(s: &panecompare::Summary, busy: bool, p: &Palette) -> Vec<AnyElement> {
    if s.total() == 0 && busy {
        return Vec::new();
    }
    if s.total() == 0 {
        return vec![
            rf_ui::h_flex()
                .gap_1()
                .items_center()
                .child(Icon::new(L::CircleCheck).size(icon::XS).text_color(rgb(0x30D158)))
                .child(t!("Klasörler aynı"))
                .into_any_element(),
        ];
    }
    [(Mark::Unique, s.unique), (Mark::Newer, s.newer), (Mark::Older, s.older), (Mark::Differs, s.differs)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(mark, n)| {
            let (icon, color, words) = look(mark);
            let words = if mark == Mark::Differs { t!("Farklı") } else { words };
            rf_ui::h_flex()
                .id(("cmp-sum", mark as usize))
                .gap_0p5()
                .items_center()
                .text_color(p.text_secondary)
                .child(Icon::new(icon).size(icon::XS).text_color(color))
                .child(n.to_string())
                .tooltip(move |_, cx| rf_ui::tooltip::label(words, cx))
                .into_any_element()
        })
        .collect()
}

impl FolderView {
    /// The folder this pane compares: a plain folder, not a search, an archive or a place of the shell.
    pub(crate) fn compared_folder(&self) -> Option<&Path> {
        match self.location() {
            Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) && !crate::archive_view::is_browsable_path(p) => Some(p),
            _ => None,
        }
    }

    pub(crate) fn is_compared(&self) -> bool {
        self.compare.is_some()
    }

    /// The pane is no longer one of two (its tab closed the other pane, or became an Open/Save window): it is no longer compared
    /// either. Every place that ends a split goes through here, so that no pane is left linked to one that is gone: a link left
    /// behind kept `is_compared()` true, and the next Shift+F2 after a new split ended a comparison instead of starting one.
    pub(crate) fn leave_split(&mut self) {
        self.dual = false;
        self.compare = None;
    }

    /// The marks of this pane's items while its tab is compared and both panes show a folder.
    pub(crate) fn compare_marks(&self, cx: &App) -> Option<Rc<Marks>> {
        self.compare_marks_now(cx).map(|(marks, _)| marks)
    }

    /// The marks of this pane's items, and whether they are up to date. When they are not, they are worked out in the background
    /// (unless a listing is still being read) and the last marks of the same two folders stand in for them: half a listing would
    /// mark everything the other half holds as missing, and the marks would flicker at every refresh.
    fn compare_marks_now(&self, cx: &App) -> Option<(Rc<Marks>, bool)> {
        let link = self.compare.as_ref()?;
        let other = link.other.upgrade()?;
        let other = other.read(cx);
        let (here, there) = (self.compared_folder()?, other.compared_folder()?);
        let (left, right) = if link.left { (self, other) } else { (other, self) };
        let (left_dir, right_dir) = if link.left { (here, there) } else { (there, here) };
        let checks = link.checks.borrow();
        let listed = !self.loading && !other.loading;
        if listed {
            look_at_tree(&link.tree, left_dir, right_dir, (left.entries_gen, right.entries_gen), cx);
        }
        let (tree_gen, inside) = {
            let t = link.tree.borrow();
            let found = t.found.as_ref().filter(|f| t.on && t.roots.as_ref() == Some(&f.roots));
            (t.generation, found.and_then(|f| Some((f.clone(), f.key_of(left_dir, right_dir)?))))
        };
        let key: MarksKey = (left.entries_gen, right.entries_gen, checks.generation, tree_gen, left_dir.to_path_buf(), right_dir.to_path_buf());
        let side = |w: &WorkedOut| if link.left { w.left.clone() } else { w.right.clone() };
        let (fresh, stale, idle) = {
            let shared = link.marks.borrow();
            let done = shared.done.as_ref();
            (
                done.filter(|w| w.key == key).map(side),
                done.filter(|w| w.key.4 == key.4 && w.key.5 == key.5).map(side),
                shared.pending.is_none(),
            )
        };
        if let Some(marks) = fresh {
            return Some((marks, true));
        }
        if idle && listed {
            let known = checks.for_folders(left_dir, right_dir).cloned().unwrap_or_default();
            work_out_marks(&link.marks, key, left, right, known, inside, cx);
        }
        stale.map(|marks| (marks, false))
    }

    /// The mark of entry `ei`. Only the compared folder's own items have one (the Columns view also shows other folders).
    pub(crate) fn compare_mark_of(&self, marks: &Marks, ei: u32) -> Option<Mark> {
        if self.parent_of(ei)? != self.compared_folder()? {
            return None;
        }
        marks.get(&self.entries.get(ei as usize)?.name)
    }

    /// The subfolders are compared too ("Alt klasörleri de karşılaştır").
    pub(crate) fn compare_subfolders(&self) -> bool {
        self.compare.as_ref().is_some_and(|l| l.tree.borrow().on)
    }

    /// Switches the comparison of the subfolders on or off for the tab (both panes share it). On walks the trees from the two
    /// folders shown; asked for while it is on, it walks them again (for changes made outside the two folders shown, which the
    /// panes do not see). The caller has both panes drawn again.
    pub(crate) fn set_compare_subfolders(&mut self, on: bool) {
        let Some(link) = self.compare.as_ref() else { return };
        let mut t = link.tree.borrow_mut();
        if t.on != on || !on {
            t.cancel.store(true, Ordering::Relaxed);
            t.cancel = Arc::default();
            t.pending = None;
            t.found = None;
            t.roots = None;
            t.seen = None;
            t.last = None;
        }
        t.on = on;
        t.stale = on;
        t.generation += 1;
    }

    /// The subfolders' walk is going on (the status bar says so, and does not say the folders are the same before it ends).
    pub(crate) fn compare_tree_busy(&self) -> bool {
        self.compare.as_ref().is_some_and(|l| {
            let t = l.tree.borrow();
            t.on && (t.pending.is_some() || t.found.is_none())
        })
    }

    /// The status bar's words on the subfolders' walk: that it is going on, or what it could not compare.
    pub(crate) fn compare_tree_chips(&self, p: &Palette) -> Vec<AnyElement> {
        let Some(link) = self.compare.as_ref() else { return Vec::new() };
        let t = link.tree.borrow();
        if !t.on {
            return Vec::new();
        }
        let chip = |id: &'static str, icon: L, color: Hsla, words: String, tip: Option<String>| {
            rf_ui::h_flex()
                .id(id)
                .gap_1()
                .items_center()
                .text_color(p.text_secondary)
                .child(Icon::new(icon).size(icon::XS).text_color(color))
                .child(words)
                .when_some(tip, |el, tip| el.tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx)))
                .into_any_element()
        };
        if t.pending.is_some() || t.found.is_none() {
            return vec![chip("cmp-tree", L::FolderTree, p.text_secondary, t!("Alt klasörler karşılaştırılıyor…").to_string(), None)];
        }
        let Some(found) = t.found.as_ref() else { return Vec::new() };
        let o = &found.outcome;
        let mut why: Vec<String> = Vec::new();
        if o.unreadable_count > 0 {
            let first = o.unreadable.first().map(|u| format!(": {} ({})", u.path, u.error)).unwrap_or_default();
            why.push(format!("{}{first}", crate::organizer::plural(o.unreadable_count, t!("1 klasör okunamadı"), t!("{n} klasör okunamadı"))));
        }
        if found.too_many {
            why.push(t!("Çok fazla fark var: alt klasörlerin hepsine bakılmadı").to_string());
        }
        if o.too_deep > 0 {
            why.push(t!("Çok derindeki klasörlere bakılmadı").to_string());
        }
        if why.is_empty() {
            return Vec::new();
        }
        let words = why.remove(0);
        let tip = (!why.is_empty()).then(|| why.join("\n"));
        vec![chip("cmp-tree", L::TriangleAlert, rgb(0xFF9F0A).into(), words, tip)]
    }

    /// With the subfolders compared, opening a folder in one pane (or going up) opens the same folder in the other, while the two
    /// panes show the same place under the folders the comparison started from: the other pane's folder of that name, whatever its
    /// case. Nothing when the other pane has no such folder, or the panes are elsewhere. The pane followed does not follow back: by
    /// then the two panes are no longer at the same place.
    pub(crate) fn compare_follow(&self, to: &Location, cx: &App) -> Option<(WeakEntity<FolderView>, Location)> {
        let link = self.compare.as_ref()?;
        let tree = link.tree.borrow();
        let roots = tree.roots.as_ref().filter(|_| tree.on)?;
        let Location::Path(to) = to else { return None };
        let here = self.compared_folder()?;
        let other = link.other.upgrade()?;
        let other = other.read(cx);
        let there = other.compared_folder()?;
        let (left, right) = if link.left { (here, there) } else { (there, here) };
        let at = same_place(roots, left, right)?;
        let target = if to.parent() == Some(here) {
            let name = panecompare::name_key(&to.file_name()?.to_string_lossy());
            let ei = (0..other.entries.len() as u32)
                .find(|&ei| other.parent_of(ei) == Some(there) && other.entries[ei as usize].is_dir() && panecompare::name_key(&other.entries[ei as usize].name) == name)?;
            there.join(&*other.entries[ei as usize].name)
        } else if !at.is_empty() && here.parent() == Some(to.as_path()) {
            there.parent()?.to_path_buf()
        } else {
            return None;
        };
        Some((link.other.clone(), Location::Path(target)))
    }

    /// Space on a file the comparison marked as not the same (issue 1912): the file under the cursor and the other pane's file of
    /// the same name, for DirectLook to show side by side. The marks said only *that* they differ; this is how one sees *what*
    /// differs without copying one file next to the other. Nothing for a folder, an unmarked item, or a mark with no file of the
    /// same kind on the other side. The other file is not looked at here: the panes may be on a slow drive, and DirectLook's
    /// compare view already says when it cannot read one.
    pub(crate) fn compare_pair_at_cursor(&self, cx: &App) -> Option<(PathBuf, PathBuf)> {
        let link = self.compare.as_ref()?;
        let ei = self.cursor_entry()?;
        let e = self.entries.get(ei as usize)?;
        if e.is_dir() {
            return None;
        }
        let mark = self.compare_mark_of(&*self.compare_marks(cx)?, ei)?;
        let here = self.path_of(ei)?;
        let there = link.other.upgrade()?.read(cx).compared_folder()?.join(&*e.name);
        diff_pair(mark, link.left, here, there)
    }

    /// "Farklı olanları seç": selects in this pane what is worth copying to the other one (missing there, newer here, or not the
    /// same), so that Shift+F5 copies it over. A file against a folder of the same name is left out, as neither can replace the
    /// other. Only this pane's selection changes, and only when asked for: comparing selects nothing, as a selection the user did
    /// not make would be what Delete or Shift+F5 acts on. Marks that are not up to date (a listing still being read, or being
    /// compared in the background) select nothing yet: the selection is made when they are.
    pub(crate) fn select_compare_differences(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.compare.as_ref() else { return };
        let side = link.side();
        let Some((marks, true)) = self.compare_marks_now(cx) else {
            if let Some(link) = self.compare.as_ref() {
                link.marks.borrow_mut().select_when_ready[side] = true;
            }
            return;
        };
        self.selected = self.visible.iter().copied().filter(|&ei| self.compare_mark_of(&marks, ei).is_some_and(Mark::worth_copying)).collect();
        self.focus_walk = false;
        cx.notify();
    }
}

/// "İçerikleri de karşılaştır": the files of the same name, size and time in both panes are read and compared byte by byte, as a
/// Status Center job. Those that differ are marked when it ends (also when it was cancelled or failed: what was read is still
/// true); nothing is selected. `first` is the tab's left (or top) pane.
pub(crate) fn check_contents(first: &Entity<FolderView>, second: &Entity<FolderView>, window: &mut Window, cx: &mut App) {
    let (l, r) = (first.read(cx), second.read(cx));
    let Some(checks) = l.compare.as_ref().map(|c| c.checks.clone()) else { return };
    let (Some(left_dir), Some(right_dir)) = (l.compared_folder().map(Path::to_path_buf), r.compared_folder().map(Path::to_path_buf)) else { return };
    if l.loading || r.loading {
        return;
    }
    let pairs = {
        let none = ContentChecks::new();
        let shared = checks.borrow();
        let known = shared.for_folders(&left_dir, &right_dir).unwrap_or(&none);
        let li: Vec<Item> = l.entries.iter().map(Item::of).collect();
        let ri: Vec<Item> = r.entries.iter().map(Item::of).collect();
        panecompare::content_pairs(&li, &ri, known)
    };
    if pairs.is_empty() {
        crate::prompt::show(
            t!("Okunacak dosya yok"),
            Some(t!("İki panelde adı, boyutu ve tarihi aynı olan dosyaların hepsi zaten karşılaştırıldı ya da böyle dosya yok.").to_string()),
            None,
            vec![crate::prompt::Button::new(t!("Tamam"), crate::prompt::Kind::Primary, |_, _, _| Ok(()))],
            window,
            cx,
        );
        return;
    }
    let total_bytes: u64 = pairs.iter().map(|p| p.size).sum();
    let count = pairs.len();
    let answers: Arc<Mutex<Vec<(String, ContentCheck)>>> = Arc::default();
    let found = answers.clone();
    let (dirs_for_done, views) = ((left_dir.clone(), right_dir.clone()), (first.downgrade(), second.downgrade()));
    let id_cell = Rc::new(std::cell::Cell::new(0u64));
    let id_for_done = id_cell.clone();
    let title = format!("{} {}", t!("İçerikler karşılaştırılıyor:"), rf_core::history::display_name(&left_dir));
    let id = crate::status_center::start_with_id(
        cx,
        title,
        move |t| {
            let cancelled = || t.cancel.load(Ordering::Relaxed);
            let mut read = 0u64;
            let mut failed: Vec<(String, String)> = Vec::new();
            t.bytes.set(0, total_bytes);
            for (i, pair) in pairs.iter().enumerate() {
                (t.on_progress)(count as u32, i as u32, Some(pair.left_name.clone()));
                let progress = &mut |n: u64| {
                    read += n;
                    t.bytes.set(read, total_bytes);
                };
                match panecompare::same_content(&left_dir.join(&pair.left_name), &right_dir.join(&pair.right_name), progress, &cancelled) {
                    Ok(Some(same)) => found.lock().unwrap().push((pair.key.clone(), pair.checked(same))),
                    // (what was read before the cancel is kept: it is still true)
                    Ok(None) => return Ok(false),
                    Err(e) => failed.push((pair.left_name.clone(), e.to_string())),
                }
            }
            if let Some((name, why)) = failed.first() {
                for (n, e) in &failed {
                    log::warn!("pane compare: {n}: {e}");
                }
                let n = crate::organizer::plural(failed.len(), t!("1 dosya okunamadı"), t!("{n} dosya okunamadı"));
                anyhow::bail!("{n} · {name}: {why}");
            }
            Ok(true)
        },
        Some(Box::new(move |_ok, cx| {
            let answers = std::mem::take(&mut *answers.lock().unwrap());
            let differ = answers.iter().filter(|(_, c)| !c.same).count();
            let read = answers.len();
            checks.borrow_mut().add(dirs_for_done.0, dirs_for_done.1, answers);
            // (the panes draw again to show the new marks; they select nothing: this also runs after a cancel or a failure)
            for v in [&views.0, &views.1] {
                let _ = v.update(cx, |_, cx| cx.notify());
            }
            let words = format!(
                "{} · {}",
                crate::organizer::plural(read, t!("1 dosya okundu"), t!("{n} dosya okundu")),
                crate::organizer::plural(differ, t!("içeriği farklı 1 dosya"), t!("içeriği farklı {n} dosya"))
            );
            crate::status_center::set_result(cx, id_for_done.get(), Some(words), None);
        })),
    );
    id_cell.set(id);
}

#[cfg(test)]
mod diff_pair_tests {
    use super::diff_pair;
    use rf_core::panecompare::Mark;
    use std::path::PathBuf;

    #[test]
    fn a_differing_file_is_compared_with_the_other_panes_left_pane_first() {
        let (l, r) = (PathBuf::from(r"C:\A\notes.txt"), PathBuf::from(r"D:\B\notes.txt"));
        for mark in [Mark::Newer, Mark::Older, Mark::Differs, Mark::ContentDiffers] {
            assert_eq!(diff_pair(mark, true, l.clone(), r.clone()), Some((l.clone(), r.clone())), "Space in the left pane: {mark:?}");
            assert_eq!(diff_pair(mark, false, r.clone(), l.clone()), Some((l.clone(), r.clone())), "Space in the right pane: {mark:?}");
        }
    }

    #[test]
    fn nothing_to_compare_with_when_the_other_side_has_no_file_of_that_name() {
        let (l, r) = (PathBuf::from(r"C:\A\x"), PathBuf::from(r"D:\B\x"));
        assert_eq!(diff_pair(Mark::Unique, true, l.clone(), r.clone()), None);
        assert_eq!(diff_pair(Mark::KindDiffers, true, l, r), None, "a file against a folder");
    }
}

#[cfg(test)]
mod disk_tree_tests {
    use super::walk_disk;
    use std::sync::Arc;

    /// A junction on disk, pointing back at the root it is in: the walk of the subfolders must see it as a link (the folder
    /// listing's `link`) and not enter it, or it would circle until the path is too long.
    #[test]
    fn the_walk_on_disk_finds_differences_deep_down_and_does_not_enter_a_junction() {
        let base = std::env::temp_dir().join(format!("rf-treecompare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (l, r) = (base.join("L"), base.join("R"));
        for (root, text) in [(&l, "x"), (&r, "xy")] {
            std::fs::create_dir_all(root.join("sub").join("deeper")).unwrap();
            std::fs::write(root.join("sub").join("deeper").join("a.txt"), text).unwrap();
            std::fs::write(root.join("same.txt"), "same").unwrap();
        }
        // (mklink /J needs no administrator rights)
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(l.join("loop")).arg(&l).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        std::fs::create_dir(r.join("loop")).unwrap();
        let found = walk_disk((l.clone(), r.clone()), Arc::default()).expect("not cancelled");
        let _ = std::fs::remove_dir(l.join("loop"));
        let _ = std::fs::remove_dir_all(&base);
        let mut differs: Vec<&str> = found.differs.iter().map(String::as_str).collect();
        differs.sort();
        assert_eq!(differs, ["sub", "sub\\deeper"]);
        assert_eq!(found.outcome.links_not_entered, 1);
        assert!(found.outcome.complete(), "{:?}", found.outcome);
        assert!(!found.too_many);
    }
}
