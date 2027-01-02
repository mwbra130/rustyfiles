//! The folder tree section of the sidebar ("Klasörler", setting `sidebar_tree`, off by default).
//!
//! The model is `rf_core::navtree::NavTree` (nodes, the open set, the rows, the follow rule, the keys); this file is the thin
//! view on top of it: it lists folders off the UI thread when the model asks, watches the open folders, draws only the rows that
//! are on the screen, and turns clicks, drops and keys into events for the window (navigate, open in a tab, the folder menu).
//!
//! This is a child module of `workspace` (see the `#[path]` line there), so the few hooks the window needs are written here as
//! methods of `Workspace` and the window file stays small.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use rf_core::navtree::{Change, DirItem, ListFailure, LoadRequest, NavTree, NodeId, OpenState, RootKind, RootSpec, Row, RowKind, SLOW_LOAD_MS, TreeFilter, TreeKey, is_under, norm, scroll_goal, visible_range};
use rf_win::DriveKind;
use rf_win::listing::ListError;
use rf_win::watch::DirWatch;

use super::*;
use rf_ui::tokens::icon;

/// The tree's row height at the sidebar's normal density; `tree_row_h` has the thinner ones.
const ROW_H: f32 = 30.;
/// Pixels of indent per level: every level, however deep.
const INDENT: f32 = 16.;
/// Past this level a row's tooltip has its whole name (the deep rows are the ones whose names are cut short).
const TOOLTIP_PAST_LEVEL: u16 = 6;
/// The room a row's name keeps when the tree is moved sideways for the row.
const NAME_ROOM: f32 = 96.;
/// What stands between a row's indent and its name (the row's padding, the chevron, the icon and their gaps), and after the name.
const ROW_LEAD: f32 = 8. + 16. + 4. + 16. + 4.;
const ROW_TAIL: f32 = 8.;
/// What a drive's capacity bar adds to its row's height (its gap and itself, `DriveSpace::lines`), and its line of numbers in rems
/// (`text_xs`, 0.75 rem, at the interface's line height).
const BAR_ROOM: f32 = 7.;
const TEXT_ROOM: f32 = 0.75 * 1.618;
/// How long the tree's move sideways takes.
const SLIDE_MS: f32 = 180.;

/// A row's indent for its depth: a folder's children stand to the right of it at every depth.
///
/// HISTORY (issue 32, with a picture beside Explorer's tree: "the indentation is just at the same level as the parent folder ...
/// usually deeper levels"). Until 0.8.1 every row past the sixth level stood at the SAME indent, so that names kept room in a
/// narrow sidebar: what was in what could not be read. 0.8.2 gave six more levels half a step each. Now every level has the whole
/// step, and a tree too deep for the sidebar's width is moved sideways instead, as Explorer's is ([`sideways_goal`]).
fn indent_of(depth: u16) -> f32 {
    INDENT * f32::from(depth)
}

/// How tall the tree's rows are for the density chosen for the sidebar's rows. Every step has a height of its own: the tree knew only
/// the last one, so "medium" and "compact" made the pinned places thinner and left the tree under them as it was. Pure.
fn tree_row_h(s: &crate::settings::Settings) -> f32 {
    if s.sidebar_extra_compact {
        22.
    } else if s.sidebar_compact {
        26.
    } else if s.sidebar_medium {
        28.
    } else {
        ROW_H
    }
}

/// Where a row starts, from the top of the tree: `taller` are the rows that are more than `row_h` tall and by how much.
fn row_top(row: usize, row_h: f32, taller: &[(usize, f32)]) -> f32 {
    row as f32 * row_h + taller.iter().filter(|(ix, _)| *ix < row).map(|(_, more)| more).sum::<f32>()
}

/// How tall a row is (see [`row_top`]).
fn row_height(row: usize, row_h: f32, taller: &[(usize, f32)]) -> f32 {
    row_h + taller.iter().find(|(ix, _)| *ix == row).map_or(0., |(_, more)| *more)
}

/// How far the tree stands moved to the left so that a row with this indent can be read in a tree `width` wide: its name keeps
/// [`NAME_ROOM`] and its chevron is not cut off. The least movement from where the tree stands now (`cur`), as the scroll to a row
/// is; where both cannot be had (a very narrow sidebar) the row's start wins. 0: not moved. A tree that is not measured yet stays.
fn sideways_goal(cur: f32, indent: f32, width: f32) -> f32 {
    if width <= 1.0 {
        return cur.max(0.0);
    }
    let most = indent.max(0.0);
    let least = (indent + ROW_LEAD + NAME_ROOM + ROW_TAIL - width).clamp(0.0, most);
    cur.clamp(least, most)
}

/// The furthest the tree may stand moved: what its deepest row needs. A move by hand is held to it, and a tree whose deep branches
/// were closed goes back to it.
fn sideways_most(deepest: u16, width: f32) -> f32 {
    sideways_goal(0.0, indent_of(deepest), width.max(0.0)) * f32::from(u8::from(width > 1.0))
}

/// Height of the strip the sideways bar stands in, at the sidebar's bottom edge (the bar itself is thinner).
pub(crate) const BAR_H: f32 = 12.;
/// The least the bar's thumb takes of its track, so that it can always be grabbed.
const BAR_THUMB_LEAST: f32 = 0.15;

/// The sideways bar's thumb for a tree `width` wide that stands moved `x` of at most `most`: where it starts and how wide it is,
/// both as a share of the track. It is as much of the track as the tree's width is of all there is to see sideways.
pub(crate) fn bar_thumb(x: f32, most: f32, width: f32) -> (f32, f32) {
    if most <= 0.0 || width <= 0.0 {
        return (0.0, 1.0);
    }
    let w = (width / (width + most)).clamp(BAR_THUMB_LEAST, 1.0);
    ((1.0 - w) * (x / most).clamp(0.0, 1.0), w)
}

/// The other way round: where the tree stands when the thumb's left edge is `left` pixels into a track `track` pixels wide.
pub(crate) fn bar_slide(left: f32, track: f32, most: f32, width: f32) -> f32 {
    let room = track * (1.0 - bar_thumb(0.0, most, width).1);
    if room <= 0.0 { 0.0 } else { most * (left / room).clamp(0.0, 1.0) }
}

/// The tree's place sideways: how far it is moved to the left, and the slide that takes it there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slide {
    from: f32,
    to: f32,
    since: Option<Instant>,
}

impl Slide {
    const REST: Slide = Slide { from: 0.0, to: 0.0, since: None };

    /// Where the tree is now, and whether it is still on its way.
    fn at(&self, now: Instant) -> (f32, bool) {
        let Some(since) = self.since else { return (self.to, false) };
        let x = now.saturating_duration_since(since).as_secs_f32() * 1000.0 / SLIDE_MS;
        if x >= 1.0 { (self.to, false) } else { (self.from + (self.to - self.from) * rf_win::dock::spring::curve_with(x, 0.0), true) }
    }

    /// Sends it to `to`: from where it is at this moment (a slide that is turned around does not jump), or at once.
    fn go(&mut self, to: f32, now: Instant, animated: bool) {
        if (to - self.to).abs() < 0.5 {
            return;
        }
        *self = Slide { from: self.at(now).0, to, since: animated.then_some(now) };
    }
}
/// How long a slow listing's spinner pulses (three pulses), then it stands still: a listing that hangs (an offline share) must not
/// keep the window drawing.
const WAIT_PULSE_MS: u64 = 2700;
/// Rows drawn above and below the window of the screen, so that a quick scroll does not show holes.
const OVERSCAN: usize = 6;
/// Rows drawn before the scroll area has been measured (the first frame).
const FIRST_FRAME_ROWS: usize = 40;

/// What the window has to do for the tree.
pub enum TreeEvent {
    /// A click, Enter: show this folder in the active pane. The focus stays in the tree.
    Navigate(PathBuf),
    /// Middle click, a click with `sidebar_in_new_tab` on: open it in a new tab (Shift held: the other way round from the setting, this once).
    OpenTab(PathBuf, bool),
    /// Ctrl+click: open it in a new tab, or in the other pane with `ctrl_double_other_pane` on.
    OpenBeside(PathBuf),
    /// Right click: the same menu a sidebar folder gets (Shift held: Windows' own menu, as on the sidebar's rows).
    Menu(PathBuf),
    /// The menu key, Shift+F10: the sidebar's folder menu next to the row (the point), never Windows' classic menu.
    KeyMenu(PathBuf, Point<Pixels>),
    /// F2, the Rename command: rename this folder (the same box as the sidebar menu's Rename).
    Rename(PathBuf),
    /// Delete, Shift+Delete, the Delete command: delete this folder (true: for good, past the Recycle Bin).
    Delete(PathBuf, bool),
    /// Ctrl+V, Shift+Insert, the Paste command: paste into this folder, as the folder menu Paste row does.
    Paste(PathBuf),
    /// Escape, Tab: give the focus back to the file list.
    Leave,
    /// The eject button of a USB stick's or a disc's root row: remove that drive safely.
    Eject(char),
}

/// The folder a tree Delete may take: the row's own folder, never a drive's root (the folder menu disables its
/// Trash row there too). None for a root, so the key does nothing on one.
fn delete_target(path: &Path) -> Option<PathBuf> {
    path.parent().map(|_| path.to_path_buf())
}

enum Msg {
    Changes(PathBuf, Vec<Change>),
    Rescan(PathBuf),
}

/// What is the same for every row of one frame.
struct Frame {
    /// The row that stands for the open folder, and whether it is the folder's own row.
    mark: Option<(usize, bool)>,
    focused: bool,
    now: u64,
    /// How far the tree is moved to the left in this frame (see `sideways_goal`).
    aside: f32,
    /// What every row asks the same way, read once a frame instead of once a row: the theme's folder
    /// picture, the icon theme, Windows' icons, the icon size, the plain folder picture and the eject switch.
    folder_icon: Option<std::path::PathBuf>,
    freedesktop: bool,
    windows_icons: bool,
    icon_px: f32,
    plain_folder: Option<std::sync::Arc<gpui::RenderImage>>,
    eject_button: bool,
}

#[derive(Clone, Copy)]
struct Goal {
    row: usize,
    /// After the open folder changed: the row goes to the upper third unless it is on the screen already.
    /// After a key: the least movement that shows it.
    centre: bool,
    tries: u8,
}

pub struct SidebarTree {
    model: NavTree,
    places: Entity<Places>,
    /// The window's icons: a customised folder's own icon on its row.
    images: Entity<crate::image_cache::ImageCache>,
    /// The sidebar's scroll area: the tree is part of its content and scrolls with it.
    scroll: ScrollHandle,
    focus: FocusHandle,
    /// Where the top of the tree is in the scroll area's content, in pixels (measured at every paint).
    tree_top: Rc<Cell<f32>>,
    /// The tree's width (measured with `tree_top`).
    tree_w: Rc<Cell<f32>>,
    /// Shared by drawing, virtualisation, keyboard menus and scrolling: a row's height without what `taller` adds.
    row_h: f32,
    /// The drives' rows that are taller, by how much, for the bar and the numbers under the name (issue 2954); in the rows' order.
    taller: Vec<(usize, f32)>,
    /// How far the tree is moved to the left for a deep row (see `sideways_goal`).
    slide: Slide,
    /// What the tree was last moved for: the open folder's row and the keyboard's row (node and depth), and the width it had.
    slid_marked: Option<(NodeId, u16)>,
    slid_cursor: Option<(NodeId, u16)>,
    slid_width: f32,
    /// The deepest level among the rows, with the rows' generation it was counted for.
    deepest: (u64, u16),
    /// What `taller` was worked out for: the rows' generation, the text size, the drive-space switches
    /// and the drives' roots, so an unchanged frame does not rescan every row for the roots.
    taller_for: Option<(u64, u32, u32, bool, bool, Vec<(PathBuf, bool)>)>,
    epoch: Instant,
    goal: Option<Goal>,
    last_roots: Vec<(PathBuf, String, RootKind)>,
    /// Another row of the sidebar (a pinned folder, a drive) already shows the open folder as selected: the tree then draws no
    /// selection and no mark of its own, so the sidebar never has two selected rows.
    shown_elsewhere: bool,
    /// Over glass the tree's selected row is the sidebar's glass lens, like the selected row of the sidebar's other sections (the
    /// engine draws the pill behind the scene; the row carries a probe that says where it is): the lens's key and the window, when
    /// this frame's sidebar gave the lens to the tree. `None`: the Fluent fill and accent pill.
    lens: Option<(u64, isize)>,
    /// The selected row was among the rows built at the last paint (the rows are virtualised: a selected row that is scrolled far
    /// out of view is not built, carries no probe, and must not hold the lens, which would stay where it last was).
    selected_in_view: bool,
    /// The window is an Open / Save dialog: a click goes to the folder there, whatever `sidebar_in_new_tab` says.
    in_dialog: bool,
    /// The tree of one pinned folder (`sidebar_pins_tree`): its only root. The pin's own row in the sidebar stands for the root, so the
    /// root's row is not drawn here (it is a row of no height, see `taller_rows`).
    pin: Option<PathBuf>,
    /// The user's profile folder, asked once (the first root).
    home: Option<PathBuf>,
    /// The open folder, the follow setting and whether the other branches close with it, as the model was last told.
    followed: Option<(Option<PathBuf>, bool, bool)>,
    /// The other branches are about to close (see `close_others_soon`).
    closing: Option<gpui::Task<()>>,
    /// They have not closed yet.
    closing_due: bool,
    /// The other branches have just closed after a click in the tree: the open folder's row and where its top was, to keep it there.
    hold: Option<(NodeId, f32)>,
    /// The open place was Home at the last frame (issue 3186: see [`scroll_to_top_for_home`]).
    was_home: bool,
    /// A click in the tree opened this tab: its folder is scrolled into view even with the pointer over the sidebar, as the other
    /// branches have closed and the clicked row is not where it was.
    show_open: bool,
    /// Set when Home has just opened: the sidebar goes back to its top at the next paint, unless the pointer is over it.
    to_top: bool,
    watchers: HashMap<String, DirWatch>,
    /// Typing a folder's first letters moves the keyboard to it, as in Explorer's tree and our file list (Discord, 2026-12-09).
    typed: crate::shell::desktop::typeahead::TypeSelect,
    pending_watch: HashSet<String>,
    wanted: HashSet<String>,
    tx: mpsc::UnboundedSender<Msg>,
    _rx_task: gpui::Task<()>,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<TreeEvent> for SidebarTree {}

/// What one tree of the sidebar was like in a tab, while another tab is in front (`Settings::sidebar_tree_per_tab`).
#[derive(Clone, Default)]
struct KeptTree {
    open: OpenState,
    followed: Option<(Option<PathBuf>, bool, bool)>,
    was_home: bool,
    slid: f32,
    slid_marked: Option<(NodeId, u16)>,
    slid_cursor: Option<(NodeId, u16)>,
}

/// The sidebar's trees as a tab left them (discussion 8743).
#[derive(Clone, Default)]
pub(super) struct KeptTrees {
    folders: KeptTree,
    /// The pinned folders' own trees, by the folder's key.
    pins: HashMap<String, KeptTree>,
    held: Option<Held>,
    clicked: Option<String>,
    /// How far the sidebar was scrolled: the trees are part of its content. `None`: it stays where it is, as for a new tab, whose row may
    /// just have been clicked.
    scroll_y: Option<f32>,
}

/// A tab's part in `Settings::sidebar_tree_per_tab`. It is kept in the tab, so it goes where the tab goes and ends with it.
#[derive(Clone, Default)]
pub(super) enum TabTree {
    /// The tab has not been in front yet: its tree starts closed.
    #[default]
    New,
    /// The sidebar's trees are this tab's now.
    Shown,
    Kept(Box<KeptTrees>),
}

/// Where a scroll area `most` pixels longer than its view ends up when it is sent to `y` (offsets run from 0 down).
fn scroll_within(y: f32, most: f32) -> f32 {
    y.clamp(-most.max(0.0), 0.0)
}

/// The tree's owner in the window: the view (made when the setting is on), the sidebar's scroll handle, and the rail's hover
/// peek flag. A window without the setting holds nothing but this empty value.
#[derive(Default)]
pub struct Holder {
    view: Option<Entity<SidebarTree>>,
    scroll: ScrollHandle,
    /// The rail's hover peek has a handle of its own (issue 3054): the rail and the peek are both painted, and one handle shared by
    /// two lists of different heights (the peek's rows, headings and drive bars are taller than the rail's icons) took the height of
    /// whichever was laid out last, so the wide list could not be scrolled to its end.
    peek_scroll: ScrollHandle,
    /// Relative scroll position captured from the collapsed rail when the peek opened before its first layout (`peek_max == 0`),
    /// applied once the peek's own `max_offset` becomes known (issue #4408).
    pending_peek_frac: Option<f32>,
    /// The sidebar being built is the rail's hover peek, the full sidebar drawn over the content. It shows the tree; the rail does not.
    in_peek: bool,
    sub: Option<gpui::Subscription>,
    /// The pinned folders' own trees (`sidebar_pins_tree`), by the folder's key.
    pins: HashMap<String, (Entity<SidebarTree>, gpui::Subscription)>,
    /// The pinned folders the trees were last made for, so an unchanged list is not re-normalised every frame.
    pins_seen: Vec<PathBuf>,
    /// Which tree the open folder is shown in, as one folder can be in several (a pinned Documents that lies in a pinned OneDrive).
    held: Option<Held>,
    /// The folder last clicked in a tree.
    clicked: Option<String>,
    /// `Settings::sidebar_tree_per_tab` at the last frame.
    per_tab: bool,
    /// Where the front tab had the sidebar scrolled to, while its folders are still being listed: until then the sidebar can be too
    /// short for it.
    scroll_back: Option<f32>,
    /// The folder a click in a tree last opened in a tab of its own.
    opened: Option<String>,
    /// The sideways bar's track in the window (its left edge and its width, measured at every paint), for a click on it.
    bar_track: Rc<Cell<(f32, f32)>>,
    /// Where in the thumb a drag of it took hold, so that the thumb stays under the pointer as it was grabbed.
    bar_grab: Rc<Cell<f32>>,
}

/// A drag of the sideways bar's thumb.
#[derive(Clone)]
struct TreeBarDrag;

/// The tree that shows the open folder: see [`holder_of`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum Held {
    /// The Folders section.
    Folders,
    /// The tree of the pinned folder with this key.
    Pin(String),
}

/// Which tree shows the open folder `cur`. The one that had it keeps it while the folder is in there, so that a click in one tree
/// does not open a branch in another; a pinned folder gone to in any other way than by a click in a tree is its own; otherwise it is
/// the pinned folder closest to it. `None`: no pinned folder has it.
fn holder_of(held: Option<&Held>, clicked: Option<&str>, pins: &[String], cur: &str) -> Option<Held> {
    if clicked != Some(cur) && pins.iter().any(|p| p == cur) {
        return Some(Held::Pin(cur.to_string()));
    }
    match held {
        Some(Held::Folders) => return Some(Held::Folders),
        Some(Held::Pin(k)) if pins.contains(k) && is_under(k, cur) => return Some(Held::Pin(k.clone())),
        _ => {}
    }
    pins.iter().filter(|p| is_under(p, cur)).max_by_key(|p| p.len()).map(|p| Held::Pin(p.clone()))
}

impl Holder {
    pub(super) fn scroll_handle(&self) -> &ScrollHandle {
        if self.in_peek { &self.peek_scroll } else { &self.scroll }
    }

    /// Synchronizes the collapsed icon rail's scroll position from the hover-expanded sidebar when the peek closes,
    /// keeping both views aligned while preserving each list's own independent scroll limit (issue #4408).
    pub(super) fn sync_rail_from_peek(&mut self) {
        self.pending_peek_frac = None;
        let peek_y = f32::from(self.peek_scroll.offset().y);
        let peek_max = f32::from(self.peek_scroll.max_offset().y);
        let rail_max = f32::from(self.scroll.max_offset().y);
        let target_y = sync_scroll_y(peek_y, peek_max, rail_max);
        self.scroll.set_offset(point(self.scroll.offset().x, px(target_y)));
    }

    /// Synchronizes the hover-expanded sidebar's scroll position from the collapsed icon rail when the peek opens,
    /// so hovering a rail icon reveals the matching region of the expanded sidebar (issue #4408).
    pub(super) fn sync_peek_from_rail(&mut self) {
        let rail_y = f32::from(self.scroll.offset().y);
        let rail_max = f32::from(self.scroll.max_offset().y);
        let peek_max = f32::from(self.peek_scroll.max_offset().y);
        if peek_max > 0.0 {
            self.pending_peek_frac = None;
            let target_y = sync_scroll_y(rail_y, rail_max, peek_max);
            self.peek_scroll.set_offset(point(self.peek_scroll.offset().x, px(target_y)));
        } else if rail_max > 0.0 && rail_y < 0.0 {
            self.pending_peek_frac = Some((-rail_y / rail_max).clamp(0.0, 1.0));
            self.peek_scroll.set_offset(point(self.peek_scroll.offset().x, px(rail_y)));
        } else {
            self.pending_peek_frac = None;
            self.peek_scroll.set_offset(point(self.peek_scroll.offset().x, px(0.)));
        }
    }

    /// Applies any deferred rail-to-peek scroll sync once the peek has completed its first layout.
    pub(super) fn apply_pending_peek_sync(&mut self) {
        if let Some(frac) = self.pending_peek_frac {
            let peek_max = f32::from(self.peek_scroll.max_offset().y);
            if peek_max > 0.0 {
                self.pending_peek_frac = None;
                self.peek_scroll.set_offset(point(self.peek_scroll.offset().x, px(-(frac * peek_max))));
            }
        }
    }

    /// `rail`: the sidebar is the strip of icons, which shows no tree and keeps its place.
    fn keep(&mut self, rail: bool, cx: &mut App) -> KeptTrees {
        KeptTrees {
            folders: self.view.as_ref().map(|v| v.update(cx, |t, cx| t.keep(cx))).unwrap_or_default(),
            pins: self.pins.iter().map(|(key, (v, _))| (key.clone(), v.update(cx, |t, cx| t.keep(cx)))).collect(),
            held: self.held.take(),
            clicked: self.clicked.take(),
            // (left before its folders were listed, the tab keeps the place it was on its way to)
            scroll_y: Some(self.scroll_back.take().unwrap_or(f32::from(self.scroll.offset().y))).filter(|_| !rail),
        }
    }

    fn bring_back(&mut self, kept: KeptTrees, rail: bool, cx: &mut App) {
        if let Some(v) = &self.view {
            v.update(cx, |t, cx| t.bring_back(&kept.folders, cx));
        }
        for (key, (v, _)) in &self.pins {
            let pin = kept.pins.get(key).cloned().unwrap_or_default();
            v.update(cx, |t, cx| t.bring_back(&pin, cx));
        }
        (self.held, self.clicked) = (kept.held, kept.clicked);
        self.scroll_back = None;
        if let Some(y) = kept.scroll_y.filter(|_| !rail) {
            self.scroll.set_offset(point(self.scroll.offset().x, px(y)));
            self.scroll_back = self.settling(cx).then_some(y);
        }
    }

    fn settling(&self, cx: &App) -> bool {
        self.views().iter().any(|v| v.read(cx).model.settling())
    }

    /// Takes the sidebar on to the place its tab left it at, while the folders above that place are still being listed.
    fn scroll_on(&mut self, cx: &App) {
        let Some(y) = self.scroll_back else { return };
        let (now, most) = (f32::from(self.scroll.offset().y), f32::from(self.scroll.max_offset().y));
        // (not where it was sent: the user scrolled, or the tree went to the open folder)
        if (now - scroll_within(y, most)).abs() > 1.0 {
            self.scroll_back = None;
            return;
        }
        self.scroll.set_offset(point(self.scroll.offset().x, px(y)));
        self.scroll_back = self.settling(cx).then_some(y);
    }

    /// Every tree of the window: the Folders section's and the pinned folders'.
    pub(super) fn views(&self) -> Vec<Entity<SidebarTree>> {
        self.view.iter().cloned().chain(self.pins.values().map(|(v, _)| v.clone())).collect()
    }
}

/// Maps a vertical GPUI scroll offset (`<= 0.0`) from a list with `src_max` (`>= 0.0`) to a destination list with
/// `dst_max` (`>= 0.0`), preserving relative scroll progress while staying within the destination's own limit
/// (issue #4408, preserving issue #3054's independent scroll ranges).
pub(super) fn sync_scroll_y(src_y: f32, src_max: f32, dst_max: f32) -> f32 {
    if src_max <= 0.0 || dst_max <= 0.0 {
        return 0.0;
    }
    let frac = (-src_y / src_max).clamp(0.0, 1.0);
    -(frac * dst_max)
}

/// How many of a folder's folders are looked into for folders of their own (`DirItem::leaf`), in one listing or one report of its
/// watcher; the rest keep their arrow.
const LEAF_PROBES: usize = 512;

/// The folders of a folder, on a worker thread. Each one on a local disk is looked into, up to [`LEAF_PROBES`], so that one with no
/// folder inside shows no arrow (discussion 1232). Not looked into: a network folder (a look per folder costs a round trip), a cloud
/// placeholder (looking may fetch it), a link or a junction (it leads elsewhere).
fn list_folders(path: &Path) -> Result<Vec<DirItem>, ListFailure> {
    let mut out = Vec::new();
    let mut leaves = Vec::new();
    let probe = !rf_win::drives::is_network_path(path);
    let r = rf_win::list_dir(path, 4096, &|| false, &mut |batch| {
        for e in batch.iter().filter(|e| e.is_dir()) {
            leaves.push(probe && may_look_into(e));
            out.push(dir_item(e));
        }
    });
    let mut probed = 0;
    for (item, may) in out.iter_mut().zip(leaves) {
        if may && probed < LEAF_PROBES {
            probed += 1;
            item.leaf = holds_no_folder(path, &item.name);
        }
    }
    match r {
        Ok(_) => Ok(out),
        Err(ListError::NotFound) => Err(ListFailure::NotFound),
        Err(e) => Err(ListFailure::Other(crate::i18n::td(&e.to_string()))),
    }
}

fn may_look_into(e: &rf_core::Entry) -> bool {
    !e.is_symlink() && !e.is_cloud_placeholder()
}

fn holds_no_folder(dir: &Path, name: &str) -> bool {
    rf_win::has_subfolder(&dir.join(name)) == Some(false)
}

/// What the watcher's names are now: a folder (with its flags) or nothing the tree shows (gone, or a file). `Err`: it can't be told
/// (the folder itself went, no access...) and the folder is listed again instead.
/// A folder is looked into as in [`list_folders`]: a new or renamed one had an arrow with no folder in it, and so did the open folder
/// after a file was saved in it (Windows reports that as a change of the folder).
fn read_changes(dir: &Path, names: Vec<String>) -> Result<Vec<Change>, ListError> {
    let probe = !rf_win::drives::is_network_path(dir);
    let mut probed = 0;
    names
        .into_iter()
        .map(|n| {
            rf_win::stat_entry(dir, &n).map(|e| match e {
                Some(e) if e.is_dir() => {
                    let mut item = dir_item(&e);
                    if probe && may_look_into(&e) && probed < LEAF_PROBES {
                        probed += 1;
                        item.leaf = holds_no_folder(dir, &item.name);
                    }
                    Change { name: e.name.to_string(), item: Some(item) }
                }
                _ => Change { name: n, item: None },
            })
        })
        .collect()
}

fn dir_item(e: &rf_core::Entry) -> DirItem {
    DirItem {
        name: e.name.to_string(),
        label: e.label.as_deref().map(str::to_string),
        hidden: e.is_hidden(),
        system: e.is_system(),
        own_icon: rf_win::thumbs::folder_has_own_icon(e.attrs),
        leaf: false,
    }
}

fn root_kind(k: DriveKind) -> RootKind {
    match k {
        DriveKind::Removable => RootKind::Removable,
        DriveKind::Network => RootKind::Network,
        DriveKind::Optical => RootKind::Optical,
        _ => RootKind::Fixed,
    }
}

/// The theme folder's picture for a tree row: every folder's, as in the file list (docs/themes.md). A root is a drive or the
/// profile and keeps its own icon. Pure.
fn theme_picture(theme: Option<PathBuf>, root: Option<RootKind>) -> Option<PathBuf> {
    theme.filter(|_| root.is_none())
}

/// Windows' own pictures for the roots and the folders: the Explorer look's, or the other look's with its switch on (issue 1211).
fn windows_icons(cx: &App) -> bool {
    let s = cx.global::<crate::settings::Settings>();
    s.windows_file_explorer_theme || s.sidebar_windows_icons
}

/// Whether the tree's folders without an icon of their own show Windows' plain folder, as the file list does: with Windows' own
/// icons on in the sidebar. `replaced`: a theme or an icon pack draws the folders, and the outline stands in until its picture has
/// come. Pure.
fn windows_folder(windows_icons: bool, replaced: bool) -> bool {
    windows_icons && !replaced
}

/// The profile folder root when shown in the Folders tree, or `None` when `sidebar_tree_hide_profile` hides it (discussions 518, 7601). Pure.
fn profile_root(home: Option<&Path>, hide_profile: bool) -> Option<RootSpec> {
    let home = home.filter(|_| !hide_profile)?;
    Some(RootSpec { label: rf_core::history::display_name(home), path: home.to_path_buf(), kind: RootKind::Profile })
}

/// Whether the user profile root was added or removed between two root lists. Pure.
fn profile_root_changed(old: &[(PathBuf, String, RootKind)], new: &[(PathBuf, String, RootKind)]) -> bool {
    old.iter().any(|(_, _, k)| *k == RootKind::Profile) != new.iter().any(|(_, _, k)| *k == RootKind::Profile)
}

/// Freedesktop names for tree roots, so a drive row is a disk or a CD rather than a folder.
fn root_icon_names(kind: RootKind) -> &'static [&'static str] {
    match kind {
        RootKind::Profile => &["user-home", "folder-home"],
        RootKind::Fixed => &["drive-harddisk", "drive-harddisk-system"],
        RootKind::Removable => &["drive-removable-media", "drive-harddisk-usb", "drive-harddisk"],
        RootKind::External => &["drive-harddisk-usb", "drive-harddisk"],
        RootKind::Network => &["network-server", "folder-remote"],
        RootKind::Optical => &["drive-optical", "drive-cdrom"],
    }
}

impl SidebarTree {
    fn new(places: Entity<Places>, images: Entity<crate::image_cache::ImageCache>, scroll: ScrollHandle, pin: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        let task = cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                if this.update(cx, |t, cx| t.on_msg(msg, cx)).is_err() {
                    break;
                }
            }
        });
        // drives come and go: the roots follow the sidebar's own list of places
        let sub = cx.observe(&places, |t, _, cx| t.refresh_roots(cx));
        let tags_sub = cx.observe_global::<crate::tags::Tags>(|_, cx| cx.notify());
        let theme_sub = cx.observe_global::<crate::settings::Settings>(|t, cx| {
            t.refresh_roots(cx);
            cx.notify();
        });
        let mut this = Self {
            model: NavTree::new(),
            places,
            images,
            scroll,
            focus: cx.focus_handle(),
            tree_top: Rc::new(Cell::new(0.)),
            tree_w: Rc::new(Cell::new(0.)),
            row_h: ROW_H,
            taller: Vec::new(),
            slide: Slide::REST,
            slid_marked: None,
            slid_cursor: None,
            slid_width: 0.,
            deepest: (u64::MAX, 0),
            taller_for: None,
            epoch: Instant::now(),
            goal: None,
            last_roots: Vec::new(),
            shown_elsewhere: false,
            lens: None,
            selected_in_view: true,
            in_dialog: false,
            pin,
            home: dirs::home_dir(),
            followed: None,
            closing: None,
            closing_due: false,
            hold: None,
            was_home: false,
            show_open: false,
            to_top: false,
            typed: Default::default(),
            watchers: HashMap::new(),
            pending_watch: HashSet::new(),
            wanted: HashSet::new(),
            tx,
            _rx_task: task,
            _subs: vec![sub, tags_sub, theme_sub],
        };
        this.refresh_roots(cx);
        this
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// The profile folder first (unless hidden by `sidebar_tree_hide_profile`), then the drives, as the sidebar's places have them.
    fn refresh_roots(&mut self, cx: &mut Context<Self>) {
        if let Some(pin) = self.pin.clone() {
            if self.model.root_count() == 0 {
                // (the root's row is not drawn: its kind and its name are not seen)
                let reqs = self.model.set_roots(vec![RootSpec { label: String::new(), path: pin, kind: RootKind::Fixed }], self.now());
                self.start_loads(reqs, cx);
            }
            return;
        }
        let hide_profile = cx.global::<crate::settings::Settings>().sidebar_tree_hide_profile;
        let places = self.places.read(cx);
        if !places.loaded {
            return;
        }
        let mut specs = Vec::new();
        if let Some(root) = profile_root(self.home.as_deref(), hide_profile) {
            specs.push(root);
        }
        for d in &places.drives {
            // (an external hard disk is a fixed disk to Windows; it gets the eject button all the same, discussion 762)
            let kind = if d.external { RootKind::External } else { root_kind(d.kind) };
            specs.push(RootSpec { path: d.root.clone(), label: crate::places::drive_name(d), kind });
        }
        let key: Vec<(PathBuf, String, RootKind)> = specs.iter().map(|s| (s.path.clone(), s.label.clone(), s.kind)).collect();
        if key == self.last_roots {
            // (the drives' space may be another)
            cx.notify();
            return;
        }
        // toggling `sidebar_tree_hide_profile` adds or removes the profile root: clear the cached follow target so the next sync
        // re-marks the open folder under its remaining root (discussions 518, 7601)
        if profile_root_changed(&self.last_roots, &key) {
            self.followed = None;
        }
        self.last_roots = key;
        let reqs = self.model.set_roots(specs, self.now());
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    /// Called by the window at every frame the section is drawn: the settings that shape the tree and the open folder.
    pub fn sync(&mut self, cur: Option<&Path>, home: bool, shown_elsewhere: bool, lens: Option<(u64, isize)>, cx: &mut Context<Self>) {
        if self.shown_elsewhere != shown_elsewhere || self.lens != lens {
            self.shown_elsewhere = shown_elsewhere;
            self.lens = lens;
            cx.notify();
        }
        // Home is no folder, so the follow step has no row to scroll to and the sidebar stayed where the last folder had left it
        if scroll_to_top_for_home(self.was_home, home, cx.global::<crate::settings::Settings>().sidebar_tree_follow) {
            self.to_top = true;
            cx.notify();
        }
        self.was_home = home;
        let s = cx.global::<crate::settings::Settings>();
        let filter = TreeFilter { show_hidden: s.show_hidden, show_system: s.show_system_files, dot_hidden: !s.show_dot_files };
        // (a place the sidebar already shows selected, a pinned Desktop, is not opened in the tree as well: Discord, 2026-11-29, a click
        // on the pinned Desktop unfolded the whole user folder below; `follow_pin` is the switch for those who want it. Issue 7670)
        // Only one tree should expand and scroll for each navigation.
        let follow = s.sidebar_tree_follow && !shown_elsewhere;
        let mut changed = self.model.set_filter(filter);
        let close = follow && self.closes_others(cx);
        let same = self.followed.as_ref().is_some_and(|(at, f, c)| at.as_deref() == cur && *f == follow && *c == close);
        if !same {
            self.followed = Some((cur.map(Path::to_path_buf), follow, close));
            let reqs = self.model.follow(cur, self.now(), follow);
            self.start_loads(reqs, cx);
            self.closing = None;
            self.closing_due = false;
            if close {
                // (files held over a folder open it: the rows must not move before they are dropped)
                if cx.has_active_drag() {
                    self.close_others_soon(cx);
                } else {
                    self.model.close_others(self.now());
                }
            }
            changed = true;
        }
        if changed {
            self.after_change(cx);
        }
    }

    /// Whether the open folder's own row is in the tree now (the row that is drawn selected).
    pub fn has_selected_row(&self) -> bool {
        self.selected_in_view && self.model.marked_row().is_some_and(|(_, own)| own)
    }

    fn after_change(&mut self, cx: &mut Context<Self>) {
        self.sync_watchers(cx);
        cx.notify();
    }

    fn start_loads(&mut self, reqs: Vec<LoadRequest>, cx: &mut Context<Self>) {
        for req in reqs {
            let path = req.path.clone();
            let work = cx.background_spawn(async move { list_folders(&path) });
            cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |t, cx| t.finish_load(req, result, cx));
            })
            .detach();
        }
        if self.model.any_loading() {
            // wake up once the first listing has taken long enough to show the spinner
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(SLOW_LOAD_MS + 30)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }

    fn finish_load(&mut self, req: LoadRequest, result: Result<Vec<DirItem>, ListFailure>, cx: &mut Context<Self>) {
        let more = self.model.apply_listing(&req, result, self.now());
        self.start_loads(more, cx);
        self.after_change(cx);
    }

    fn on_msg(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Changes(dir, changes) => {
                if self.model.apply_changes(&dir, changes) {
                    self.after_change(cx);
                }
            }
            Msg::Rescan(dir) => {
                let reqs = self.model.rescan(&dir);
                self.start_loads(reqs, cx);
            }
        }
    }

    /// These folders changed and their watchers may not have said so: the ones the tree has listed are listed again.
    pub(super) fn reread(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        for dir in dirs {
            let reqs = self.model.rescan(dir);
            self.start_loads(reqs, cx);
        }
    }

    /// These folders got or lost something: the closed ones that have a row are looked into again for their arrow. Windows tells a
    /// folder's watcher about a change inside one of its folders only once something lists that one.
    pub(super) fn look_into_again(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        for dir in dirs.iter().filter(|d| self.model.has_closed(d)) {
            let (Some(parent), Some(name)) = (dir.parent().map(Path::to_path_buf), dir.file_name().map(|n| n.to_string_lossy().into_owned())) else { continue };
            let tx = self.tx.clone();
            cx.background_spawn(async move {
                // (a network folder is never looked into, and a server that is off would hold this thread for long)
                if rf_win::drives::is_network_path(&parent) {
                    return;
                }
                if let Ok(changes) = read_changes(&parent, vec![name]) {
                    let _ = tx.unbounded_send(Msg::Changes(parent, changes));
                }
            })
            .detach();
        }
    }

    /// One watcher per open folder (never more than the model allows), none for closed ones.
    fn sync_watchers(&mut self, cx: &mut Context<Self>) {
        let want: HashMap<String, PathBuf> = self.model.watch_set().into_iter().map(|p| (norm(&p), p)).collect();
        self.watchers.retain(|k, _| want.contains_key(k));
        self.pending_watch.retain(|k| want.contains_key(k));
        self.wanted = want.keys().cloned().collect();
        for (key, path) in want {
            if self.watchers.contains_key(&key) || !self.pending_watch.insert(key.clone()) {
                continue;
            }
            let tx = self.tx.clone();
            // Opening the directory handle can block (an offline share): not on the UI thread.
            let setup = cx.background_spawn(async move {
                let dir = path.clone();
                rf_win::watch::watch_dir_changes(&path, Duration::from_millis(250), move |ch| {
                    // read on the watcher's own thread: which names are folders now
                    let msg = if ch.rescan || ch.names.is_empty() {
                        Msg::Rescan(dir.clone())
                    } else {
                        match read_changes(&dir, ch.names) {
                            Ok(c) => Msg::Changes(dir.clone(), c),
                            Err(_) => Msg::Rescan(dir.clone()),
                        }
                    };
                    let _ = tx.unbounded_send(msg);
                })
                .map_err(|e| log::warn!("tree watch {path:?}: {e}"))
                .ok()
            });
            cx.spawn(async move |this, cx| {
                let w = setup.await;
                let _ = this.update(cx, |t, _| {
                    t.pending_watch.remove(&key);
                    if let Some(w) = w
                        && t.wanted.contains(&key)
                    {
                        t.watchers.insert(key, w);
                    }
                });
            })
            .detach();
        }
    }

    // ---- the user ----------------------------------------------------------------------------

    fn follow_setting(&self, cx: &App) -> bool {
        cx.global::<crate::settings::Settings>().sidebar_tree_follow
    }

    /// Whether going to a folder closes the branches that do not lead to it (issue 6866). A pinned folder's own tree is left alone.
    fn closes_others(&self, cx: &App) -> bool {
        let s = cx.global::<crate::settings::Settings>();
        s.sidebar_tree_follow && s.sidebar_tree_close_others && self.pin.is_none()
    }

    /// Closes the branches that do not lead to the open folder once a second click can no longer come: closed at the first click, the
    /// rows would move and the second click of a double click would open or close another folder. Files being dragged are waited for.
    fn close_others_soon(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        let wait = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as u64;
        #[cfg(not(windows))]
        let wait = 500;
        // (the second click counts when the button comes up again: a little longer than the system's time between the two)
        let wait = Duration::from_millis(wait + 150);
        self.closing_due = true;
        self.closing = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(wait).await;
                let again = this.update(cx, |t, cx| {
                    if cx.has_active_drag() {
                        return true;
                    }
                    t.closing_due = false;
                    let was = t.model.marked_row().map(|(row, _)| (t.model.rows()[row].id, row_top(row, t.row_h, &t.taller)));
                    if t.model.close_others(t.now()) {
                        t.hold = was;
                        t.after_change(cx);
                    }
                    false
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn click_row(&mut self, id: NodeId, ev: &ClickEvent, cx: &mut Context<Self>) {
        let Some(path) = self.model.path_of(id).map(Path::to_path_buf) else { return };
        if ev.modifiers().control {
            self.model.set_cursor(id);
            cx.emit(TreeEvent::OpenBeside(path));
        } else if cx.global::<crate::settings::Settings>().sidebar_in_new_tab && !self.in_dialog && !self.model.is_marked(&path) {
            // (as on the sidebar's other rows: the folder in front gets no second tab, and a double click one tab)
            self.model.set_cursor(id);
            if ev.click_count() < 2 {
                cx.emit(TreeEvent::OpenTab(path, ev.modifiers().shift));
            }
        } else {
            self.select(id, path, cx);
        }
        cx.notify();
    }

    /// The row is the selected one; the window navigates, and the follow step that comes with the new place finds it done.
    fn select(&mut self, id: NodeId, path: PathBuf, cx: &mut Context<Self>) {
        // (the folder that is open already is no other folder: what was opened by hand stays)
        let other = self.model.selected_id() != Some(id);
        self.model.select_node(id);
        let follow = self.follow_setting(cx);
        let close = self.closes_others(cx);
        self.followed = Some((Some(path.clone()), follow, close));
        if close && other {
            self.close_others_soon(cx);
        }
        cx.emit(TreeEvent::Navigate(path));
    }

    fn toggle(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let reqs = self.model.toggle(id, self.now());
        self.model.set_cursor(id);
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    /// A pinned folder's tree: whether it is open, whether it has an arrow, whether its listing is taking long.
    fn pin_state(&self) -> (bool, bool, bool) {
        self.model.rows().first().map_or((false, false, false), |r| {
            let i = self.model.info(r, self.now());
            (i.expanded, i.can_expand, i.slow)
        })
    }

    /// The arrow of a pinned folder's own row.
    pub(super) fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.model.rows().first().map(|r| r.id) {
            let reqs = self.model.toggle(id, self.now());
            self.start_loads(reqs, cx);
            self.after_change(cx);
        }
    }

    /// The row the keyboard may be on in place of `row`: never the pinned folder's own, which is not drawn here.
    fn keyboard_row(&mut self, row: usize) -> usize {
        if self.pin.is_none() || row > 0 {
            return row;
        }
        if let Some(id) = self.model.rows().get(1).map(|r| r.id) {
            self.model.set_cursor(id);
        }
        1
    }

    /// Closes every open folder of the tree (issue 790).
    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        if self.model.collapse_all(self.now()) {
            self.after_change(cx);
        }
    }

    /// Closes the tree's open folders on drive `letter` before it is ejected; their watchers go with them (issue 1212).
    pub fn release_drive(&mut self, letter: char, cx: &mut Context<Self>) {
        if self.model.collapse_drive(letter, self.now()) {
            self.after_change(cx);
        }
    }

    /// Lets go of the open folders at or under `paths`, which are about to be deleted, moved or renamed (issue 1236; see
    /// `NavTree::collapse_under`).
    pub fn release_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.model.collapse_under(paths, self.now()) {
            self.after_change(cx);
        }
    }

    /// The tree as the tab that leaves the front has it.
    fn keep(&mut self, cx: &App) -> KeptTree {
        // (no second click can come any more, see `close_others_soon`)
        self.closing = None;
        if std::mem::take(&mut self.closing_due) && self.closes_others(cx) {
            self.model.close_others(self.now());
        }
        KeptTree {
            open: self.model.open_state(self.now()),
            // (a walk that was still on its way to the open folder starts again when the tab is back)
            followed: self.followed.take().filter(|_| !self.model.following()),
            was_home: self.was_home,
            slid: self.slide.to,
            slid_marked: self.slid_marked,
            slid_cursor: self.slid_cursor,
        }
    }

    /// The tree as the tab that comes to the front left it. The next `sync` follows the open folder only if the tab has gone to
    /// another one since.
    fn bring_back(&mut self, kept: &KeptTree, cx: &mut Context<Self>) {
        let reqs = self.model.restore(&kept.open, self.now());
        self.followed = kept.followed.clone();
        self.was_home = kept.was_home;
        self.slide = Slide { from: kept.slid, to: kept.slid, since: None };
        (self.slid_marked, self.slid_cursor) = (kept.slid_marked, kept.slid_cursor);
        // (counted again: another tab's rows can be as many and less deep)
        self.deepest = (u64::MAX, 0);
        (self.goal, self.hold, self.to_top, self.show_open) = (None, None, false, false);
        // (`keep` has not run when the tab in front was closed: its click must not close the branches of this one)
        (self.closing, self.closing_due) = (None, false);
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    /// Whether any folder of the tree is open.
    pub fn any_open(&self) -> bool {
        self.model.any_open()
    }

    fn retry(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let reqs = self.model.retry(id, self.now());
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        if m.control || m.alt || m.platform {
            return;
        }
        if key == "menu" || (key == "f10" && m.shift) {
            if let Some(row) = self.model.cursor_row()
                && let Some(path) = self.model.rows().get(row).and_then(|r| self.model.path_of(r.id)).map(Path::to_path_buf)
            {
                cx.stop_propagation();
                cx.emit(TreeEvent::KeyMenu(path, self.row_anchor(row)));
            }
            return;
        }
        // F2 renames the folder the keyboard is on, as in Explorer's tree (Discord, 2026-12-16: the tree had no rename on the keyboard;
        // the file list's F2 is bound to its own context, so it never reached a focused tree)
        if key == "f2" && !m.shift {
            cx.stop_propagation();
            self.rename_cursor(cx);
            return;
        }
        // Delete deletes the folder the keyboard is on and Shift+Delete deletes it for good (issue 3765: the
        // delete actions are bound to the file list's own context, so a focused tree never heard the key)
        if key == "delete" {
            cx.stop_propagation();
            self.delete_cursor(m.shift, cx);
            return;
        }
        // Plus and minus open and close the folder the cursor is on, as in Explorer's tree (issue 38). With or without Shift: "+" is a
        // shifted key on most layouts. (Tab and Escape hand the keyboard to the file list, below.)
        let typed = ev.keystroke.key_char.as_deref();
        let plus_minus = match (key, typed) {
            ("+", _) | ("add", _) | (_, Some("+")) => Some(TreeKey::Open),
            ("-", _) | ("subtract", _) | (_, Some("-")) => Some(TreeKey::Close),
            // (the star opens everything below, a few levels deep: `TreeKey::OpenAll`)
            ("*", _) | ("multiply", _) | (_, Some("*")) => Some(TreeKey::OpenAll),
            _ => None,
        };
        if let Some(k) = plus_minus {
            cx.stop_propagation();
            self.apply_key(k, cx);
            return;
        }
        // a letter or a digit (with Shift too) goes to the folder whose name starts with what was typed
        if let Some(ch) = typed
            && !ch.is_empty()
            && ch.chars().all(|c| !c.is_control() && !c.is_whitespace())
            && !matches!(key, "up" | "down" | "left" | "right" | "home" | "end" | "enter" | "escape" | "tab")
        {
            cx.stop_propagation();
            let now = self.now();
            let items: Vec<(NodeId, &str)> = self
                .model
                .rows()
                .iter()
                .filter(|r| r.kind == rf_core::navtree::RowKind::Node && (self.pin.is_none() || r.depth > 0))
                .map(|r| (r.id, self.model.info(r, now).label))
                .collect();
            let cursor = self.model.cursor_row().and_then(|i| self.model.rows().get(i)).map(|r| r.id);
            if let Some(id) = self.typed.key(ch, now, &items, cursor.as_ref()) {
                self.model.set_cursor(id);
                if let Some(row) = self.model.cursor_row() {
                    self.goal = Some(Goal { row, centre: false, tries: 2 });
                }
                cx.notify();
            }
            return;
        }
        if m.shift {
            return;
        }
        // (a closed folder opens towards its text, so with Left in a right-to-left window)
        let k = match crate::rtl::key_along_reading(key, gpui::layout_rtl()) {
            "up" => TreeKey::Up,
            "down" => TreeKey::Down,
            "left" => TreeKey::Left,
            "right" => TreeKey::Right,
            "home" => TreeKey::Home,
            "end" => TreeKey::End,
            "enter" => TreeKey::Enter,
            "escape" | "tab" => {
                cx.stop_propagation();
                cx.emit(TreeEvent::Leave);
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        self.apply_key(k, cx);
    }

    /// Asks the window to rename the folder under the keyboard's row (a drive's root has no name to change: the window ignores it).
    fn rename_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.model.cursor_row()
            && let Some(path) = self.model.rows().get(row).and_then(|r| self.model.path_of(r.id)).map(Path::to_path_buf)
        {
            cx.emit(TreeEvent::Rename(path));
        }
    }

    /// Asks the window to paste into the folder under the keyboard's row, the way the folder menu Paste row does.
    /// A drive root can be pasted into. The quiet error line under a folder is left alone.
    fn paste_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.model.cursor_row()
            && let Some(r) = self.model.rows().get(row)
            && r.kind == RowKind::Node
            && let Some(path) = self.model.path_of(r.id).map(Path::to_path_buf)
        {
            cx.emit(TreeEvent::Paste(path));
        }
    }

    /// Asks the window to delete the folder under the keyboard's row, the way the folder menu's Trash row does.
    /// A drive's root and the quiet error line under a folder are left alone.
    fn delete_cursor(&mut self, permanent: bool, cx: &mut Context<Self>) {
        if let Some(row) = self.model.cursor_row()
            && let Some(r) = self.model.rows().get(row)
            && r.kind == RowKind::Node
            && let Some(path) = self.model.path_of(r.id).and_then(delete_target)
        {
            cx.emit(TreeEvent::Delete(path, permanent));
        }
    }

    /// The keyboard came to the tree with Tab (issue 38: "the selected item should be made visible (jump to item) or if no item is
    /// selected, select the first"): the keyboard's row, else the open folder's, else the first, is brought into view and is where
    /// the arrows start.
    pub(super) fn keyboard_entered(&mut self, cx: &mut Context<Self>) {
        let row = self
            .model
            .cursor_row()
            .or_else(|| self.model.marked_row().map(|(r, _)| r))
            .or_else(|| (!self.model.rows().is_empty()).then_some(0));
        let Some(row) = row else { return };
        if self.model.cursor_row().is_none()
            && let Some(id) = self.model.rows().get(row).map(|r| r.id)
        {
            self.model.set_cursor(id);
        }
        self.goal = Some(Goal { row, centre: false, tries: 2 });
        cx.notify();
    }

    fn apply_key(&mut self, k: TreeKey, cx: &mut Context<Self>) {
        let r = self.model.key(k, self.now());
        self.start_loads(r.loads, cx);
        if let Some(row) = r.cursor_row.map(|row| self.keyboard_row(row)) {
            self.goal = Some(Goal { row, centre: false, tries: 2 });
        }
        if let Some((id, path)) = r.navigate {
            self.select(id, path, cx);
        }
        if r.changed {
            self.after_change(cx);
        }
    }

    /// A sideways turn of the wheel (Shift and the wheel, a touchpad): the tree moves by hand, as far as its deepest row needs.
    /// Says whether the turn was the tree's to take: false where no row is deep enough for the tree to move at all, and the turn
    /// goes on to the sidebar (which takes a sideways turn as one up or down, as it always did).
    fn slide_by(&mut self, dx: f32, cx: &mut Context<Self>) -> bool {
        let most = sideways_most(self.deepest.1, self.tree_w.get());
        let to = (self.slide.to + dx).clamp(0.0, most);
        if (to - self.slide.to).abs() > 0.01 {
            self.slide = Slide { from: to, to, since: None };
            cx.notify();
        }
        most > 0.0
    }

    /// For the sideways bar: where the tree stands, how far it may go and how wide it is. `None` while no row is deep enough for
    /// the tree to move at all: then there is no bar.
    fn sideways_state(&self) -> Option<(f32, f32, f32)> {
        let width = self.tree_w.get();
        let most = sideways_most(self.deepest.1, width);
        (most > 0.5).then(|| (self.slide.at(Instant::now()).0.clamp(0.0, most), most, width))
    }

    /// The bar's thumb was put `left` pixels into its track (a drag, a click on the track): the tree goes there at once.
    fn slide_bar_to(&mut self, left: f32, track: f32, cx: &mut Context<Self>) {
        let width = self.tree_w.get();
        let most = sideways_most(self.deepest.1, width);
        // (right to left the tree begins at the track's right end)
        let left = if gpui::layout_rtl() { track * (1.0 - bar_thumb(0.0, most, width).1) - left } else { left };
        let to = bar_slide(left, track, most, width);
        if (to - self.slide.to).abs() > 0.01 || self.slide.since.is_some() {
            self.slide = Slide { from: to, to, since: None };
            cx.notify();
        }
    }

    /// Where the tree stands sideways in this frame. It is moved when the open folder's row or the keyboard's row becomes another
    /// one (or the sidebar another width), by the least that shows that row; never for a row that only came into view by scrolling.
    fn sideways(&mut self, mark: Option<(usize, bool)>, focused: bool, window: &mut Window) -> f32 {
        let width = self.tree_w.get();
        if width <= 1.0 {
            return 0.0; // not measured yet: the rows it would be moved for are looked at again when it is
        }
        let rows = self.model.rows();
        let at_row = |i: usize| rows.get(i).map(|r| (r.id, r.depth));
        let marked = mark.and_then(|(i, _)| at_row(i));
        let cursor = if focused { self.model.cursor_row().and_then(at_row) } else { None };
        if self.model.rows_gen() != self.deepest.0 {
            self.deepest = (self.model.rows_gen(), rows.iter().map(|r| r.depth).max().unwrap_or(0));
        }
        let mut moved_for = None;
        if (width - self.slid_width).abs() > 0.5 {
            self.slid_width = width;
            moved_for = cursor.or(marked);
        }
        if marked != self.slid_marked {
            self.slid_marked = marked;
            moved_for = marked.or(moved_for);
        }
        if cursor != self.slid_cursor {
            self.slid_cursor = cursor;
            moved_for = cursor.or(moved_for);
        }
        let (now, animated) = (Instant::now(), crate::settings::animations());
        let most = sideways_most(self.deepest.1, width);
        let to = match moved_for {
            Some((_, depth)) => sideways_goal(self.slide.to, indent_of(depth), width).min(most),
            None => self.slide.to.min(most),
        };
        self.slide.go(to, now, animated);
        let (x, sliding) = self.slide.at(now);
        if sliding {
            window.request_animation_frame();
        }
        x
    }

    /// The drive whose root this folder is.
    fn drive_at<'a>(&self, path: &Path, cx: &'a App) -> Option<&'a rf_win::drives::Drive> {
        self.places.read(cx).drives.iter().find(|d| d.root == path)
    }

    /// `taller`, kept while the rows, text size, drive-space switches and drives hold.
    fn refresh_taller(&mut self, rem: f32, cx: &App) {
        let s = cx.global::<crate::settings::Settings>();
        let key = (
            self.model.rows_gen(),
            rem.to_bits(),
            self.row_h.to_bits(),
            s.sidebar_drive_bars,
            s.sidebar_drive_space,
            self.places.read(cx).drives.iter().map(|d| (d.root.clone(), d.no_media)).collect::<Vec<_>>(),
        );
        if self.taller_for.as_ref() != Some(&key) {
            self.taller = self.taller_rows(rem, cx);
            self.taller_for = Some(key);
        }
    }

    /// See `taller`. The text under a name grows with the interface's text size (`rem`).
    fn taller_rows(&self, rem: f32, cx: &App) -> Vec<(usize, f32)> {
        if self.pin.is_some() {
            return vec![(0, -self.row_h)];
        }
        let space = DriveSpace::of(cx.global::<crate::settings::Settings>());
        let roots = self.model.rows().iter().enumerate().filter(|(_, r)| r.depth == 0);
        roots
            .filter_map(|(ix, r)| {
                let (bar, text) = space.shown(self.drive_at(self.model.path_of(r.id)?, cx)?);
                let more = if bar { BAR_ROOM } else { 0. } + if text { 2. + (rem * TEXT_ROOM).ceil() } else { 0. };
                (more > 0.).then_some((ix, more))
            })
            .collect()
    }

    // ---- drawing -----------------------------------------------------------------------------

    /// Where a menu for a row opens when it comes from the keyboard: under the row, kept inside the sidebar's visible part.
    fn row_anchor(&self, row: usize) -> Point<Pixels> {
        let b = self.scroll.bounds();
        let top = f32::from(b.origin.y) + f32::from(self.scroll.offset().y) + self.tree_top.get() + row_top(row, self.row_h, &self.taller);
        let y = (top + row_height(row, self.row_h, &self.taller)).clamp(f32::from(b.origin.y) + self.row_h, f32::from(b.origin.y + b.size.height).max(f32::from(b.origin.y) + self.row_h));
        point(b.origin.x + px(40.), px(y))
    }

    /// Moves the sidebar's scroll position to a wanted row. The content height is known by the time this runs (the rows are
    /// in the model and the tree's box is sized from them), so one try is enough; a second covers the first frame.
    fn apply_goal(&mut self, cx: &mut Context<Self>) {
        let Some(goal) = self.goal else { return };
        let view_h = f32::from(self.scroll.bounds().size.height);
        if view_h <= 1. {
            return; // the scroll area has not been measured yet: keep the goal
        }
        let cur = -f32::from(self.scroll.offset().y);
        let top = self.tree_top.get() + row_top(goal.row, self.row_h, &self.taller);
        let want = scroll_goal(cur, view_h, top, row_height(goal.row, self.row_h, &self.taller), goal.centre);
        if (want - cur).abs() > 0.5 {
            self.scroll.set_offset(point(self.scroll.offset().x, px(-want)));
        }
        self.goal = (goal.tries > 1).then_some(Goal { tries: goal.tries - 1, ..goal });
        if self.goal.is_some() {
            cx.notify();
        }
    }

    fn row_icon(root: Option<RootKind>, expanded: bool) -> L {
        match root {
            Some(RootKind::Profile) => L::House,
            Some(RootKind::Removable) => L::Usb,
            Some(RootKind::Network) => L::Network,
            Some(RootKind::Optical) => L::Disc3,
            Some(RootKind::Fixed | RootKind::External) => L::HardDrive,
            None if expanded => L::FolderOpen,
            None => L::Folder,
        }
    }

    /// Windows' plain folder, when the rows show it ([`windows_folder`]). It is one picture for all of them, made once from a stand-in:
    /// Windows is not asked about each folder. Asked for before a branch is opened too, or the first one opened showed the
    /// outlines for a moment.
    fn plain_folder(&self, cx: &mut Context<Self>) -> Option<std::sync::Arc<gpui::RenderImage>> {
        let replaced = crate::themes::folder_icon_file(false).is_some()
            || matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop);
        if !windows_folder(windows_icons(cx), replaced) {
            return None;
        }
        let px = crate::workspace::sidebar_icon_px(cx.global::<crate::settings::Settings>()) as u32;
        // (at least 32 px, as the list's rows ask: Windows' 16 px drawing fills all 16, the others leave a margin, and the tree's folders
        // came out wider than the same ones in the list and the pinned folders above)
        let px = crate::image_cache::ICON_PX.max(crate::image_cache::ui_px(px));
        let folder = rf_win::thumbs::stand_in(true, "");
        self.images.update(cx, |c, cx| c.shell_icon(&folder.to_string_lossy(), px, cx))
    }

    fn render_row(&self, ix: usize, row: Row, frame: &Frame, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Frame { mark, focused, now, aside, .. } = *frame;
        let mut info = self.model.info(&row, now);
        let is_open = info.selected;
        // (one selected row in the whole sidebar: see `shown_elsewhere`)
        info.selected &= !self.shown_elsewhere;
        let id = row.id;
        // Moved sideways, a row keeps its box (its fill, its accent pill and its glass lens stay where they are): what is IN it starts
        // further left, and past the row's own left edge it is cut off (`lead` below zero).
        let lead = 8. + indent_of(row.depth) - aside;
        let pad = lead.max(0.);
        let cut = lead.min(0.);
        let deep = row.depth > TOOLTIP_PAST_LEVEL;
        if row.kind == RowKind::Error {
            let text = if info.not_found { t!("Klasör bulunamadı").to_string() } else { format!("{}: {}", t!("Açılamadı"), info.error.unwrap_or_default()) };
            return rf_ui::a11y::button(h_flex().id(("tree-err", id as usize)), text.clone())
                .h(px(self.row_h))
                .w_full()
                .pl(px((lead + 16. + 4.).max(0.)))
                .pr_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .text_color(p.text_tertiary)
                .hover(|s| s.bg(p.hover))
                .child(Icon::new(L::TriangleAlert).size(icon::XS))
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.retry(id, cx)))
                .into_any_element();
        }
        let selected = info.selected;
        let lens = self.lens.filter(|_| selected);
        // the open folder's branch is closed (or it is not listed): the closest open folder above it carries a quieter mark
        let covers = !selected && mark == Some((ix, false));
        let cursor = info.cursor && focused;
        let (expanded, can_expand, root, hidden, slow) = (info.expanded, info.can_expand, info.root, info.hidden, info.slow);
        let freedesktop = frame.freedesktop;
        let req_px = crate::image_cache::ICON_PX;
        let (dir, name) = (info.path.parent().unwrap_or_else(|| std::path::Path::new("")), info.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let e = rf_core::Entry::new(&name, rf_core::EntryKind::Dir, 0, 0, 0, 0x10 | 0x1);
        // The theme's picture comes first, before a pack and a folder's own icon, as it does in the file list.
        let theme_file = theme_picture(frame.folder_icon.clone(), root);
        let themed = theme_file.is_some();
        // Pack lookup (including `desktop.ini`) runs on a worker. The shell call stays the native path when no pack is active.
        let folder_picture = if let Some(file) = theme_file {
            let px = crate::image_cache::ui_px(frame.icon_px as u32);
            self.images.update(cx, |c, cx| c.theme_icon(file, px, cx))
        } else if freedesktop {
            let mut names: Vec<&'static str> = match root {
                Some(kind) => root_icon_names(kind).to_vec(),
                None => crate::icon_theme::special_folder_names(info.path).to_vec(),
            };
            if root.is_none() {
                names.extend_from_slice(crate::icon_theme::FOLDER_NAMES);
            }
            match self.images.update(cx, |c, cx| c.themed_or_native_picture(dir, &e, &names, req_px, false, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else if (info.own_icon || crate::image_cache::folder_icon_given(info.path)) && root.is_none() {
            // (only a folder whose desktop.ini names a picture: issue 225; one given its first icon since it was listed: issue 349)
            self.images.update(cx, |c, cx| if c.folder_names_icon(info.path, cx) { c.icon(dir, &e, cx) } else { None })
        } else {
            None
        };
        let tag_dot = info.path.parent().and_then(|_| crate::tags::first_color(info.path, cx));
        let windows_icons = frame.windows_icons;
        let icon_px = frame.icon_px;
        let plain_folder = (folder_picture.is_none() && root.is_none()).then(|| frame.plain_folder.clone()).flatten();
        // (a hidden folder's is as faint as its outline would be)
        let faint = hidden && (themed || plain_folder.is_some());
        let root_drive_icon = (windows_icons
            && matches!(root, Some(RootKind::Fixed | RootKind::Removable | RootKind::Network | RootKind::Optical)))
        .then(|| {
            self.images.update(cx, |images, cx| {
                images.shell_icon_ui(&info.path.to_string_lossy(), icon_px as u32, cx)
            })
        })
        .flatten();
        let windows_home = windows_icons && root == Some(RootKind::Profile);
        let icon_color = match root {
            Some(RootKind::Profile) => p.accent,
            Some(_) => p.text_secondary,
            None => theme::kind_color(crate::icons::Category::Folder, p.dark),
        };
        let icon_color = if hidden { icon_color.opacity(0.55) } else { icon_color };
        let chevron: AnyElement = if slow {
            // the first listing is taking long: a quiet pulse where the chevron goes
            div()
                .child(Icon::new(L::LoaderCircle).size(icon::XS).text_color(p.text_tertiary))
                .with_animation(("tree-wait", id as usize), Animation::new(Duration::from_millis(WAIT_PULSE_MS)), |el, t| {
                    let t = (t * 3.).fract();
                    el.opacity(0.35 + 0.65 * (1. - (2. * t - 1.).abs()))
                })
                .into_any_element()
        } else if can_expand {
            Icon::new(if expanded { L::ChevronDown } else { L::ChevronRight }).size(icon::XS).text_color(p.text_tertiary).into_any_element()
        } else {
            div().into_any_element()
        };
        let drop_dir = info.path.to_path_buf();
        let (drop_bg, drop_border) = (p.selection, p.accent);
        let full_name = deep.then(|| SharedString::from(crate::rtl::display_text(&info.label)));
        // a USB stick's or a disc's root: "Güvenle çıkar" at the row's end, as in Explorer's navigation pane
        let eject_letter = (frame.eject_button && matches!(root, Some(RootKind::Fixed | RootKind::Removable | RootKind::Optical | RootKind::External)))
            .then(|| crate::places::eject_letter(&self.places.read(cx).drives, &info.path))
            .flatten();
        let eject_hover = p.pressed;
        let row_h = row_height(ix, self.row_h, &self.taller);
        let space = root.and_then(|_| self.drive_at(info.path, cx)).and_then(|d| DriveSpace::of(cx.global::<crate::settings::Settings>()).lines(d, p));
        h_flex()
            .id(("tree-row", id as usize))
            // (a folder the screen reader reads by its name, its level and whether its branch is open)
            .role(Role::TreeItem)
            .aria_label(info.label.to_string())
            .aria_level(usize::from(row.depth) + 1)
            .aria_selected(selected)
            .when(can_expand, |d| d.aria_expanded(expanded))
            .h(px(row_h))
            .w_full()
            .pl(px(pad))
            .pr_2()
            .gap_1()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .relative()
            .when(cut < 0., |d| d.overflow_hidden())
            .when(selected && lens.is_none(), |d| d.bg(p.selection).child(theme::selection_pill(p)))
            .when_some(lens, |d, (key, hwnd)| {
                // (while the row moves with a scroll the scene paints the pill itself: the engine's lens would trail the row)
                let moving = crate::glass::lens_phase(hwnd, crate::glass::SLOT_SIDEBAR) != crate::glass::LensPhase::Rest;
                d.when(moving, |d| d.child(crate::glass::lens_stand_in(p.dark, row_h))).child(crate::glass::lens_probe(crate::glass::SLOT_SIDEBAR, key))
            })
            .when(covers, |d| d.bg(p.hover))
            .when(cursor && !selected, |d| d.bg(p.pressed))
            .when(!selected && !covers && !cursor, |d| d.hover(|s| s.bg(p.hover)))
            .when_some(full_name, |d, name| d.tooltip(move |_, cx| rf_ui::tooltip::text(&name, cx)))
            .child(
                div()
                    .id(("tree-chev", id as usize))
                    .when(can_expand, {
                        let label = info.label.to_string();
                        move |d| rf_ui::a11y::toggle_button(d, label, expanded)
                    })
                    .w(px(16.))
                    .h(px(row_h))
                    .flex_shrink_0()
                    .when(cut < 0., |d| d.ml(px(cut)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .when(can_expand, |d| d.hover(|s| s.bg(p.pressed)))
                    .child(chevron)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        // opening a branch is not navigating
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.toggle(id, cx);
                    })),
            )
            .child(
                div()
                    .relative()
                    .size(px(icon_px))
                    .flex_shrink_0()
                    .child(match folder_picture.or(plain_folder).or(root_drive_icon) {
                        // an animated pack icon plays only with an element id (scoped to this row's id)
                        Some(picture) if picture.frame_count() > 1 => img(picture).size(px(icon_px)).id("anim-icon").into_any_element(),
                        Some(picture) => img(picture).size(px(icon_px)).when(faint, |d| d.opacity(0.55)).into_any_element(),
                        None if windows_home => crate::icons::windows_home_icon(px(icon_px)),
                        None => Icon::new(Self::row_icon(root, expanded))
                            .size(px(icon_px))
                            .text_color(icon_color)
                            .into_any_element(),
                    })
                    .when_some(tag_dot, |d, c| d.child(crate::tags::corner_dot(c, p.card_bg))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(hidden, |d| d.opacity(0.7))
                    .map(|d| crate::rtl::cut_name(d, crate::rtl::display_text(&info.label)))
                    .children(space),
            )
            .when_some(eject_letter, |d, letter| {
                d.child(
                    rf_ui::a11y::button(div().id(("tree-eject", id as usize)), crate::i18n::t("Güvenle çıkar"))
                        .flex_shrink_0()
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(move |s| s.bg(eject_hover))
                        .tooltip(|_, cx| rf_ui::tooltip::label(crate::i18n::t("Güvenle çıkar"), cx))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            cx.emit(TreeEvent::Eject(letter));
                        }))
                        .child(Icon::new(L::Eject).size(icon::SM).text_color(p.text_tertiary)),
                )
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                // a double click opens or closes the folder, as in File Explorer's tree (issue 788); the first click went there
                if ev.click_count() == 2 && can_expand {
                    this.toggle(id, cx);
                    return;
                }
                this.click_row(id, ev, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    this.model.set_cursor(id);
                    if let Some(path) = this.model.path_of(id).map(Path::to_path_buf) {
                        cx.emit(TreeEvent::Menu(path));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    if let Some(path) = this.model.path_of(id).map(Path::to_path_buf) {
                        cx.emit(TreeEvent::OpenTab(path, ev.modifiers.shift));
                    }
                }),
            )
            // files and folders dropped here go into this folder, exactly as on any other sidebar row
            .drag_over::<ExternalPaths>({
                let cue_dir = drop_dir.clone();
                let slot = crate::spring_load::Slot::Tree(cx.entity().entity_id(), id as usize);
                move |s, _, _, cx| s.bg(crate::spring_load::cue(slot, &cue_dir, drop_bg, drop_border, cx)).border_1().border_color(drop_border)
            })
            .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(drop_dir.clone()))
            // files held over a folder of the tree open it, as a click on it does
            .on_drag_move::<ExternalPaths>({
                let (tree, dir) = (cx.entity().downgrade(), drop_dir.clone());
                let slot = crate::spring_load::Slot::Tree(cx.entity().entity_id(), id as usize);
                move |ev, window, cx| {
                    let open = {
                        let (tree, dir) = (tree.clone(), dir.clone());
                        move |_: &mut Window, cx: &mut App| {
                            let _ = tree.update(cx, |_, cx| cx.emit(TreeEvent::Navigate(dir.clone())));
                        }
                    };
                    let inside = ev.bounds.contains(&ev.event.position) && !is_open;
                    crate::spring_load::hover(slot, &dir, ev, inside, window, cx, &open);
                }
            })
            .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, drop_dir.clone(), cx))
            .into_any_element()
    }
}

impl Render for SidebarTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        self.plain_folder(cx);
        self.row_h = tree_row_h(cx.global::<crate::settings::Settings>());
        self.refresh_taller(f32::from(window.rem_size()), cx);
        let now = self.now();
        // the row that was clicked stays under the pointer when branches above it have closed, as far as the sidebar can scroll
        if let Some((id, was)) = self.hold.take()
            && let Some(row) = self.model.row_index(id)
        {
            let at = self.scroll.offset();
            let y = f32::from(at.y) + was - row_top(row, self.row_h, &self.taller);
            self.scroll.set_offset(point(at.x, px(y.min(0.))));
        }
        if let Some(row) = self.model.take_scroll_target() {
            // The sidebar is not scrolled under the pointer: following a click on a drive or a tag by scrolling took the row just clicked
            // away. Only an explicit request to reveal a pin does it (issue 7670).
            let reveal_pin = self.pin.is_none() && cx.global::<crate::settings::Settings>().sidebar_tree_follow_pins
                && self.places.read(cx).pinned.iter().any(|pin| self.model.is_marked(&pin.path));
            if reveal_pin || self.show_open || !self.scroll.bounds().contains(&window.mouse_position()) {
                self.goal = Some(Goal { row, centre: true, tries: 2 });
            }
        }
        if !self.model.following() {
            self.show_open = false;
        }
        // Home has just opened: keep the sidebar still under the pointer (issue 3186).
        if std::mem::take(&mut self.to_top) && !self.scroll.bounds().contains(&window.mouse_position()) {
            self.scroll.set_offset(point(self.scroll.offset().x, px(0.)));
            self.goal = None;
        }
        self.apply_goal(cx);
        let n = self.model.rows().len();
        // Only the rows on the screen are built. The tree is a box as tall as all its rows, inside the sidebar's scroll area;
        // where the scroll area is now tells which rows are in view.
        let view_h = f32::from(self.scroll.bounds().size.height);
        let into_tree = -f32::from(self.scroll.offset().y) - self.tree_top.get();
        // (the taller rows put a row at most `more` further down than equal rows would: a view that starts that much earlier has them all)
        let more: f32 = self.taller.iter().map(|(_, h)| h).sum();
        let (first, last) = visible_range(n, into_tree - more, if view_h > 1. { view_h + more } else { view_h }, self.row_h, OVERSCAN, FIRST_FRAME_ROWS);
        // (a pinned folder's own row is the sidebar's, not one of these)
        let first = if self.pin.is_some() { first.max(1).min(last) } else { first };
        let in_view = self.model.marked_row().is_none_or(|(row, _)| (first..last).contains(&row));
        if in_view != self.selected_in_view {
            // (the window decides who has the lens when it builds the sidebar: it is asked again)
            self.selected_in_view = in_view;
            cx.notify();
        }
        let (mark, focused) = (self.model.marked_row().filter(|_| !self.shown_elsewhere), self.focus.is_focused(window));
        let aside = self.sideways(mark, focused, window);
        let frame = Frame {
            mark,
            focused,
            now,
            aside,
            folder_icon: crate::themes::folder_icon_file(false),
            freedesktop: matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop),
            windows_icons: windows_icons(cx),
            icon_px: crate::workspace::sidebar_icon_px(cx.global::<crate::settings::Settings>()),
            plain_folder: self.plain_folder(cx),
            eject_button: cx.global::<crate::settings::Settings>().sidebar_eject_button,
        };
        let rows: Vec<AnyElement> = (first..last)
            .map(|ix| {
                let row = self.model.rows()[ix];
                self.render_row(ix, row, &frame, &p, cx)
            })
            .collect();
        let me = cx.entity();
        let scroll = self.scroll.clone();
        let top = self.tree_top.clone();
        let wide = self.tree_w.clone();
        let probe = canvas(
            move |b, window, cx| {
                let y = f32::from(b.origin.y - scroll.bounds().origin.y - scroll.offset().y);
                let w = f32::from(b.size.width);
                if (top.get() - y).abs() > 0.5 || (wide.get() - w).abs() > 0.5 {
                    top.set(y);
                    wide.set(w);
                    // the rows were chosen with the old place: draw again
                    me.update(cx, |_, cx| cx.notify());
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(1.));
        div()
            .id("folder-tree")
            .role(Role::Tree)
            .aria_label(t!("Klasörler"))
            .relative()
            .w_full()
            .h(px(row_top(n, self.row_h, &self.taller)))
            .track_focus(&self.focus)
            .key_context(crate::actions::TREE_CTX)
            // (Tab: the keyboard goes to the file list. As an action, see `actions::TREE_CTX`.)
            .on_action(cx.listener(|_, _: &crate::actions::LeaveTree, _, cx| {
                cx.stop_propagation();
                cx.emit(TreeEvent::Leave);
            }))
            // (the Rename command from the palette or a rebound key: the tree is the focus, so it is the tree's folder)
            .on_action(cx.listener(|this, _: &crate::actions::RenameItem, _, cx| {
                cx.stop_propagation();
                this.rename_cursor(cx);
            }))
            // (the Delete commands from the palette or a rebound key: the tree is the focus, so it is the tree's folder)
            .on_action(cx.listener(|this, _: &crate::actions::DeleteItems, _, cx| {
                cx.stop_propagation();
                this.delete_cursor(false, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::actions::DeletePermanently, _, cx| {
                cx.stop_propagation();
                this.delete_cursor(true, cx);
            }))
            // (the Paste command and its keys: the tree is the focus, so it is the tree folder that gets the paste)
            .on_action(cx.listener(|this, _: &crate::actions::PasteItems, _, cx| {
                cx.stop_propagation();
                this.paste_cursor(cx);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.on_key(ev, cx)))
            // (a sideways turn only: the turn up and down is the sidebar's)
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                let dx = match ev.delta {
                    ScrollDelta::Pixels(d) => f32::from(d.x),
                    // (a line of the wheel is one level: a notch, three lines here, moved the tree 144 px at 48 a line, most of its way)
                    ScrollDelta::Lines(l) => l.x * INDENT,
                    // (a wheel set to one screen at a time: a page is one notch, three levels)
                };
                // (taken here, or the sidebar would scroll up or down by it as well: seen in a test copy)
                if dx.abs() > 0.01 && this.slide_by(crate::rtl::scrolled_along(dx, ev.modifiers.shift, gpui::layout_rtl()), cx) {
                    cx.stop_propagation();
                }
            }))
            .child(probe)
            .child(v_flex().absolute().top(px(row_top(first, self.row_h, &self.taller))).left_0().w_full().children(rows))
    }
}

// ---- the window's side ---------------------------------------------------------------------------

/// Keep the pin selected if the tree cannot show this location (for example a UNC share, issue 7670).
pub(super) fn follow_pin<'a>(s: &crate::settings::Settings, path: &Path, mut roots: impl Iterator<Item = &'a Path>) -> bool {
    if !s.sidebar_tree_follow || !s.sidebar_tree_follow_pins || rf_core::hyperdrive::is_cloud(path) {
        return false;
    }
    let key = norm(path);
    roots.any(|root| is_under(&norm(root), &key))
}

impl KeptTrees {
    fn each(&mut self, mut f: impl FnMut(&mut OpenState)) {
        f(&mut self.folders.open);
        self.pins.values_mut().for_each(|t| f(&mut t.open));
    }
}

impl TabTree {
    /// See `NavTree::collapse_under`: a tab that is not in front must not open these folders again when it comes back.
    pub(super) fn release_paths(&mut self, paths: &[PathBuf]) {
        if let TabTree::Kept(k) = self {
            k.each(|open| open.close_under(paths));
        }
    }

    /// See `NavTree::collapse_drive`.
    pub(super) fn release_drive(&mut self, letter: char) {
        if let TabTree::Kept(k) = self {
            k.each(|open| open.close_drive(letter));
        }
    }
}

impl Workspace {
    /// Makes the tree when the setting is on (and drops it when it goes off). Called once per frame before the sidebar is built.
    pub(super) fn ensure_side_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_trees(window, cx);
        self.swap_tab_trees(cx);
    }

    /// Gives the tab that has come to the front its own trees, and keeps those of the tab that was there (discussion 8743). Looked at
    /// once per frame, as tabs come to the front in many ways (a click, a key, closing another one, a restored session).
    fn swap_tab_trees(&mut self, cx: &mut Context<Self>) {
        let on = cx.global::<crate::settings::Settings>().sidebar_tree_per_tab && (self.side_tree.view.is_some() || !self.side_tree.pins.is_empty());
        if on != std::mem::replace(&mut self.side_tree.per_tab, on) {
            // switched on, the tree that is there is the front tab's; switched off, it stays for all of them
            self.side_tree.scroll_back = None;
            for (ix, tab) in self.tabs.iter_mut().enumerate() {
                tab.tree = if on && ix == self.active { TabTree::Shown } else { TabTree::New };
            }
            return;
        }
        if !on {
            return;
        }
        if matches!(self.tabs[self.active].tree, TabTree::Shown) {
            if self.sidebar_rail {
                self.side_tree.scroll_back = None;
            }
            self.side_tree.scroll_on(cx);
            return;
        }
        // (none when the tab that was in front has been closed)
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t.tree, TabTree::Shown)) {
            self.tabs[ix].tree = TabTree::Kept(Box::new(self.side_tree.keep(self.sidebar_rail, cx)));
        }
        let (kept, new) = match std::mem::replace(&mut self.tabs[self.active].tree, TabTree::Shown) {
            TabTree::Kept(k) => (*k, false),
            TabTree::New | TabTree::Shown => (KeptTrees::default(), true),
        };
        self.side_tree.bring_back(kept, self.sidebar_rail, cx);
        let here = self.active_tab().read(cx).location().path().map(norm);
        if new && here.is_some() && self.side_tree.opened == here {
            self.side_tree.opened = None;
            for tree in self.side_tree.views() {
                tree.update(cx, |t, _| t.show_open = true);
            }
        }
    }

    fn ensure_trees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_pin_trees(window, cx);
        let on = cx.global::<crate::settings::Settings>().sidebar_tree;
        if !on {
            if self.side_tree.view.is_some() {
                self.side_tree.view = None;
                self.side_tree.sub = None;
            }
            return;
        }
        let in_dialog = self.picker.is_some();
        if let Some(view) = self.side_tree.view.clone() {
            // (a window becomes a dialog after it was made)
            if view.read(cx).in_dialog != in_dialog {
                view.update(cx, |t, _| t.in_dialog = in_dialog);
            }
            return;
        }
        let (places, scroll) = (self.places.clone(), self.side_tree.scroll.clone());
        let images = self.images.clone();
        let view = cx.new(|cx| SidebarTree::new(places, images, scroll, None, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &TreeEvent, window, cx| {
            this.tree_clicked(Held::Folders, ev);
            this.on_tree_event(ev, window, cx)
        });
        self.side_tree.view = Some(view);
        self.side_tree.sub = Some(sub);
    }

    /// Makes a tree for each pinned folder that has none yet and drops those of folders no longer pinned (`sidebar_pins_tree`).
    /// A tree lists nothing before it is opened.
    fn ensure_pin_trees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.global::<crate::settings::Settings>().sidebar_pins_tree {
            self.side_tree.pins.clear();
            self.side_tree.pins_seen.clear();
            return;
        }
        let in_dialog = self.picker.is_some();
        for (view, _) in self.side_tree.pins.values() {
            if view.read(cx).in_dialog != in_dialog {
                view.update(cx, |t, _| t.in_dialog = in_dialog);
            }
        }
        // (a cloud account's folder and a server's address are no folders the tree can list)
        let unchanged = {
            let pinned = &self.places.read(cx).pinned;
            let mut at = pinned.iter().map(|f| &f.path).filter(|p| !rf_core::hyperdrive::is_cloud(p) && !p.starts_with("smb:"));
            self.side_tree.pins_seen.iter().all(|seen| at.next() == Some(seen)) && at.next().is_none()
        };
        if unchanged {
            return;
        }
        let pins: Vec<PathBuf> =
            self.places.read(cx).pinned.iter().map(|f| f.path.clone()).filter(|p| !rf_core::hyperdrive::is_cloud(p) && !p.starts_with("smb:")).collect();
        self.side_tree.pins_seen = pins.clone();
        let want: HashMap<String, PathBuf> = pins.into_iter().map(|p| (norm(&p), p)).collect();
        self.side_tree.pins.retain(|k, _| want.contains_key(k));
        for (key, path) in want {
            if self.side_tree.pins.contains_key(&key) {
                continue;
            }
            let (places, images, scroll) = (self.places.clone(), self.images.clone(), self.side_tree.scroll.clone());
            let view = cx.new(|cx| SidebarTree::new(places, images, scroll, Some(path), cx));
            let held = Held::Pin(key.clone());
            let sub = cx.subscribe_in(&view, window, move |this, _, ev: &TreeEvent, window, cx| {
                this.tree_clicked(held.clone(), ev);
                this.on_tree_event(ev, window, cx)
            });
            self.side_tree.pins.insert(key, (view, sub));
        }
    }

    fn tree_clicked(&mut self, held: Held, ev: &TreeEvent) {
        if let TreeEvent::OpenTab(path, _) | TreeEvent::OpenBeside(path) = ev {
            self.side_tree.opened = Some(norm(path));
        }
        if let TreeEvent::Navigate(path) = ev {
            self.side_tree.held = Some(held);
            self.side_tree.clicked = Some(norm(path));
        }
    }

    /// Tells the pinned folders' trees the open folder before their rows are built. `rows`: the pins that are on screen. Whether the
    /// open folder is shown in one of them, so that the Folders section neither marks it nor opens its own branch to it.
    pub(super) fn sync_pin_trees(&mut self, rows: &[PathBuf], cur: &Location, cx: &mut Context<Self>) -> bool {
        let path = match cur {
            Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) => Some(p.clone()),
            _ => None,
        };
        let keys: Vec<String> = rows.iter().map(|p| norm(p)).filter(|k| self.side_tree.pins.contains_key(k)).collect();
        let folders = self.shows_tree(false) && !self.tree_folded(cx);
        let held = self.side_tree.held.take().filter(|h| folders || *h != Held::Folders);
        if let Some(cur) = path.as_deref().map(norm) {
            self.side_tree.held = holder_of(held.as_ref(), self.side_tree.clicked.as_deref(), &keys, &cur);
            if self.side_tree.clicked.as_ref().is_some_and(|c| *c != cur) {
                self.side_tree.clicked = None;
            }
        }
        let follow = cx.global::<crate::settings::Settings>().sidebar_tree_follow;
        let scroll = self.side_tree.scroll_handle().clone();
        let mut shown = false;
        for key in keys {
            let view = self.side_tree.pins[&key].0.clone();
            let mine = self.side_tree.held == Some(Held::Pin(key.clone())) && path.as_deref().is_some_and(|p| norm(p) != key);
            let lens = (mine && self.sidebar_lens && !self.sidebar_lens_claimed.get() && view.read(cx).has_selected_row()).then(|| {
                self.sidebar_lens_claimed.set(true);
                (crate::glass::key_of(cur), self.glass_hwnd)
            });
            view.update(cx, |t, cx| {
                t.scroll = scroll.clone();
                t.sync(path.as_deref(), false, !mine, lens, cx)
            });
            shown |= mine && (follow || view.read(cx).model.marked_row().is_some_and(|(_, own)| own));
        }
        shown
    }

    /// The arrow of a pinned folder's row, and the rows under it while it is open.
    pub(super) fn pin_tree(&self, path: &Path, row_h: f32, p: &Palette, cx: &mut Context<Self>) -> Option<(AnyElement, Option<AnyElement>)> {
        let key = norm(path);
        let view = self.side_tree.pins.get(&key)?.0.clone();
        let (open, can_open, slow) = view.read(cx).pin_state();
        if can_open && !open {
            view.update(cx, |t, cx| t.plain_folder(cx));
        }
        let (pressed, tip) = (p.pressed, SharedString::from(key));
        let arrow = div()
            .id(SharedString::from(format!("sb-pin-arrow-{tip}")))
            .absolute()
            .left(px(8.))
            .top_0()
            .w(px(16.))
            .h(px(row_h))
            .flex()
            .items_center()
            .justify_center()
            .when(can_open, |d| {
                let view = view.clone();
                // (the press is the arrow's alone: it neither goes to the folder nor starts a drag of the pin; the wheel still scrolls
                // the sidebar, issue 7480)
                rf_ui::a11y::toggle_button(d, tip.clone(), open)
                    .block_mouse_except_scroll()
                    .rounded(theme::RADIUS_SM)
                    .hover(move |s| s.bg(pressed))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.update(cx, |t, cx| t.toggle_pin(cx));
                        cx.notify();
                    }))
                    .child(Icon::new(if slow { L::LoaderCircle } else if open { L::ChevronDown } else { L::ChevronRight }).size(icon::XS).text_color(p.text_tertiary))
            })
            .into_any_element();
        Some((arrow, open.then(|| view.into_any_element())))
    }

    /// Whether the sidebar that is being built shows the tree (the setting is on; not the rail, but the sidebar that comes out of it
    /// does: an Open / Save dialog starts on the rail and never showed its folder tree, issue 6294). The drives are
    /// the tree's roots then, and the separate "Sürücüler" section would show them a second time; the sidebar that comes out of the
    /// rail keeps that section all the same, so that no row is another one than the icon the pointer was on.
    pub(super) fn shows_tree(&self, rail: bool) -> bool {
        !rail && self.side_tree.view.is_some()
    }

    /// Whether the "Klasörler" section is folded shut with a click on its heading (`Settings::sidebar_folded`): the heading stays,
    /// the tree is not drawn.
    pub(super) fn tree_folded(&self, cx: &App) -> bool {
        cx.global::<crate::settings::Settings>().sidebar_section_folded("folders")
    }

    /// The folder tree's focus, when the tree is on screen (the setting is on, the sidebar is open and not the rail, the section is
    /// not folded): a stop of Tab.
    pub(super) fn tree_focus(&self, cx: &App) -> Option<FocusHandle> {
        (self.sidebar_open && self.shows_tree(self.sidebar_rail) && !self.tree_folded(cx)).then(|| self.side_tree.view.as_ref().map(|v| v.read(cx).focus.clone())).flatten()
    }

    /// The keyboard came to the tree with Tab: see `SidebarTree::keyboard_entered`.
    pub(super) fn tree_keyboard_entered(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.side_tree.view.clone() {
            t.update(cx, |t, cx| t.keyboard_entered(cx));
        }
    }

    /// The rail's peek goes in and takes the tree with it: a tree that had the keyboard gives it back to the file list, or Enter and
    /// Escape would reach nothing.
    pub(super) fn tree_leaves_with_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.side_tree.view.as_ref().is_some_and(|t| t.read(cx).focus.is_focused(window)) {
            cx.defer_in(window, |this, window, cx| this.focus_active(window, cx));
        }
    }

    pub(super) fn set_tree_peek(&mut self, peek: bool) {
        self.side_tree.in_peek = peek;
    }

    /// Whether the sidebar that is being built is the full one that comes out of the rail (not the rail, not a sidebar that is
    /// always open).
    pub(super) fn in_rail_peek(&self) -> bool {
        self.side_tree.in_peek
    }

    fn on_tree_event(&mut self, ev: &TreeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            // not `navigate`: that gives the focus to the file list, and the tree keeps it like Explorer's navigation pane does
            TreeEvent::Navigate(path) => {
                self.active_tab().clone().update(cx, |v, cx| v.open_place(Location::Path(path.clone()), cx));
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
            }
            TreeEvent::OpenTab(path, shift) => self.open_tab_as_set(Location::Path(path.clone()), *shift, window, cx),
            TreeEvent::OpenBeside(path) => self.open_place_beside(Location::Path(path.clone()), false, window, cx),
            TreeEvent::Menu(path) => self.sidebar_menu(path.clone(), None, window, cx),
            // from the keyboard: not the physical Shift key's classic menu, and next to the row, not at the mouse
            TreeEvent::KeyMenu(path, at) => self.sidebar_menu_at(path.clone(), None, false, *at, window, cx),
            TreeEvent::Leave => {
                // (Settings → "tab_focus_cycle": the round goes on from the tree to the left pane)
                if cx.global::<crate::settings::Settings>().tab_focus_cycle {
                    self.set_active_pane(false, cx);
                }
                self.focus_active(window, cx);
                self.active_tab().clone().update(cx, |v, cx| v.keyboard_entered(cx));
            }
            TreeEvent::Rename(path) => self.rename_place(path.clone(), window, cx),
            // the same delete the folder menu's Trash row runs, question and all
            TreeEvent::Delete(path, permanent) => {
                self.active_tab().clone().update(cx, |v, cx| v.delete_paths(vec![path.clone()], *permanent, window, cx));
            }
            // the same paste the folder menu Paste row runs, into the tree folder itself
            TreeEvent::Paste(path) => {
                self.active_tab().clone().update(cx, |v, cx| v.paste_to(path.clone(), window, cx));
            }
            TreeEvent::Eject(letter) => self.eject_drive(*letter, window, cx),
        }
    }

    /// Adds the "Klasörler" section to the sidebar column (when the setting is on, the sidebar is not the rail) and the sidebar's own
    /// menu on a right click in it (the sidebar's rows that have a menu of their own keep it).
    pub(super) fn append_tree(&mut self, col: Stateful<Div>, cur: &Location, shown_elsewhere: bool, rail: bool, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        if rail {
            return col;
        }
        // With the setting off the sidebar is exactly as it was: not even a handler is added.
        let Some(view) = self.side_tree.view.clone() else { return col };
        let col = col.on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _: &MouseDownEvent, window, cx| this.sidebar_own_menu(window, cx)),
        );
        let folded = self.tree_folded(cx);
        let heading = div().px_2().font_weight(FontWeight::SEMIBOLD).text_color(p.text_tertiary).child(t!("Klasörler"));
        // (in the sidebar that comes out of the rail every heading is as high as the rail's line, issue 5330)
        let heading = if self.in_rail_peek() {
            rail_peek_heading(heading, cx.global::<crate::settings::Settings>().sidebar_extra_compact)
        } else {
            heading.pt_3().pb_1().text_xs()
        };
        let heading = self.sidebar_fold(
            heading,
            t!("Klasörler"),
            "folders",
            folded,
            rail,
            p,
            cx,
        );
        // folded with a click on its heading, as the other sections (issues 351 and 1050), the tree is not drawn and does not follow
        // the open folder: opened again, it catches up at its first frame
        if folded {
            return col.child(heading);
        }
        let path = match cur {
            Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) => Some(p.clone()),
            _ => None,
        };
        // Over glass the selected row of the sidebar is a lens. No other row has it this frame (they were built first or are known
        // not to be selected): the tree's selected row takes it, and the window is told that the lens is in use.
        let lens = (self.sidebar_lens && !shown_elsewhere && !self.sidebar_lens_claimed.get() && view.read(cx).has_selected_row()).then(|| {
            self.sidebar_lens_claimed.set(true);
            (crate::glass::key_of(cur), self.glass_hwnd)
        });
        // (the rail's peek scrolls on its own handle, issue 3054: the tree measures itself against the list it is drawn in)
        let scroll = self.side_tree.scroll_handle().clone();
        view.update(cx, |t, cx| {
            t.scroll = scroll.clone();
            t.sync(path.as_deref(), matches!(cur, Location::Home), shown_elsewhere, lens, cx)
        });
        // (room for the sideways bar under the last row, so that the bar never covers a folder)
        let bar = view.read(cx).sideways_state().is_some();
        col.track_scroll(&scroll).child(
            v_flex()
                .when(bar, |d| d.pb(px(BAR_H)))
                .child(heading)
                .child(view),
        )
    }

    /// The sideways bar: a thin scrollbar at the sidebar's bottom edge, there only while a row is deep enough for the tree to
    /// stand moved sideways. The tree moves for the open folder by itself; the bar shows that it did and takes it back by hand:
    /// its thumb is dragged, a click on the track puts the thumb's middle there (issue 359: "I cannot use the horizontal
    /// scrollbar to scroll to the left ... and I don't know how to reset it"; until then only Shift and the wheel, or a
    /// touchpad, moved it). `right` keeps it clear of the sidebar's own scrollbar.
    pub(super) fn tree_sideways_bar(&self, right: f32, thumb: Hsla, thumb_hover: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        // (no tree on screen to move sideways while its section is folded)
        if self.tree_folded(cx) {
            return None;
        }
        let view = self.side_tree.view.clone()?;
        let (x, most, width) = view.read(cx).sideways_state()?;
        let (start, share) = bar_thumb(x, most, width);
        // (an offset of its own keeps its side right to left: the bar stands as the tree does, from the right)
        let start = if gpui::layout_rtl() { 1.0 - share - start } else { start };
        let (track, grab) = (self.side_tree.bar_track.clone(), self.side_tree.bar_grab.clone());
        let probe = canvas(
            {
                let track = track.clone();
                move |b, _, _| track.set((f32::from(b.origin.x), f32::from(b.size.width)))
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let thumb_el = div()
            .id("tree-sideways-thumb")
            .group("tree-sideways-thumb")
            .absolute()
            .top_0()
            .h_full()
            .left(relative(start))
            .w(relative(share))
            .flex()
            .items_center()
            // (the press is the thumb's alone: on the track under it, it would be a click that jumps)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_drag(TreeBarDrag, move |_, at: Point<Pixels>, _, cx| {
                grab.set(f32::from(at.x));
                cx.new(|_| ResizeGhost)
            })
            .child(div().w_full().h(px(4.)).rounded_full().bg(thumb).group_hover("tree-sideways-thumb", move |s| s.h(px(6.)).bg(thumb_hover)));
        Some(
            div()
                .id("tree-sideways-bar")
                .absolute()
                .left(px(6.))
                .right(px(right + 6.))
                .bottom_0()
                .h(px(BAR_H))
                // (the pointer on the bar is not on the row under it: that row lit up as hovered, seen in a test copy; the wheel still
                // scrolls the tree, issue 7480)
                .block_mouse_except_scroll()
                .child(probe)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let (left, wide) = track.get();
                        if wide > 1.0
                            && let Some(view) = this.side_tree.view.clone()
                        {
                            let at = f32::from(ev.position.x) - left - wide * share / 2.0;
                            view.update(cx, |t, cx| t.slide_bar_to(at, wide, cx));
                        }
                    }),
                )
                .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<TreeBarDrag>, _, cx| {
                    let (left, wide) = (f32::from(ev.bounds.origin.x), f32::from(ev.bounds.size.width));
                    let at = f32::from(ev.event.position.x) - left - this.side_tree.bar_grab.get();
                    if let Some(view) = this.side_tree.view.clone() {
                        view.update(cx, |t, cx| t.slide_bar_to(at, wide, cx));
                    }
                }))
                .child(thumb_el)
                .into_any_element(),
        )
    }

    /// Right click on the sidebar's own ground (only while the tree is on): the tree's two switches.
    fn sidebar_own_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let s = cx.global::<crate::settings::Settings>();
        let (on, follow) = (s.sidebar_tree, s.sidebar_tree_follow);
        let mut items = vec![Item::action(t!("Klasör ağacı"), MenuIcon::Lucide(L::FolderTree), move |_, cx| {
            crate::settings::update(cx, |s| s.sidebar_tree = !on)
        })
        .checked(on)];
        if on {
            items.push(Item::action(t!("Açık klasörü izle"), MenuIcon::Lucide(L::Crosshair), move |_, cx| {
                crate::settings::update(cx, |s| s.sidebar_tree_follow = !follow)
            })
            .checked(follow));
        }
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }
}

/// Whether the sidebar goes back to its top: Home has just come to the front (it was not the open place at the last frame) and the
/// tree follows the open folder. Home is no folder, so the follow step has no row to scroll to and the sidebar stayed wherever the
/// last folder had left it, out of sight of Home and the pins at the top (issue 3186). Pure.
fn scroll_to_top_for_home(was_home: bool, home: bool, follow: bool) -> bool {
    follow && home && !was_home
}

#[cfg(test)]
mod tests {
    // (not `super::*`: the window module's glob imports bring GPUI's own `test` attribute along)
    use super::{DriveKind, Duration, ListFailure, Msg, NavTree, PathBuf, RootKind, RootSpec, list_folders, read_changes, root_kind};
    use std::time::Instant;

    #[test]
    fn a_pin_yields_to_the_tree_only_when_following_and_reachable() {
        use std::path::Path;
        let mut s = crate::settings::Settings::default();
        let follows = |s: &crate::settings::Settings, p: &str| super::follow_pin(s, Path::new(p), [Path::new(r"C:\"), Path::new(r"Y:\")].into_iter());
        assert!(!follows(&s, r"C:\Users\Me\Documents"));
        s.sidebar_tree_follow_pins = true;
        assert!(follows(&s, r"C:\Users\Me\Documents"));
        assert!(follows(&s, r"Y:\Studio\Atlas\Design"));
        assert!(!follows(&s, r"\\host\share\Folder"));
        assert!(!follows(&s, r"D:\Missing"));
        s.sidebar_tree_follow = false;
        assert!(!follows(&s, r"Y:\Studio\Atlas\Design"));
    }

    /// Discussions 518 and 7601: the user profile root is omitted from the Folders tree when `sidebar_tree_hide_profile` is on,
    /// and toggling it invalidates the cached follow target so an open folder inside the profile re-attaches under its drive.
    #[test]
    fn folder_tree_omits_profile_root_when_hidden() {
        use super::{DirItem, profile_root, profile_root_changed};
        use std::path::Path;
        let home = Path::new(r"C:\Users\Alice");
        let shown = profile_root(Some(home), false).expect("profile root when shown");
        assert_eq!(shown.kind, RootKind::Profile);
        assert_eq!(shown.path, home);
        assert!(profile_root(Some(home), true).is_none(), "profile root must be omitted when hidden");
        assert!(profile_root(None, false).is_none());

        let with_profile = vec![(home.to_path_buf(), "Alice".into(), RootKind::Profile), (PathBuf::from(r"C:\"), "C:".into(), RootKind::Fixed)];
        let drives_only = vec![(PathBuf::from(r"C:\"), "C:".into(), RootKind::Fixed)];
        let two_drives = vec![(PathBuf::from(r"C:\"), "C:".into(), RootKind::Fixed), (PathBuf::from(r"D:\"), "D:".into(), RootKind::Fixed)];
        assert!(profile_root_changed(&with_profile, &drives_only), "hiding the profile root must re-follow");
        assert!(profile_root_changed(&drives_only, &with_profile), "showing the profile root again must re-follow");
        assert!(!profile_root_changed(&drives_only, &two_drives), "adding a drive must not force a re-follow");

        let dir = |name: &str| DirItem { name: name.into(), label: None, hidden: false, system: false, own_icon: false, leaf: false };
        let mut tree = NavTree::new();
        tree.set_roots(vec![shown, RootSpec { path: PathBuf::from(r"C:\"), label: "C:".into(), kind: RootKind::Fixed }], 0);
        let reqs = tree.follow(Some(Path::new(r"C:\Users\Alice\Desktop")), 1, true);
        for r in reqs {
            tree.apply_listing(&r, Ok(vec![dir("Desktop")]), 2);
        }
        assert!(tree.marked_row().is_some_and(|(_, own)| own), "marked on its own row under the profile root while shown");

        tree.set_roots(vec![RootSpec { path: PathBuf::from(r"C:\"), label: "C:".into(), kind: RootKind::Fixed }], 3);
        assert_eq!(tree.marked_row(), Some((0, false)), "dropping the profile root leaves only the collapsed drive marked until re-follow");
        let mut reqs = tree.follow(Some(Path::new(r"C:\Users\Alice\Desktop")), 4, true);
        while !reqs.is_empty() {
            let mut next = Vec::new();
            for r in reqs {
                let kids = match r.path.to_string_lossy().as_ref() {
                    r"C:\" => vec![dir("Users")],
                    r"C:\Users" => vec![dir("Alice")],
                    r"C:\Users\Alice" => vec![dir("Desktop")],
                    _ => Vec::new(),
                };
                next.extend(tree.apply_listing(&r, Ok(kids), 5));
            }
            reqs = next;
        }
        assert!(tree.marked_row().is_some_and(|(_, own)| own), "re-following locates the folder under C:\\ once the profile root is hidden");
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-tree-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Issue 3765: Delete in the tree takes the folder the keyboard is on, and a drive's root is never taken.
    #[test]
    fn tree_delete_takes_a_folder_and_never_a_drive_root() {
        use super::delete_target;
        use std::path::Path;
        assert_eq!(delete_target(Path::new(r"D:\joker")), Some(PathBuf::from(r"D:\joker")));
        assert_eq!(delete_target(Path::new(r"D:\")), None);
        assert_eq!(delete_target(Path::new(r"\\server\share\folder")), Some(PathBuf::from(r"\\server\share\folder")));
    }

    /// A theme with a picture for folders gives it to the tree's folders; a drive or the profile never takes it, and without one
    /// no row changes.
    #[test]
    fn tree_folders_take_the_theme_s_picture_and_roots_do_not() {
        use super::theme_picture;
        let file = PathBuf::from(r"themes\Demo\icons\folder.svg");
        assert_eq!(theme_picture(Some(file.clone()), None), Some(file.clone()));
        for root in [RootKind::Profile, RootKind::Fixed, RootKind::Removable, RootKind::Network, RootKind::Optical, RootKind::External] {
            assert_eq!(theme_picture(Some(file.clone()), Some(root)), None, "a root keeps its own icon");
        }
        assert_eq!(theme_picture(None, None), None);
    }

    #[test]
    fn tree_folders_take_windows_picture_only_when_switched_on() {
        use super::windows_folder;
        assert!(windows_folder(true, false));
        assert!(!windows_folder(false, false), "switched off: the outline stays");
        assert!(!windows_folder(true, true), "a theme or an icon pack comes first");
    }

    /// A folder that is in several trees is shown in one: the one it was clicked in, else the pinned folder closest to it.
    #[test]
    fn the_open_folder_is_shown_in_one_tree() {
        use super::{Held, holder_of};
        let (cloud, docs) = (r"c:\u\onedrive", r"c:\u\onedrive\documents");
        let pins = [cloud.to_string(), docs.to_string()];
        let pin = |k: &str| Some(Held::Pin(k.to_string()));
        let job = r"c:\u\onedrive\documents\job";
        assert_eq!(holder_of(None, None, &pins, job), pin(docs), "come to from the file list: the closest pin");
        assert_eq!(holder_of(pin(cloud).as_ref(), Some(job), &pins, job), pin(cloud), "clicked under OneDrive: it stays there");
        assert_eq!(holder_of(pin(cloud).as_ref(), Some(docs), &pins, docs), pin(cloud), "Documents clicked under OneDrive too");
        assert_eq!(holder_of(pin(cloud).as_ref(), None, &pins, docs), pin(docs), "the Documents pin itself was clicked");
        assert_eq!(holder_of(Some(&Held::Folders), Some(job), &pins, job), Some(Held::Folders), "clicked in the Folders section");
        assert_eq!(holder_of(pin(docs).as_ref(), None, &pins, r"d:\other"), None, "in no pinned folder");
        assert_eq!(holder_of(None, None, &pins, r"c:\u\onedrive2\x"), None, "a name that only starts the same");
    }

    /// Issue 3186: a tab that opens on Home scrolls the sidebar back to its top once, not at every frame, and only while the tree follows.
    #[test]
    fn the_sidebar_goes_back_to_its_top_when_home_opens() {
        use super::scroll_to_top_for_home;
        assert!(scroll_to_top_for_home(false, true, true), "a folder was open, now Home");
        assert!(!scroll_to_top_for_home(true, true, true), "Home stays open: the user's scrolling is left alone");
        assert!(!scroll_to_top_for_home(false, false, true), "another folder or place: the follow step decides");
        assert!(!scroll_to_top_for_home(false, true, false), "with the follow setting off the sidebar is never moved");
    }

    /// Discussion 8743: a tab's place in the sidebar is out of reach while its folders are still being listed.
    #[test]
    fn a_short_sidebar_scrolls_only_as_far_as_it_goes() {
        use super::scroll_within;
        assert_eq!(scroll_within(-400., 1000.), -400.);
        assert_eq!(scroll_within(-400., 150.), -150., "the folders are not listed yet");
        assert_eq!(scroll_within(-400., 0.), 0., "everything fits");
        assert_eq!(scroll_within(20., 1000.), 0.);
    }

    /// A folder's children stand to the right of it at every depth a tree is opened to, by the same step.
    /// Issue 2954: a drive with its bar or numbers is taller than a folder, and every row starts where the one above it ends.
    #[test]
    fn a_taller_drive_moves_the_rows_under_it_down() {
        let taller = [(1, 7.), (4, 28.)];
        let mut top = 0.;
        for row in 0..8 {
            assert_eq!(super::row_top(row, 30., &taller), top, "row {row}");
            top += super::row_height(row, 30., &taller);
        }
        assert_eq!(top, 8. * 30. + 35.);
        assert_eq!(super::row_top(8, 30., &[]), 240.);
    }

    #[test]
    fn each_sidebar_density_has_its_own_tree_row_height() {
        let h = |medium, compact, extra| {
            super::tree_row_h(&crate::settings::Settings { sidebar_medium: medium, sidebar_compact: compact, sidebar_extra_compact: extra, ..Default::default() })
        };
        assert_eq!([h(false, false, false), h(true, false, false), h(false, true, false), h(false, false, true)], [30., 28., 26., 22.]);
        assert_eq!(h(true, true, false), 26., "compact wins over medium, as in the rest of the sidebar");
    }

    #[test]
    fn every_level_is_indented_more_than_its_parent() {
        use super::indent_of;
        assert_eq!((indent_of(0), indent_of(1), indent_of(6), indent_of(7), indent_of(40)), (0., 16., 96., 112., 640.));
        for depth in 0..60 {
            assert_eq!(indent_of(depth + 1) - indent_of(depth), super::INDENT, "level {depth} and its children");
        }
    }

    /// The sideways bar: the thumb is the share of the tree that is in view, it runs the whole track, and putting it somewhere
    /// by hand moves the tree to the place the thumb then shows (issue 359).
    #[test]
    fn the_sideways_bar_shows_where_the_tree_stands_and_takes_it_there() {
        use super::{BAR_THUMB_LEAST, bar_slide, bar_thumb};
        let (w, most, track) = (240.0, 80.0, 200.0);
        assert_eq!(bar_thumb(0., most, w), (0.0, 0.75), "at rest: at the left, three quarters of the track");
        assert_eq!(bar_thumb(most, most, w), (0.25, 0.75), "moved all the way: at the right end");
        assert_eq!(bar_thumb(most * 2., most, w), (0.25, 0.75), "never past the end");
        assert_eq!(bar_thumb(0., 0., w), (0.0, 1.0), "nothing to move: the whole track");
        assert_eq!(bar_thumb(0., 100_000., w).1, BAR_THUMB_LEAST, "a very deep tree: the thumb can still be grabbed");
        // the thumb's room is a quarter of the track, 50 px: half of it is half of the way
        assert_eq!(bar_slide(0., track, most, w), 0.);
        assert_eq!(bar_slide(25., track, most, w), 40.);
        assert_eq!(bar_slide(50., track, most, w), most);
        assert_eq!((bar_slide(-30., track, most, w), bar_slide(900., track, most, w)), (0., most), "dragged past an end: held there");
        assert_eq!(bar_slide(10., 0., most, w), 0., "a track not measured yet");
        // and back: the tree put where the thumb was dropped shows the thumb at that very place
        for left in [0.0_f32, 10., 33., 50.] {
            let x = bar_slide(left, track, most, w);
            assert!((bar_thumb(x, most, w).0 * track - left).abs() < 0.01, "thumb at {left}");
        }
    }

    /// A deep row moves the tree sideways by the least that shows it, and a shallow one brings it back by the least.
    #[test]
    fn a_deep_row_moves_the_tree_sideways_by_the_least_that_shows_it() {
        use super::{NAME_ROOM, ROW_LEAD, ROW_TAIL, indent_of, sideways_goal, sideways_most};
        let w = 240.0;
        let need = |depth: u16| indent_of(depth) + ROW_LEAD + NAME_ROOM + ROW_TAIL - w;
        assert_eq!(sideways_goal(0., indent_of(3), w), 0., "a shallow row: nothing moves");
        assert_eq!((need(8), sideways_goal(0., indent_of(8), w)), (40., 40.), "by exactly what its name is short of");
        assert_eq!(sideways_goal(60., indent_of(8), w), 60., "moved enough already: it stays");
        assert_eq!(sideways_goal(100., indent_of(2), w), 32., "moved past a shallow row's start: back to it, no further");
        assert_eq!(sideways_goal(100., indent_of(0), w), 0.);
        assert_eq!(sideways_goal(0., indent_of(1), 60.), 16., "a sidebar too narrow for the name's room: the row's start wins");
        assert_eq!(sideways_goal(12., indent_of(9), 0.), 12., "not measured yet: left as it is");
        // by hand: as far as the deepest row needs, and not at all when no row is deep
        assert_eq!((sideways_most(8, w), sideways_most(2, w), sideways_most(30, 0.)), (40., 0., 0.));
        // and whatever the depth, the row it was moved for has its start in view and its name its room
        for depth in 0..40u16 {
            let x = sideways_goal(0., indent_of(depth), w);
            assert!(x <= indent_of(depth), "level {depth}: the chevron is in view");
            assert!(indent_of(depth) + ROW_LEAD + NAME_ROOM + ROW_TAIL - x <= w + 0.01, "level {depth}: the name has its room");
        }
    }

    /// The slide starts where the tree is, ends where it was sent, and turned around in mid flight it goes on from where it is.
    #[test]
    fn the_slide_ends_where_it_was_sent() {
        use super::{SLIDE_MS, Slide};
        let t0 = std::time::Instant::now();
        let after = |ms: f32| t0 + std::time::Duration::from_secs_f32(ms / 1000.0);
        let mut s = Slide::REST;
        s.go(80., t0, true);
        assert_eq!(s.at(t0), (0., true));
        let (mid, moving) = s.at(after(SLIDE_MS / 2.0));
        assert!(moving && mid > 0. && mid < 80., "{mid}");
        assert_eq!(s.at(after(SLIDE_MS)), (80., false));
        // turned around half way: from where it is, not from an end
        s.go(0., after(SLIDE_MS / 2.0), true);
        assert_eq!(s.at(after(SLIDE_MS / 2.0)).0, mid);
        assert_eq!(s.at(after(SLIDE_MS * 2.0)), (0., false));
        // with animations off it is there at once; a target half a pixel away is the same place
        let mut s = Slide::REST;
        s.go(50., t0, false);
        assert_eq!(s.at(t0), (50., false));
        s.go(50.3, t0, true);
        assert_eq!(s, Slide { from: 0., to: 50., since: None });
    }

    #[test]
    fn a_listing_has_the_folders_only_with_their_flags() {
        let d = scratch("list");
        for n in ["b", "a10", "a2", "gizli"] {
            std::fs::create_dir(d.join(n)).unwrap();
        }
        std::fs::write(d.join("dosya.txt"), b"x").unwrap();
        // a hidden folder: the attribute is set on the folder this test made
        let ok = std::process::Command::new("attrib").arg("+h").arg(d.join("gizli")).status().map(|s| s.success()).unwrap_or(false);
        let mut got = list_folders(&d).unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = got.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a10", "a2", "b", "gizli"], "a file is not a tree node");
        if ok {
            assert!(got.iter().find(|i| i.name == "gizli").unwrap().hidden);
        }
        assert!(!got.iter().find(|i| i.name == "b").unwrap().hidden);
        assert_eq!(list_folders(&d.join("yok")), Err(ListFailure::NotFound));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_watcher_names_become_folders_or_nothing() {
        let d = scratch("changes");
        std::fs::create_dir(d.join("Yeni")).unwrap();
        std::fs::write(d.join("dosya.txt"), b"x").unwrap();
        let got = read_changes(&d, vec!["yeni".into(), "dosya.txt".into(), "yok".into()]).unwrap();
        assert_eq!(got[0].item.as_ref().map(|i| i.name.as_str()), Some("Yeni"), "the name as the disk spells it");
        assert!(got[1].item.is_none() && got[2].item.is_none());
        assert!(got[0].item.as_ref().unwrap().leaf, "no folder in it: no arrow");
        std::fs::create_dir(d.join("Yeni").join("alt")).unwrap();
        let got = read_changes(&d, vec!["Yeni".into()]).unwrap();
        assert!(!got[0].item.as_ref().unwrap().leaf, "it holds a folder now");
        // a name that can't be a file name can't be told
        assert!(read_changes(&d, vec!["a*b".into()]).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The whole chain on a real disk: an open node is listed, watched, and follows a folder made, renamed and removed in it.
    #[test]
    fn an_open_node_follows_the_disk() {
        let d = scratch("follow");
        std::fs::create_dir(d.join("birinci")).unwrap();
        let mut tree = NavTree::new();
        tree.set_roots(vec![RootSpec { path: d.clone(), label: "kök".into(), kind: RootKind::Fixed }], 0);
        let root = tree.rows()[0].id;
        let req = tree.toggle(root, 0).remove(0);
        tree.apply_listing(&req, list_folders(&req.path), 1);
        let names = |t: &NavTree| t.rows().iter().skip(1).map(|r| t.info(r, 0).label.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&tree), ["birinci"]);
        // watch what the tree says to watch, and feed what the watcher reports back into the model, as the view does
        assert_eq!(tree.watch_set(), std::slice::from_ref(&d));
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let dir = d.clone();
        let w = rf_win::watch::watch_dir_changes(&d, Duration::from_millis(100), move |ch| {
            let msg = if ch.rescan || ch.names.is_empty() {
                Msg::Rescan(dir.clone())
            } else {
                match read_changes(&dir, ch.names) {
                    Ok(c) => Msg::Changes(dir.clone(), c),
                    Err(_) => Msg::Rescan(dir.clone()),
                }
            };
            let _ = tx.send(msg);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let settle = |tree: &mut NavTree, want: &[&str]| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if let Ok(m) = rx.recv_timeout(Duration::from_millis(100)) {
                    match m {
                        Msg::Changes(dir, c) => {
                            tree.apply_changes(&dir, c);
                        }
                        Msg::Rescan(dir) => {
                            for r in tree.rescan(&dir) {
                                tree.apply_listing(&r, list_folders(&r.path), 2);
                            }
                        }
                    }
                }
                if names(tree) == want {
                    return;
                }
            }
            panic!("the tree shows {:?}, wanted {want:?}", names(tree));
        };
        std::fs::create_dir(d.join("ikinci")).unwrap();
        settle(&mut tree, &["birinci", "ikinci"]);
        std::fs::rename(d.join("birinci"), d.join("yeni ad")).unwrap();
        settle(&mut tree, &["ikinci", "yeni ad"]);
        std::fs::remove_dir(d.join("ikinci")).unwrap();
        settle(&mut tree, &["yeni ad"]);
        // a file made in it changes nothing the tree shows
        std::fs::write(d.join("dosya.txt"), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(400));
        while let Ok(Msg::Changes(dir, c)) = rx.try_recv() {
            assert!(!tree.apply_changes(&dir, c));
        }
        assert_eq!(names(&tree), ["yeni ad"]);
        // the arrow comes with the first folder made in a closed folder and goes with the last one
        let mut arrow = |want: bool| {
            let start = Instant::now();
            while tree.can_expand(tree.rows()[1].id) != want {
                assert!(start.elapsed() < Duration::from_secs(5), "the arrow should be {want}");
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Msg::Changes(dir, c)) => {
                        tree.apply_changes(&dir, c);
                    }
                    Ok(Msg::Rescan(dir)) => {
                        for r in tree.rescan(&dir) {
                            tree.apply_listing(&r, list_folders(&r.path), 3);
                        }
                    }
                    Err(_) => {}
                }
            }
        };
        // (Windows reports a change inside a folder once something lists that folder, as the file list does with the open one)
        let inner = d.join("yeni ad");
        arrow(false);
        std::fs::create_dir(inner.join("alt")).unwrap();
        assert_eq!(rf_win::has_subfolder(&inner), Some(true));
        arrow(true);
        std::fs::remove_dir(inner.join("alt")).unwrap();
        assert_eq!(rf_win::has_subfolder(&inner), Some(false));
        arrow(false);
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drive_kinds_map_to_root_kinds() {
        assert_eq!(root_kind(DriveKind::Removable), RootKind::Removable);
        assert_eq!(root_kind(DriveKind::Network), RootKind::Network);
        assert_eq!(root_kind(DriveKind::Optical), RootKind::Optical);
        assert_eq!(root_kind(DriveKind::Fixed), RootKind::Fixed);
        assert_eq!(root_kind(DriveKind::RamDisk), RootKind::Fixed);
    }

    /// Issue #4408: rail and hover-expanded sidebar scroll offsets synchronize proportionally across unequal list
    /// heights while preserving each view's independent scroll range (issue #3054).
    #[test]
    fn sidebar_rail_and_peek_scroll_sync_preserves_alignment_across_unequal_heights() {
        use super::sync_scroll_y;
        let (rail_max, peek_max) = (180.0_f32, 320.0_f32);
        // Top, middle, and bottom map proportionally from peek -> rail and back to peek.
        assert_eq!(sync_scroll_y(0.0, peek_max, rail_max), 0.0);
        let rail_mid = sync_scroll_y(-160.0, peek_max, rail_max);
        assert!((rail_mid - -90.0).abs() < 0.01, "rail_mid={rail_mid}");
        assert!((sync_scroll_y(rail_mid, rail_max, peek_max) - -160.0).abs() < 0.01);
        let rail_end = sync_scroll_y(-peek_max, peek_max, rail_max);
        assert!((rail_end - -rail_max).abs() < 0.01, "rail_end={rail_end}");
        assert!((sync_scroll_y(rail_end, rail_max, peek_max) - -peek_max).abs() < 0.01);

        // When the collapsed rail fits without scrolling (rail_max == 0) while peek overflows, reopening peek aligns
        // with the rail's top (0.0) instead of staying stranded at peek's stale scrolled offset.
        assert_eq!(sync_scroll_y(-120.0, 120.0, 0.0), 0.0);
        assert_eq!(sync_scroll_y(0.0, 0.0, 120.0), 0.0);

        // Out-of-range offsets clamp cleanly to [ -dst_max, 0.0 ].
        assert_eq!(sync_scroll_y(50.0, peek_max, rail_max), 0.0);
        assert_eq!(sync_scroll_y(-999.0, peek_max, rail_max), -rail_max);
    }
}
