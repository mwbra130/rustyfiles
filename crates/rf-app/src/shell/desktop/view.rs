//! The GPUI view of the desktop: state, what arrives from the worker threads, and drawing. The mouse and keyboard are `input.rs`, the
//! operations on files are `operations.rs`, the menus are `menus.rs`; all of them are `impl DesktopView`.
//!
//! COST. Nothing runs at rest: no timer, no per-frame work, unless the seasonal falling snow is on (`seasonal`): then one
//! 31 ms timer asks for frames while the desktop is not covered by a full-screen program, and stops with the switch. The view repaints when something changed (a message from a worker, a
//! mouse or key event, an icon that arrived). The wallpaper is one bitmap, made on a worker thread for the size it is shown at and
//! uploaded once. Icons are asked of the shared `ImageCache` as they are drawn, which fetches them lazily and keeps them under its
//! own budget, as the file list does. A label's line breaking is remembered by name, width, font size, family and line limit.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use rf_ui::input::InputState;
use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_ui::size::{RenameSize, rename_frame};
use rf_core::desktop::geom::{Rect, Rgb, Size};
use rf_core::desktop::grid::{Cell, Grid};
use rf_core::desktop::items::{DesktopItem, ItemChange, ItemId, Origin, sort_items};
use rf_core::desktop::layout::{Listing, Resolved};
use rf_core::desktop::placement::Position;
use rf_core::desktop::store::{LoadOutcome, Store};
use rf_core::desktop::virtuals::VirtualKind;
use rf_core::desktop::wallpaper::Wallpaper;
use rf_core::entry::{Entry, EntryKind};

use super::args::PreviewArgs;
use super::drop::{self, Accepts, DropAction, Over, Where};use super::geometry::Mapping;
use super::glass_icon::{self, Behind};
use super::glass_inside;
use super::label;
use super::label_halo;
use super::label_shadow::{self, Area, LightGrid, Shadow};
use super::names;
use super::select::{Placed, Selection, rect_of};
use super::shared::{Peers, SharedStore};
use super::source::{self, Backend, Loaded};
use super::tile::TileLayout;
use super::typeahead::TypeSelect;
use super::wall;
use crate::icons;
use crate::image_cache::{ImageCache, to_render_image};
use crate::t;
use crate::theme::{self, Palette};

/// Height of the strip under the canvas, in logical pixels.
pub(super) const STATUS_H: f32 = 26.0;

pub(super) enum Msg {
    Loaded(Box<Loaded>),
    Changed(Vec<ItemChange>),
    Wallpaper { wp: Box<Wallpaper>, force: bool },
    VirtualNames(Vec<(VirtualKind, String)>),
}

/// A mouse press on an item that may become a drag.
pub(super) struct Press {
    pub id: ItemId,
    pub at: Point<Pixels>,
    /// The item opens when the button comes up, if the press did not become a drag (the single-click setting, issue 5013).
    pub open_on_release: bool,
}

pub(super) struct Band {
    pub start: (i32, i32),
    pub cur: (i32, i32),
    pub base: BTreeSet<ItemId>,
    pub additive: bool,
    /// True when this background press was a plain click (not closing a menu, ending a rename, or clearing an active desktop selection).
    pub can_toggle_desktop: bool,
    /// Set once the pointer has dragged out a marquee so dragging back to the start does not trigger a click.
    pub moved: bool,
}

impl Band {
    /// Moves the box's end to `pt`. Returns `false` when it is already on that canvas point, so repeated mouse messages at the same
    /// pixel skip selection work and a desktop redraw (issue 4488).
    pub(super) fn move_to(&mut self, pt: (i32, i32)) -> bool {
        if self.cur == pt {
            return false;
        }
        self.cur = pt;
        let r = rect_of(self.start, self.cur);
        if r.width() >= 3 || r.height() >= 3 {
            self.moved = true;
        }
        true
    }
}

/// The rubber band after the button comes up: the rectangle it had, fading out instead of vanishing at once. The look follows
/// KDE Plasma's desktop FolderView rubber band (behaviour only, no KDE code): Kirigami corner radius, the highlight colour as
/// the border, that colour at 0.3 alpha as the fill, and an opacity fade over Kirigami's short duration with a cubic bezier
/// of (0.4, 0, 1, 1), an ease-in that holds most of the band early and lets it go at the end.
pub(super) struct BandFade {
    pub rect: Rect,
    pub started: Instant,
}

/// How long one picture of the falling snow stays: two ticks of Windows' ordinary timer (15.6 ms). The 33 ms of before were rounded up to
/// three, and the snow fell at 21 pictures a second.
const SNOW_FRAME: Duration = Duration::from_millis(31);
/// How often a desktop whose snow rests under a full-screen program is looked at.
const SNOW_LOOK: Duration = Duration::from_millis(500);

/// When the snow has its next turn: `wait` after the last one was `due`, not after it was done, or every frame would come later by its own
/// work. A picture that `took` long (no graphics card, a busy one, a 30 Hz screen) is followed by a rest three times as long: it is drawn on
/// the thread the whole shell runs on, and a turn that never waits would never give that thread back.
fn snow_next(due: Instant, wait: Duration, now: Instant, took: Duration) -> Instant {
    (due + wait).max(now + took * 3)
}

/// How long the released rubber band takes to fade by default (Kirigami's short duration, Plasma's rubber band).
/// Settings, Appearance, "Desktop selection fade" changes it; 0 is gone at once.
pub(super) const BAND_FADE_MS: f32 = 100.0;

/// The corner radius of the rubber band (Kirigami's corner radius), never more than half the smaller side.
fn band_radius(w: f32, h: f32) -> f32 {
    4.0_f32.min(w / 2.0).min(h / 2.0).max(0.0)
}

/// How much of the rubber band is left `elapsed_ms` into its fade: 1 at the release, 0 at the end, along KDE's cubic bezier
/// (0.4, 0, 1, 1). Pure.
fn band_fade_left(elapsed_ms: f32, duration_ms: f32) -> f32 {
    if duration_ms <= 0.0 {
        return 0.0;
    }
    let x = (elapsed_ms / duration_ms).clamp(0.0, 1.0);
    if x <= 0.0 {
        return 1.0;
    }
    if x >= 1.0 {
        return 0.0;
    }
    // invert the bezier's x(t) by bisection, then read y(t): the progress of the fade
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let t = (lo + hi) / 2.0;
        let bx = 1.2 * (1.0 - t).powi(2) * t + 3.0 * (1.0 - t) * t * t + t.powi(3);
        if bx < x { lo = t } else { hi = t }
    }
    let t = (lo + hi) / 2.0;
    let progress = 3.0 * (1.0 - t) * t * t + t.powi(3);
    1.0 - progress
}

/// The box that shows where a dragged icon would land. It is ONE box that glides from cell to cell (the user, 2026-12-18: it was
/// drawn anew in each cell, with an outline): where it started from, where it goes, and when it set off.
pub(super) struct Landing {
    from: (f32, f32),
    to: (f32, f32),
    started: Instant,
}

/// How long the landing box takes from one cell to the next.
const LANDING_MS: f32 = 110.0;

/// How far along a glide is after `elapsed_ms`: 0 at the start, 1 at the end, fast first and gentle at the end (ease-out cubic).
fn landing_progress(elapsed_ms: f32, duration_ms: f32) -> f32 {
    if duration_ms <= 0.0 {
        return 1.0;
    }
    let t = (elapsed_ms / duration_ms).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

impl Landing {
    /// Where the box is now, and whether it is still on its way.
    fn at(&self, now: Instant, duration_ms: f32) -> ((f32, f32), bool) {
        let k = landing_progress(now.duration_since(self.started).as_secs_f32() * 1000.0, duration_ms);
        // (a box that stands where it is wanted is not on its way: no frames are asked for it)
        ((self.from.0 + (self.to.0 - self.from.0) * k, self.from.1 + (self.to.1 - self.from.1) * k), k < 1.0 && self.from != self.to)
    }

    /// The box is wanted at `to`: it sets off from where it is now. A box that is already going there keeps going.
    fn head_for(&mut self, to: (f32, f32), now: Instant, duration_ms: f32) {
        if self.to != to {
            self.from = self.at(now, duration_ms).0;
            self.to = to;
            self.started = now;
        }
    }
}

/// Icons being dragged inside the window.
pub(super) struct Drag {
    pub ids: Vec<ItemId>,
    pub grabbed: ItemId,
    pub start: (i32, i32),
    pub cur: (i32, i32),
    pub over: Option<Over>,
    /// Every dragged item is a file or folder on the disk (so it can be handed to a folder or leave the window).
    pub files: bool,
}

/// New, pasted or dropped items that are to stand next to the point the user asked for them at (see `rf_core::desktop::arrival`),
/// moved there as soon as the model shows them; given up after a few seconds.
pub(super) struct Near {
    pub ids: Vec<ItemId>,
    pub at: (i32, i32),
    pub since: Instant,
}

pub(super) struct Renaming {
    pub id: ItemId,
    pub input: Entity<InputState>,
    pub old: String,
    pub is_dir: bool,
    pub hidden_ext: Option<String>,
}

struct WallImage {
    /// `None` when the background is only a colour: drawn with `bg(rgb_of(...))`, no bitmap made or uploaded (issue 4488).
    image: Option<Arc<RenderImage>>,
    /// The colour of that background. Kept here so that a new wallpaper shows at once with its label shadows, not its colour first.
    background: Rgb,
    size: Size,
    shadows: Option<PictureShadows>,
}

struct PictureShadows {
    grid: Arc<LightGrid>,
    strengths: HashMap<Area, Shadow>,
    pending: Vec<Area>,
}

impl PictureShadows {
    fn new(grid: LightGrid, areas: Vec<Area>) -> Self {
        let strengths = areas.into_iter().map(|area| (area, Shadow::for_area(&grid, area))).collect();
        Self { grid: Arc::new(grid), strengths, pending: Vec::new() }
    }

    fn lookup(picture: Option<&mut Self>, area: Area, previous: Option<Area>) -> Shadow {
        let Some(picture) = picture else { return Shadow::FIXED };
        if let Some(&s) = picture.strengths.get(&area) {
            return s;
        }
        // Hold the old strength until the worker answers. A second paint must not queue the same move again.
        let last = previous.and_then(|p| picture.strengths.get(&p).copied()).unwrap_or(Shadow::FIXED);
        picture.strengths.insert(area, last);
        picture.pending.push(area);
        last
    }
}

/// The names are a little heavier than the program's other texts: white letters over a picture look thinner than on a plain ground.
const LABEL_WEIGHT: FontWeight = FontWeight::SEMIBOLD;

/// Where a glass folder (`glass_icon`) stands: everything its picture depends on.
#[derive(Clone, PartialEq)]
struct GlassPlace {
    /// The wallpaper it bends: its picture, or its colour. Neither: a live wallpaper.
    wall: Option<ImageId>,
    colour: Option<Rgb>,
    at: (i32, i32),
    side: u32,
    /// Which reading of the folder its papers are from (`GlassInside::reading`).
    inside: u64,
}

/// What a glass folder was found to hold. The last finding stays in use while the folder is read again.
struct GlassInside {
    asked: InsideOf,
    since: std::time::Instant,
    /// Counts up with every finding; 0 = none yet.
    reading: u64,
    /// `None`: a shortcut that leads to no plain folder.
    papers: Option<Arc<Vec<glass_icon::Paper>>>,
    seen: u64,
}

/// What a reading of a folder stands on: when one of these changes it is read again.
#[derive(Clone, PartialEq)]
struct InsideOf {
    path: std::path::PathBuf,
    /// A shortcut, not the folder itself.
    link: bool,
    modified_ms: i64,
    count: usize,
    side: u32,
    refreshed: u32,
}

/// How long a folder waits for its papers before it is drawn without them.
const GLASS_PATIENCE: std::time::Duration = std::time::Duration::from_millis(700);

/// A folder's glass picture. The one of the last place stays up until the one of the new place is made.
struct GlassIcon {
    have: Option<Arc<RenderImage>>,
    asked: GlassPlace,
    seen: u64,
}

/// A name's shadow picture (`label_halo`); none while it is being made. `seen`: the last frame that drew it.
struct Halo {
    image: Option<Arc<RenderImage>>,
    seen: u64,
}

struct LabelLayout {
    hit: Rect,
    area: Option<Area>,
}

#[derive(Clone)]
struct Wrapped {
    lines: Arc<[SharedString]>,
    width: f32,
}

#[derive(Hash, PartialEq, Eq)]
struct WrapKey {
    name: String,
    width: u32,
    one_line: u32,
    font: u32,
    family: SharedString,
    limit: usize,
}

impl WrapKey {
    fn new(name: &str, width: f32, one_line_w: f32, font: f32, family: &SharedString, limit: usize) -> Self {
        Self { name: name.to_string(), width: (width * 4.0) as u32, one_line: (one_line_w * 4.0) as u32, font: (font * 4.0) as u32, family: family.clone(), limit }
    }
}

/// How a tile is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Normal,
    /// The original of an item that is being dragged: faint, in its place.
    Faded,
    /// The copy that follows the pointer: faint, without handlers.
    Ghost,
}

/// What `render` works out once for all tiles.
struct Frame {
    p: Palette,
    tl: TileLayout,
    work: Rect,
    show_ext: bool,
    thumbs: bool,
    drop_y: Option<f32>,
    /// `thumbs` for the folders (Settings › "Hide thumbnails of folders").
    folder_thumbs: bool,
    /// Font size of the labels in logical pixels.
    font: f32,
    family: SharedString,
    icon_px: u32,
    /// The names without the extra room (`crowded_names`).
    crowded: BTreeSet<ItemId>,
}

/// What the host of a cover window gives its view: everything the preview's own loader would have read, read once for all the
/// monitors' views.
pub struct Hosted {
    /// The shared backend, for the canvas this view draws (`Backend::for_canvas`).
    pub backend: Arc<Backend>,
    pub store: SharedStore,
    pub peers: Peers,
    /// Why the layout file or the requested folder was not used, as the loader found it.
    pub note: Option<String>,
    pub wallpaper: Option<Wallpaper>,
    pub virtual_names: Vec<(VirtualKind, String)>,
    /// Shared thumbnail/icon cache across all cover monitors so each extra monitor does not spawn its own `ThumbPool`.
    pub images: Entity<crate::image_cache::ImageCache>,
}

pub struct DesktopView {
    pub(super) backend: Option<Arc<Backend>>,
    pub(super) store: SharedStore,
    /// The views that draw this desktop together (cover mode: one per monitor; the preview: just this one).
    pub(super) peers: Peers,
    /// Cover mode: this view is the desktop of one monitor, shown 1:1 in a window that IS the monitor (less one row). `Some(hwnd)` once
    /// the host has said which window it is (0 until then). There is no status strip, no scaling, and the click areas of the icons are
    /// told to the window so that only a press on an icon activates it.
    pub(super) cover: Option<isize>,
    /// The click areas last told to the window.
    hot_sent: Vec<Rect>,
    /// The folder (under the app's local data) the wallpaper bitmaps are cached in.
    wall_cache: &'static str,
    pub(super) images: Entity<ImageCache>,
    pub(super) focus: FocusHandle,
    focused_once: bool,
    // the model
    pub(super) items: Vec<DesktopItem>,
    pub(super) by_id: HashMap<ItemId, usize>,
    pub(super) resolved: Resolved,
    /// The items on the canvas, in column-major order.
    pub(super) placed: Vec<Placed>,
    pub(super) grid: Option<Grid>,
    pub(super) tl: Option<TileLayout>,
    virtual_names: HashMap<VirtualKind, String>,
    // geometry of the last frame
    pub(super) map: Mapping,
    // interaction
    pub(super) sel: Selection,
    pub(super) typing: super::typeahead::TypeSelect,
    pub(super) press: Option<Press>,
    /// Explorer's slow second click: a click on the name of the item that was already the only one selected renames it, once the
    /// double-click time passes with no second click and no drag (`arm_slow_click`). The item and the serial of that click.
    pub(super) slow_click: Option<(ItemId, u64)>,
    pub(super) slow_serial: u64,
    /// The press now being handled fell on an icon's name, not on its picture (set by the name's own handler, which runs first).
    pub(super) label_hit: bool,
    pub(super) band: Option<Band>,
    /// The released rubber band, fading out (`None` at rest: no timer, no frames asked for).
    pub(super) band_fade: Option<BandFade>,
    pub(super) drag: Option<Drag>,
    /// The dragged icons as last drawn (see `drag_picture`).
    pub(super) drag_icons: Vec<super::drag_picture::Shown>,
    /// Where the dragged icon would land, as the one box that glides there (`None`: no such box now).
    pub(super) landing: Option<Landing>,
    pub(super) ext_hover: Option<(i32, i32)>,
    pub(super) renaming: Option<Renaming>,
    /// A new folder / file (or a rename the shell menu asked for) whose rename box opens as soon as the model shows the item; given up
    /// after a few seconds.
    pub(super) want_rename: Option<(ItemId, Instant)>,
    pub(super) reselect: Option<(Vec<ItemId>, Instant)>,
    /// Items that arrived by the user's hand at a point (see [`Near`]).
    pub(super) near: Option<Near>,
    /// Where the last right click on the empty desktop was (canvas pixels): what "New" and "Paste" from that menu mean by "here".
    pub(super) menu_at: super::menupoint::MenuPoint,
    /// What the menu of a right-button drop chose, as the keys that ask for it (Ctrl, Shift, Alt); only while that drop is carried out.
    pub(super) asked_keys: Option<(bool, bool, bool)>,
    /// The last picture of each system icon, drawn while the one for its new state (the Recycle Bin filled or emptied) is on its way.
    last_virtual: HashMap<VirtualKind, Arc<RenderImage>>,
    pub(super) wheel: f32,
    pub(super) wheel_ms: u64,
    pub(super) notice: Option<String>,
    pub(super) boot: Instant,
    pub(super) rename_sub: Option<Subscription>,
    // wallpaper
    wall_src: Option<Wallpaper>,
    wall: Option<WallImage>,
    wall_asked: Option<Size>,
    /// A wallpaper is being made (one at a time: a picture of 25 megapixels is a hundred megabytes while it is decoded) ...
    wall_busy: bool,
    /// ... and which wallpaper setting it was made for, so that a picture of the old setting is thrown away.
    wall_gen: u64,
    /// Cover mode: a live wallpaper app is actively drawing behind this monitor's cover window, so
    /// this view leaves its background transparent instead of drawing the static wallpaper.
    live_active: bool,
    /// Cover mode: opacity (`0.0..=1.0`) mirrored from `SHELLDLL_DefView`'s layered alpha while a
    /// live wallpaper app draws behind the desktop (`1.0` otherwise).
    icon_opacity: f32,
    // misc
    wrap: HashMap<WrapKey, Wrapped>,
    halos: HashMap<label_halo::Key, Halo>,
    halos_wanted: Vec<label_halo::Key>,
    /// The folders of glass (`hyperglass_icons`), and the ones this frame was the first to ask for.
    glass: HashMap<ItemId, GlassIcon>,
    glass_wanted: Vec<(ItemId, GlassPlace)>,
    glass_inside: HashMap<ItemId, GlassInside>,
    inside_wanted: Vec<(ItemId, InsideOf)>,
    halo_frame: u64,
    /// Painted last and tested first, without changing the grid order used for keyboard navigation.
    pub(super) expanded: Option<ItemId>,
    /// The click area follows the line count. The next wallpaper can arrive with the shadows already in place.
    label_layout: HashMap<ItemId, LabelLayout>,
    /// The user arranged something here (see `touch_layout`).
    touched: bool,
    /// The newest running file operation, for the strip (this window has no Status Center button), and the last failure shown.
    ops_line: Option<String>,
    /// The operation `ops_line` is about, for its "Cancel".
    ops_id: Option<u64>,
    ops_failure: u64,
    /// Whether a file operation was running at the last Status Center change (the bin's icon is read again when this turns off).
    pub(super) ops_busy: bool,
    save_task: Option<Task<()>>,
    /// The falling snow's frame timer (`seasonal`), running only while its switch and the season hold.
    snow_task: Option<Task<()>>,
    /// Whether a full-screen program covered this monitor at the last look, and when that look was (the snow pauses).
    snow_covered: bool,
    snow_checked: Option<Instant>,
    /// When the snow was drawn last.
    snow_drawn: Instant,
    pub(super) load_note: Option<String>,
    pub(super) tx: mpsc::UnboundedSender<Msg>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn rgb_of(c: Rgb) -> Hsla {
    gpui::rgb((u32::from(c.0) << 16) | (u32::from(c.1) << 8) | u32::from(c.2)).into()
}

fn white(a: f32) -> Hsla {
    hsla(0.0, 0.0, 1.0, a)
}

fn black(a: f32) -> Hsla {
    hsla(0.0, 0.0, 0.0, a)
}

impl DesktopView {
    /// Whether the wallpaper read last is a running slideshow (the desktop's menu then offers its next picture, issue 206).
    pub(super) fn slideshow_running(&self) -> bool {
        // (with no Explorer nobody tells the state: the background's type stands for it, issue 5384)
        self.wall_src.as_ref().is_some_and(|w| w.slideshow.map_or(w.kind == rf_core::desktop::wallpaper::BackgroundKind::Slideshow, |s| s.running))
    }

    /// What both kinds of view start with: the picture cache, the link to the Status Center, and the channel the worker threads report on.
    fn start(shared_images: Option<Entity<ImageCache>>, cx: &mut Context<Self>) -> (Entity<ImageCache>, mpsc::UnboundedSender<Msg>) {
        let images = shared_images.unwrap_or_else(|| cx.new(ImageCache::new_foreground));
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // the file operations the desktop starts report to the Status Center, whose button and flyout belong to main windows: this
        // view shows the running one and the failures in its own strip
        if let Some(ops) = cx.try_global::<crate::status_center::OpsGlobal>().map(|g| g.0.clone()) {
            cx.observe(&ops, |this, ops, cx| this.on_ops(&ops, cx)).detach();
        }
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        cx.spawn(async move |this, cx| {
            while let Some(m) = rx.next().await {
                if this.update(cx, |v, cx| v.on_msg(m, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        (images, tx)
    }

    pub fn new(args: PreviewArgs, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (images, tx) = Self::start(None, cx);

        // everything that can block (listing the folders, asking the shell where the Desktop is, reading the wallpaper, asking for the
        // localised names) happens on this thread; the shell's own questions go through `sta::call`
        let settings = cx.global::<crate::settings::Settings>();
        let visibility = super::choices::visibility_from(settings);
        // the choices for the system icons (Settings -> Masaüstü) are in place before the first read of the items
        super::choices::update_from_settings(settings);
        // (the preview lives in the main app, whose settings can change while it is open; a cover window's host does this itself)
        cx.observe_global::<crate::settings::Settings>(|this, cx| this.settings_changed(cx)).detach();
        let config_dir = crate::settings::app_dir();
        let (worker_tx, worker_args) = (tx.clone(), args.clone());
        let spawned = std::thread::Builder::new().name("rf-desktop-load".into()).spawn(move || {
            let change_tx = parking_lot::Mutex::new(worker_tx.clone());
            let loaded = source::load(&worker_args, visibility, config_dir, move |c| {
                let _ = change_tx.lock().unbounded_send(Msg::Changed(c));
            });
            let infos = loaded.backend.infos.clone();
            let _ = worker_tx.unbounded_send(Msg::Loaded(Box::new(loaded)));
            let wp = source::read_wallpaper(&infos);
            let _ = worker_tx.unbounded_send(Msg::Wallpaper { wp: Box::new(wp), force: false });
            // (also for a scratch folder: its system icons, when the user chose to show them, carry the shell's own names too)
            let names = rf_win::sta::call(Duration::from_secs(5), || {
                VirtualKind::ALL.iter().filter_map(|k| rf_win::shellfolder::display_name(&k.parsing_name()).map(|n| (*k, n))).collect::<Vec<_>>()
            })
            .unwrap_or_default();
            let _ = worker_tx.unbounded_send(Msg::VirtualNames(names));
        });
        if let Err(e) = spawned {
            log::error!("desktop preview: could not start the loader: {e}");
        }

        Self::blank(images, tx, SharedStore::new(Store::default()), Peers::default(), None, "wallcache-preview", cx)
    }

    /// The view of one monitor's desktop in cover mode. Nothing is loaded here: the host read the folders, the layout file and the
    /// wallpaper once for all the monitors and hands them over; `window` is told by [`DesktopView::set_window`] once it exists.
    pub fn hosted(h: Hosted, cx: &mut Context<Self>) -> Self {
        let (images, tx) = Self::start(Some(h.images), cx);
        let mut v = Self::blank(images, tx, h.store, h.peers.clone(), Some(0), "wallcache", cx);
        v.load_note = h.note;
        v.backend = Some(h.backend);
        v.virtual_names.extend(h.virtual_names);
        if let Some(wp) = h.wallpaper {
            v.wall_src = Some(wp);
            v.wall_gen += 1;
        }
        // (in cover mode the layout is the desktop's own, kept from the first placement on once it is the user's: see `hosted_keeps_layout`)
        v.touched = source::hosted_keeps_layout(v.backend.as_ref().is_some_and(|b| b.is_scratch()), v.store.get().imported_from_explorer);
        h.peers.add(cx.weak_entity());
        v.recompute(cx);
        v
    }

    #[allow(clippy::too_many_arguments)]
    fn blank(images: Entity<ImageCache>, tx: mpsc::UnboundedSender<Msg>, store: SharedStore, peers: Peers, cover: Option<isize>, wall_cache: &'static str, cx: &mut Context<Self>) -> Self {
        DesktopView {
            backend: None,
            store,
            peers,
            cover,
            hot_sent: Vec::new(),
            wall_cache,
            images,
            focus: cx.focus_handle(),
            focused_once: false,
            items: Vec::new(),
            by_id: HashMap::new(),
            resolved: Resolved::default(),
            placed: Vec::new(),
            grid: None,
            tl: None,
            virtual_names: HashMap::new(),
            map: Mapping::new(Size::new(1920, 1080), (1920.0, 1080.0), 1.0),
            sel: Selection::default(),
            typing: TypeSelect::default(),
            press: None,
            slow_click: None,
            slow_serial: 0,
            label_hit: false,
            band: None,
            band_fade: None,
            drag: None,
            drag_icons: Vec::new(),
            landing: None,
            ext_hover: None,
            renaming: None,
            want_rename: None,
            reselect: None,
            near: None,
            menu_at: super::menupoint::MenuPoint::default(),
            asked_keys: None,
            last_virtual: HashMap::new(),
            wheel: 0.0,
            wheel_ms: 0,
            notice: None,
            boot: Instant::now(),
            rename_sub: None,
            wall_src: None,
            wall: None,
            wall_asked: None,
            wall_busy: false,
            wall_gen: 0,
            live_active: false,
            icon_opacity: 1.0,
            wrap: HashMap::new(),
            halos: HashMap::new(),
            halos_wanted: Vec::new(),
            glass: HashMap::new(),
            glass_wanted: Vec::new(),
            glass_inside: HashMap::new(),
            inside_wanted: Vec::new(),
            halo_frame: 0,
            expanded: None,
            label_layout: HashMap::new(),
            touched: false,
            ops_line: None,
            ops_id: None,
            ops_busy: false,
            ops_failure: 0,
            save_task: None,
            snow_task: None,
            snow_covered: false,
            snow_checked: None,
            snow_drawn: Instant::now(),
            load_note: None,
            tx,
        }
    }

    /// The falling snow's timer, kept in line with its switch. The switch is explicit opt-in, so it is not gated by the
    /// Animations setting: with Animations on System and Windows animation effects off, an On switch silently drew nothing.
    /// Started when the snow should fall, dropped when it should not.
    /// The timer has a frame drawn every `SNOW_FRAME` (about 30 a second, half the usual refresh: snow does not need more),
    /// except while a full-screen program covers this monitor, looked at twice a second instead of every frame. With "Smooth
    /// snow" the frames come from the screen (`render` asks for the next one, issue 5099) and the timer only fills in for late ones.
    ///
    /// The desktop is drawn at once and does not wait for its turn: it lies under every other window, and while the pointer was on
    /// the Dock, which then wants every frame, the snow stood still for up to a second.
    fn sync_snow(&mut self, cx: &mut Context<Self>) {
        let want = crate::seasonal::desktop_snow_on(cx);
        if !want {
            self.snow_task = None;
            return;
        }
        if self.snow_task.is_some() {
            return;
        }
        self.snow_task = Some(cx.spawn(async move |this, cx| {
            let (mut next, mut wait, mut took) = (Instant::now(), SNOW_FRAME, Duration::ZERO);
            loop {
                next = snow_next(next, wait, Instant::now(), took);
                cx.background_executor().timer(next.saturating_duration_since(Instant::now())).await;
                let turn = this.update(cx, |v, cx| {
                    if !crate::seasonal::desktop_snow_on(cx) {
                        v.snow_task = None;
                        cx.notify();
                        return None;
                    }
                    if v.cover.is_some() && v.snow_checked.is_none_or(|at| v.snow_covered || at.elapsed() >= SNOW_LOOK) {
                        v.snow_checked = Some(Instant::now());
                        v.snow_covered = v.backend.as_ref().and_then(|b| b.specs.get(b.canvas)).is_some_and(|spec| {
                            let r = spec.rect;
                            rf_win::dock::fullscreen::on_monitor(rf_win::dock::layout::Rect::new(r.left, r.top, r.right, r.bottom))
                        });
                    }
                    if v.snow_covered {
                        return Some((SNOW_LOOK, 0));
                    }
                    if cx.global::<crate::settings::Settings>().seasonal_snow_smooth && v.snow_drawn.elapsed() < SNOW_FRAME {
                        return Some((SNOW_FRAME, 0));
                    }
                    cx.notify();
                    Some((SNOW_FRAME, v.cover.unwrap_or(0)))
                });
                let Ok(Some((then, hwnd))) = turn else { break };
                wait = then;
                let start = Instant::now();
                rf_win::window::draw_now(hwnd);
                took = start.elapsed();
            }
        }));
    }

    /// Height of the strip under the canvas: the preview has one, the cover has none (it IS the desktop; a notice floats over it).
    fn status_h(&self) -> f32 {
        if self.cover.is_some() { 0.0 } else { STATUS_H }
    }

    pub(super) fn now_ms(&self) -> u64 {
        self.boot.elapsed().as_millis() as u64
    }

    // ---------- what the host of a cover window tells its view ----------

    /// Cover mode: the window this view lives in (the click areas of the icons are told to it from now on).
    pub fn set_window(&mut self, hwnd: isize) {
        if self.cover.is_some() {
            self.cover = Some(hwnd);
            self.hot_sent.clear();
        }
    }

    /// Cover mode: whether a live wallpaper app is actively drawing on this monitor right now.
    /// While `false`, the cover draws the user's normal static wallpaper instead of blackness.
    pub fn set_live_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.live_active == active {
            return;
        }
        self.live_active = active;
        if active {
            self.drop_wallpaper(cx);
        }
        cx.notify();
    }

    /// Cover mode: sets the desktop icons' opacity (`0.0..=1.0`), mirrored from `SHELLDLL_DefView`
    /// while a live wallpaper app is active (`1.0` otherwise).
    pub fn set_icon_opacity(&mut self, opacity: f32, cx: &mut Context<Self>) {
        let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        if self.icon_opacity == opacity {
            return;
        }
        self.icon_opacity = opacity;
        cx.notify();
    }

    /// The Desktop folders changed (the host's watcher heard it once, for all the monitors' views).
    pub fn items_changed(&mut self, changes: Vec<ItemChange>, cx: &mut Context<Self>) {
        self.on_msg(Msg::Changed(changes), cx);
    }

    /// The wallpaper setting changed (or was read for the first time). `rewritten` is true when a picture file was rewritten in place
    /// at the same path (issue 4842).
    pub fn wallpaper_changed(&mut self, wp: Wallpaper, rewritten: bool, cx: &mut Context<Self>) {
        self.on_msg(Msg::Wallpaper { wp: Box::new(wp), force: rewritten }, cx);
    }

    /// The monitors changed (a resolution, a scale, a work area, a monitor added or removed): this view follows the monitor with the
    /// device key `key`. Does nothing when that monitor is not in the list (its window is about to be closed).
    pub fn monitors_changed(&mut self, infos: Vec<rf_win::desktop::monitors::MonitorInfo>, key: &str, cx: &mut Context<Self>) {
        let Some(b) = self.backend.clone() else { return };
        let Some(canvas) = infos.iter().position(|m| m.device_key == key) else { return };
        let next = b.with_monitors(infos, canvas, &self.store.get());
        let old_spec = b.specs.get(b.canvas);
        let new_spec = next.specs.get(next.canvas);
        let own_geometry_changed = match (old_spec, new_spec) {
            (Some(a), Some(c)) => a.size != c.size || a.rect != c.rect || a.scale_percent != c.scale_percent,
            _ => true,
        };
        let virtual_layout_changed = self
            .wall_src
            .as_ref()
            .is_some_and(|w| w.position == rf_core::desktop::placement::Position::Span || w.position == rf_core::desktop::placement::Position::Tile)
            && b.specs.iter().map(|s| (&s.device, s.rect)).ne(next.specs.iter().map(|s| (&s.device, s.rect)));
        self.backend = Some(Arc::new(next));
        if own_geometry_changed || virtual_layout_changed {
            self.wall_asked = None;
        }
        self.recompute(cx);
    }

    /// A change that is the whole desktop's (the icon size, the sort, "align to grid") was made here: the other monitors' views draw it too.
    pub(super) fn refresh_peers(&self, cx: &mut Context<Self>) {
        let (me, peers) = (cx.entity_id(), self.peers.clone());
        peers.for_others(me, cx, |v, cx| v.recompute(cx));
    }

    pub(super) fn read_only(&self) -> bool {
        self.backend.as_ref().is_none_or(|b| b.read_only)
    }

    pub(super) fn item(&self, id: &ItemId) -> Option<&DesktopItem> {
        self.by_id.get(id).and_then(|i| self.items.get(*i))
    }

    fn canvas_size(&self) -> Size {
        self.backend.as_ref().and_then(|b| b.specs.get(b.canvas)).map_or(Size::new(1920, 1080), |s| s.size)
    }

    pub(super) fn scale_percent(&self) -> u32 {
        self.backend.as_ref().and_then(|b| b.specs.get(b.canvas)).map_or(100, |s| s.scale_percent)
    }

    /// The name shown under an item.
    pub(super) fn shown_name(&self, it: &DesktopItem, show_ext: bool) -> String {
        match it.origin {
            Origin::Virtual(k) => self.virtual_names.get(&k).cloned().unwrap_or_else(|| it.name.clone()),
            _ => names::display_name(&it.name, it.is_dir, show_ext),
        }
    }

    // ---------- what arrives ----------

    fn on_msg(&mut self, m: Msg, cx: &mut Context<Self>) {
        match m {
            Msg::Loaded(l) => {
                let Loaded { backend, store, outcome, note } = *l;
                self.store.replace(store);
                self.load_note = match (&outcome, note) {
                    (LoadOutcome::Recovered { .. }, _) => Some(t!("Yerleşim dosyası okunamadı; yenisi kullanılıyor").to_string()),
                    (LoadOutcome::Newer { .. } | LoadOutcome::Unreadable { .. }, _) => Some(t!("Yerleşim dosyası kaydedilmeyecek (daha yeni bir sürümden ya da okunamıyor)").to_string()),
                    (_, Some(n)) => {
                        log::warn!("desktop preview: {n}");
                        Some(t!("İstenen klasör kullanılmadı; gerçek masaüstü korumalı gösteriliyor").to_string())
                    }
                    _ => None,
                };
                self.backend = Some(Arc::new(backend));
                self.recompute(cx);
            }
            Msg::Changed(changes) => {
                for c in &changes {
                    if let ItemChange::Renamed { from, to } = c {
                        // the cell goes with the item
                        self.store.edit().rename(from, to);
                        self.sel.renamed(from, to);
                    }
                }
                self.recompute(cx);
            }
            Msg::Wallpaper { wp, force } => {
                let target = self.backend.as_ref().and_then(|b| b.infos.get(b.canvas).map(|m| (m.rect, m.device_key.clone(), b.canvas)));
                let unchanged = self.wall_src.as_ref().zip(target).is_some_and(|(old, (rect, dev, canvas))| {
                    wall::keep_rendered(old, &wp, rect, &dev, canvas, self.cover.is_some(), force)
                }) && (self.wall.is_some() || self.wall_asked.is_some());
                self.wall_src = Some(*wp);
                if !unchanged {
                    self.wall_gen += 1;
                    self.wall_asked = None;
                    if let Some(w) = &mut self.wall {
                        w.size = Size::default(); // the picture is asked for again at the size it is shown at
                    }
                    cx.notify();
                }
            }
            Msg::VirtualNames(v) => {
                self.virtual_names.extend(v);
                self.wrap.clear();
                cx.notify();
            }
        }
    }

    /// The items, their cells and the selection, brought up to date with the model.
    pub(super) fn recompute(&mut self, cx: &mut Context<Self>) {
        let Some(b) = self.backend.clone() else { return };
        let mut items = b.items.items();
        let (sort_key, sort_dir) = {
            let st = self.store.get();
            (st.sort.key.key(), st.sort.dir())
        };
        sort_items(&mut items, sort_key, sort_dir);
        let model = b.items.listing();
        // new items are placed in the order of the sort setting (a first start), the model's own order is by origin
        let shown: Vec<ItemId> = items.iter().map(|i| i.id.clone()).collect();
        let resolved = self.store.edit().resolve(&b.specs, Listing { shown: &shown, kept: &model.kept, complete: model.complete }, now_ms());
        self.by_id = items.iter().enumerate().map(|(i, it)| (it.id.clone(), i)).collect();
        self.label_layout.retain(|id, _| self.by_id.contains_key(id));
        self.items = items;
        self.resolved = resolved;
        let arrived = self.place_arrivals(&b);
        self.rebuild_placed();
        self.sel.retain_existing(&self.placed);
        if let Some((ids, since)) = self.reselect.take() {
            let there: BTreeSet<ItemId> = ids.iter().filter(|i| self.by_id.contains_key(*i)).cloned().collect();
            if !there.is_empty() {
                self.sel.selected = there.clone();
                self.sel.cursor = there.iter().next().cloned();
                self.sel.anchor = self.sel.cursor.clone();
            }
            if there.len() < ids.len() && since.elapsed() < Duration::from_secs(5) {
                self.reselect = Some((ids, since));
            }
        }
        if arrived {
            // the other monitors' views resolved a moment ago, before these items had their place
            self.refresh_peers(cx);
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// Items the user just made, pasted or dropped at a point: once the model shows them they are moved next to that point
    /// (`rf_core::desktop::arrival`). Returns whether something was moved.
    fn place_arrivals(&mut self, b: &Backend) -> bool {
        let Some(n) = self.near.take() else { return false };
        let there: Vec<ItemId> = n.ids.iter().filter(|i| self.resolved.placed.contains_key(*i)).cloned().collect();
        if there.is_empty() {
            // not shown yet: the folder watcher is a moment behind the operation
            if n.since.elapsed() < Duration::from_secs(5) {
                self.near = Some(n);
            }
            return false;
        }
        let moved = rf_core::desktop::arrival::place_near(&mut self.store.edit(), &b.specs, &mut self.resolved, &there, b.canvas, n.at);
        if moved.is_empty() {
            return false;
        }
        self.touch_layout();
        // (the ones that were not there yet are placed when they come)
        let rest: Vec<ItemId> = n.ids.into_iter().filter(|i| !there.contains(i)).collect();
        if !rest.is_empty() && n.since.elapsed() < Duration::from_secs(5) {
            self.near = Some(Near { ids: rest, at: n.at, since: n.since });
        }
        true
    }

    /// The point (canvas pixels) of the right click that opened the menu a command came from, while it is fresh: "here" for New and Paste.
    pub(super) fn take_menu_point(&mut self, via: super::menupoint::Via) -> Option<(i32, i32)> {
        self.menu_at.take(via, Instant::now())
    }

    /// The settings changed (the preview lives in the main app): the choices for the system icons may have.
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let changed = super::choices::update_from_settings(cx.global::<crate::settings::Settings>());
        if changed {
            self.reread_system_icons();
        }
        // (the wallpaper's corner radius is read when the desktop is drawn)
        cx.notify();
    }

    /// Reads the system icons' settings and the Recycle Bin's state again, on a thread of its own (the shell answers the second one).
    /// What changed reaches the view through the item source's own callback.
    pub(super) fn reread_system_icons(&self) {
        if let Some(b) = self.backend.clone() {
            let spawned = std::thread::Builder::new().name("rf-desktop-icons".into()).spawn(move || b.items.reread());
            if let Err(e) = spawned {
                log::warn!("desktop: could not start the system icons' refresh: {e}");
            }
        }
    }

    /// `placed` and the grid from `resolved` (after a move as well as after a listing).
    pub(super) fn rebuild_placed(&mut self) {
        let Some(b) = self.backend.clone() else { return };
        let Some(spec) = b.specs.get(b.canvas) else {
            self.placed.clear();
            self.grid = None;
            self.tl = None;
            return;
        };
        let m = self.store.get().metrics_at(spec.scale_percent);
        let grid = Grid::new(spec.work, m);
        let tl = TileLayout::new(m, spec.scale_percent);
        let mut placed: Vec<Placed> = self
            .items
            .iter()
            .filter_map(|it| {
                let p = self.resolved.placed.get(&it.id).filter(|p| p.monitor == b.canvas)?;
                let r = grid.cell_rect(p.cell).offset(p.dx, p.dy);
                Some(Placed { id: it.id.clone(), cell: p.cell, hit: tl.hit(r.left, r.top) })
            })
            .collect();
        placed.sort_by_key(|p| (p.cell.col, p.cell.row));
        self.placed = placed;
        self.grid = Some(grid);
        self.tl = Some(tl);
    }

    /// The cell's rectangle with the free offset of a not-aligned item, in its own monitor's canvas pixels.
    pub(super) fn cell_rect_on(&self, id: &ItemId) -> Option<(usize, Rect)> {
        let p = self.resolved.placed.get(id)?;
        let b = self.backend.as_ref()?;
        if p.monitor == b.canvas {
            let g = self.grid.as_ref()?;
            return Some((p.monitor, g.cell_rect(p.cell).offset(p.dx, p.dy)));
        }
        let spec = b.specs.get(p.monitor)?;
        let g = Grid::new(spec.work, self.store.get().metrics_at(spec.scale_percent));
        Some((p.monitor, g.cell_rect(p.cell).offset(p.dx, p.dy)))
    }

    /// The cell's rectangle with the free offset of a not-aligned item, in canvas pixels.
    pub(super) fn cell_rect_of(&self, id: &ItemId) -> Option<Rect> {
        let g = self.grid.as_ref()?;
        let p = self.resolved.placed.get(id)?;
        Some(g.cell_rect(p.cell).offset(p.dx, p.dy))
    }

    /// The user arranged something (moved an icon, changed the size, the sort or the alignment): from now on the layout is worth
    /// keeping. Looking at the real Desktop writes nothing, not even our own layout file (see `source::keeps_layout`).
    pub(super) fn touch_layout(&mut self) {
        self.touched = true;
        let scratch = self.backend.as_ref().is_some_and(|b| b.is_scratch());
        source::arranged_by_user(&mut self.store.edit(), scratch);
    }

    fn keeps_layout(&self) -> bool {
        source::keeps_layout(self.backend.as_ref().is_some_and(|b| b.is_scratch()), self.touched)
    }

    /// Saves the layout file half a second after the last change (one timer at a time, none at rest).
    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if !self.keeps_layout() || !self.store.get().is_dirty() || self.save_task.is_some() {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |v, _| {
                v.save_task = None;
                v.save_now();
            });
        }));
    }

    pub(super) fn save_now(&mut self) {
        if !self.keeps_layout() {
            return;
        }
        let Some(b) = &self.backend else { return };
        let saved = self.store.edit().save_if_dirty(&b.layout_path);
        if let Err(e) = saved {
            log::warn!("desktop layout not saved: {e}");
        }
    }

    // ---------- wallpaper ----------

    /// The wallpaper is wanted at `want` pixels. ONE picture is made at a time: decoding a large picture takes a hundred megabytes and
    /// seconds of a core, so a window that is dragged to a new size must not start another while the last one is still running. A
    /// request that comes in meanwhile is only noted; when the running one ends, the newest is started.
    /// Releases any decoded static wallpaper texture when live wallpaper mode leaves the cover transparent.
    fn drop_wallpaper(&mut self, cx: &mut Context<Self>) {
        if self.wall.is_none() && self.wall_asked.is_none() {
            return;
        }
        self.wall_asked = None;
        self.wall_gen = self.wall_gen.wrapping_add(1);
        if let Some(old) = self.wall.take()
            && let Some(image) = old.image
        {
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }

    fn want_wallpaper(&mut self, want: Size, cx: &mut Context<Self>) {
        if self.wall_src.is_none() || self.backend.is_none() {
            return;
        }
        if want.is_empty() || self.wall.as_ref().is_some_and(|w| w.size == want) || self.wall_asked == Some(want) {
            return;
        }
        self.wall_asked = Some(want);
        if !self.wall_busy {
            self.start_wallpaper(cx);
        }
    }

    fn start_wallpaper(&mut self, cx: &mut Context<Self>) {
        let (Some(wp), Some(b)) = (self.wall_src.clone(), self.backend.clone()) else { return };
        let first = self.wall.is_none();
        let gen_now = self.wall_gen;
        let cache_name = self.wall_cache;
        let cache_dir = crate::settings::local_data_dir().map(|d| d.join(cache_name));
        let cover = self.cover.is_some();
        let shadow = b.label_shadow;
        let target = b.infos.get(b.canvas).map(|m| (m.rect, m.device_key.clone()));
        self.wall_busy = true;
        cx.spawn(async move |this, cx| {
            if !first {
                // a window being dragged asks for a new size on every frame: nothing is made until the size has held still
                loop {
                    let Ok(seen) = this.update(cx, |v, _| v.wall_asked) else { return };
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    match this.update(cx, |v, _| v.wall_asked) {
                        Ok(now) if now == seen => break,
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
            }
            let Ok(Some((want, areas))) = this.update(cx, |v, _| {
                v.wall_asked.map(|size| (size, v.label_layout.values().filter_map(|l| l.area).collect()))
            }) else {
                let _ = this.update(cx, |v, _| v.wall_busy = false);
                return;
            };
            let canvas = b.canvas;
            // the primary monitor's picture gives the colour Windows paints a bare desktop with (see rf-win's `desktop_colour`)
            let primary = target.as_ref().is_none_or(|(r, _)| r.left == 0 && r.top == 0);
            let (rendered, shadows) = cx
                .background_spawn(async move {
                    let rendered = match (cover, target) {
                        (true, Some((rect, device))) => wall::render_cover(&wp, rect, &device, canvas, want, cache_dir),
                        _ => wall::render(&wp, canvas, want, cache_dir),
                    };
                    if primary
                        && rendered.note.is_none()
                        && rf_win::shellhost::mode::detect() == rf_win::shellhost::ShellMode::Shell
                        && let Some(rgb) = rendered
                            .bitmap
                            .as_deref()
                            .map_or(Some((rendered.background.0, rendered.background.1, rendered.background.2)), |b| rf_win::desktop_colour::average(&b.data))
                        && let Some(dir) = crate::settings::app_dir()
                        && rf_win::desktop_colour::keep(&dir, rgb)
                    {
                        log::info!("desktop: the bare desktop's colour is the wallpaper's now ({})", rf_win::desktop_colour::format(rgb));
                    }
                    let shadows = shadow.then(|| {
                        let grid = rendered.bitmap.as_deref().map_or_else(|| LightGrid::solid(rendered.background), LightGrid::new);
                        PictureShadows::new(grid, areas)
                    });
                    (rendered, shadows)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.wall_busy = false;
                if v.wall_gen == gen_now && v.wall_asked == Some(want) {
                    if let Some(note) = &rendered.note {
                        // (a warning: a reporter's log keeps warnings only, and this line is the whole answer to "my desktop is black")
                        log::warn!("desktop wallpaper: {note}");
                    }
                    let image = rendered.bitmap.as_deref().and_then(to_render_image);
                    if let Some(old) = v.wall.replace(WallImage { image, background: rendered.background, size: want, shadows }) {
                        // the GPU atlas keeps an uploaded image until it is told to let go; the pieces of the old picture go with it
                        let pieces: Vec<_> = v.halos.extract_if(|k, _| k.place.is_some()).filter_map(|(_, h)| h.image).collect();
                        cx.defer(move |cx| pieces.into_iter().chain(old.image).for_each(|i| cx.drop_image(i, None)));
                    }
                } else if v.wall_asked.is_some()
                    && (v.wall_asked.is_some_and(|a| a != want && v.wall.as_ref().is_none_or(|w| w.size != a)) || v.wall_gen != gen_now)
                {
                    // the size (or the setting) changed while this one was being made: the newest is wanted now
                    v.start_wallpaper(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---------- file operations ----------

    /// The Status Center changed: show the newest running operation, and a failure (once) as a notice.
    fn on_ops(&mut self, ops: &Entity<crate::status_center::Ops>, cx: &mut Context<Self>) {
        let g = ops.read(cx).glance();
        let busy = g.running.is_some();
        self.ops_id = ops.read(cx).newest_running().map(|r| r.0);
        self.ops_line = g.running.map(|(title, pct)| match pct {
            Some(p) => format!("{title} {}", crate::i18n::pct(p as f32)),
            None => title,
        });
        self.ops_busy_changed(busy);
        if let Some((id, why)) = g.failed
            && id > self.ops_failure
        {
            self.ops_failure = id;
            self.notice = Some(format!("{}: {why}", t!("İşlem başarısız oldu")));
        }
        cx.notify();
    }

    // ---------- text ----------

    fn wrap_label(&mut self, name: &str, width: f32, one_line_w: f32, limit: usize, frame: &Frame, window: &Window) -> Wrapped {
        let key = WrapKey::new(name, width, one_line_w, frame.font, &frame.family, limit);
        if let Some(l) = self.wrap.get(&key) {
            return l.clone();
        }
        if self.wrap.len() > 4000 {
            self.wrap.clear();
        }
        let ts = window.text_system().clone();
        // The label column's style has not been applied yet when we measure the name.
        let mut style_font = window.text_style().font();
        style_font.family = frame.family.clone();
        style_font.weight = LABEL_WEIGHT;
        let measure = move |s: &str| -> f32 {
            if s.is_empty() {
                return 0.0;
            }
            let run = TextRun { len: s.len(), font: style_font.clone(), color: black(1.0), background_color: None, underline: None, strikethrough: None };
            f32::from(ts.layout_line(s, px(frame.font), &[run], None).width)
        };
        let lines = label::wrap_with_slack(name, width, one_line_w, limit, &measure);
        let width = lines.iter().map(|s| measure(s)).fold(0.0, f32::max);
        let lines = lines.into_iter().map(SharedString::from).collect();
        let wrapped = Wrapped { lines, width };
        self.wrap.insert(key, wrapped.clone());
        wrapped
    }

    /// Only a move or a change to the text box needs another look at the same picture.
    fn update_label_shadows(&mut self, cx: &mut Context<Self>) {
        let Some(shadows) = self.wall.as_mut().and_then(|w| w.shadows.as_mut()) else { return };
        if shadows.pending.is_empty() {
            return;
        }
        // Free placement can leave an arbitrary number of old positions on the same wallpaper.
        if shadows.strengths.len() > self.label_layout.len() * 2 + 128 {
            let visible: std::collections::HashSet<_> = self.label_layout.values().filter_map(|l| l.area).collect();
            shadows.strengths.retain(|area, _| visible.contains(area));
        }
        let pending = std::mem::take(&mut shadows.pending);
        let grid = shadows.grid.clone();
        cx.spawn(async move |this, cx| {
            let (grid, measured) = cx.background_spawn(async move {
                let measured: Vec<_> = pending.into_iter().map(|area| (area, Shadow::for_area(&grid, area))).collect();
                (grid, measured)
            }).await;
            let _ = this.update(cx, |v, cx| {
                if let Some(current) = v.wall.as_mut().and_then(|w| w.shadows.as_mut())
                    && Arc::ptr_eq(&grid, &current.grid)
                {
                    current.strengths.extend(measured);
                    cx.notify();
                }
            });
        }).detach();
    }

    // ---------- drawing ----------

    /// The name's shadow, once its picture is made; asks for it the first time.
    /// `place`: where on the wallpaper it lies, for a name that stands on a piece of it.
    fn halo(&mut self, lines: &Arc<[SharedString]>, line: (u32, u32), place: Option<(u64, (i32, i32))>, frame: &Frame) -> Option<Arc<RenderImage>> {
        let key = label_halo::Key { lines: lines.clone(), family: frame.family.clone(), font: self.map.picture_px(frame.tl.font), line, place };
        let now = self.halo_frame;
        match self.halos.get_mut(&key) {
            Some(h) => {
                h.seen = now;
                h.image.clone()
            }
            None => {
                self.halos.insert(key.clone(), Halo { image: None, seen: now });
                self.halos_wanted.push(key);
                None
            }
        }
    }

    /// Makes the shadows this frame was the first to ask for, and lets go of the ones no name uses any more.
    fn make_halos(&mut self, cx: &mut Context<Self>) {
        let now = self.halo_frame;
        self.halo_frame += 1;
        if self.halos.len() > self.label_layout.len() * 2 + 128 {
            let gone: Vec<_> = self.halos.extract_if(|_, h| h.seen != now).filter_map(|(_, h)| h.image).collect();
            // the GPU atlas keeps an uploaded image until it is told to let go
            cx.defer(move |cx| gone.into_iter().for_each(|i| cx.drop_image(i, None)));
        }
        if self.halos_wanted.is_empty() {
            return;
        }
        let wanted = std::mem::take(&mut self.halos_wanted);
        let grid = self.wall.as_ref().and_then(|w| w.shadows.as_ref()).map(|s| s.grid.clone());
        cx.spawn(async move |this, cx| {
            let made = cx.background_spawn(async move {
                wanted.into_iter().filter_map(|k| Some((label_halo::draw(&k, grid.as_deref()).and_then(|p| to_render_image(&p))?, k))).collect::<Vec<_>>()
            }).await;
            let _ = this.update(cx, |v, cx| {
                for (image, key) in made {
                    if let Some(h) = v.halos.get_mut(&key) {
                        h.image = Some(image);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The picture of a plain folder, or of a shortcut to one, as HyperGlass, when the setting asks for it: `None` = this item is not drawn as glass, `Some(None)` = its
    /// glass is being made. `at`: the icon's place on the canvas.
    fn glass_for(&mut self, it: &DesktopItem, at: (i32, i32), frame: &Frame, cx: &mut Context<Self>) -> Option<Option<Arc<RenderImage>>> {
        let link = !it.is_dir && std::path::Path::new(&it.name).extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !(it.is_dir || link) || it.is_virtual() || !cx.global::<crate::settings::Settings>().hyperglass_icons {
            return None;
        }
        // (a folder with its own icon, a theme's folder picture and an icon pack are the user's choice for this very picture)
        let dir = self.backend.as_ref()?.dir_of(it.origin)?;
        let path = dir.join(&it.name);
        // (a shortcut has no folder attributes of its own; the folder it leads to is looked at by `glass_inside`)
        if !self.images.update(cx, |c, cx| c.plain_folder(&path, it.modified_ms, if link { 0 } else { it.attrs }, cx)) {
            return None;
        }
        let now = self.halo_frame;
        let count = if frame.folder_thumbs && !it.cloud_placeholder { glass_icon::Shape::papers(frame.icon_px, self.map.window_scale) } else { 0 };
        let of = InsideOf { link, modified_ms: it.modified_ms, count, side: frame.icon_px, refreshed: rf_win::thumbs::picture_generation(&dir, &it.name), path };
        let inside = match self.glass_inside.entry(it.id.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                self.inside_wanted.push((it.id.clone(), of.clone()));
                e.insert(GlassInside { asked: of.clone(), since: std::time::Instant::now(), reading: 0, papers: None, seen: now })
            }
        };
        inside.seen = now;
        if inside.asked != of {
            inside.asked = of.clone();
            self.inside_wanted.push((it.id.clone(), of));
        }
        let reading = inside.reading;
        if reading == 0 && inside.since.elapsed() < GLASS_PATIENCE {
            return Some(None);
        }
        // (a shortcut is a folder only once it was found to be one)
        if link && inside.papers.is_none() {
            return None;
        }
        let live = self.cover.is_some() && self.live_active;
        // (the wallpaper is on its way: nothing for a moment, not a yellow folder that turns to glass)
        if !live && self.wall.is_none() {
            return Some(None);
        }
        let wall = self.wall.as_ref().filter(|_| !live).map(|w| (w.image.as_ref().map(|i| i.id), w.background));
        let on_picture = |canvas: i32| (canvas as f32 * self.map.shown).round() as i32;
        let place = GlassPlace {
            wall: wall.and_then(|w| w.0),
            colour: wall.filter(|w| w.0.is_none()).map(|w| w.1),
            at: (on_picture(at.0), on_picture(at.1)),
            side: frame.icon_px,
            inside: reading,
        };
        let icon = self.glass.entry(it.id.clone()).or_insert_with(|| GlassIcon { have: None, asked: GlassPlace { side: 0, ..place.clone() }, seen: now });
        icon.seen = now;
        if icon.asked != place {
            icon.asked = place.clone();
            self.glass_wanted.push((it.id.clone(), place));
        }
        Some(icon.have.clone())
    }

    /// Reads the folders this frame was the first to ask for, one after the other on one worker, and forgets the ones that are gone.
    fn look_inside(&mut self, cx: &mut Context<Self>) {
        let now = self.halo_frame;
        self.glass_inside.retain(|_, g| g.seen == now);
        if self.inside_wanted.is_empty() {
            return;
        }
        let wanted = std::mem::take(&mut self.inside_wanted);
        cx.spawn(async move |this, cx| {
            for (id, of) in wanted {
                let (from, link) = (of.clone(), of.link);
                let papers = cx.background_spawn(async move { glass_inside::look(&from.path, link, from.count, from.side) }).await;
                let here = this.update(cx, |v, cx| {
                    if let Some(g) = v.glass_inside.get_mut(&id).filter(|g| g.asked == of) {
                        g.reading += 1;
                        g.papers = papers.map(Arc::new);
                        cx.notify();
                    }
                });
                if here.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GLASS_PATIENCE).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Makes the glass folders this frame was the first to ask for, and lets go of the ones no item uses any more. Called before
    /// `make_halos`, which ends the frame both count by.
    fn make_glass(&mut self, cx: &mut Context<Self>) {
        let now = self.halo_frame;
        let gone: Vec<_> = self.glass.extract_if(|_, g| g.seen != now).filter_map(|(_, g)| g.have).collect();
        if !gone.is_empty() {
            cx.defer(move |cx| gone.into_iter().for_each(|i| cx.drop_image(i, None)));
        }
        if self.glass_wanted.is_empty() {
            return;
        }
        let wanted: Vec<_> = std::mem::take(&mut self.glass_wanted)
            .into_iter()
            .map(|(id, place)| {
                let papers = self.glass_inside.get(&id).and_then(|g| g.papers.clone()).unwrap_or_default();
                (id, place, papers)
            })
            .collect();
        let wall = self.wall.as_ref().and_then(|w| w.image.clone());
        let scale = self.map.window_scale;
        cx.spawn(async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let picture = wall.as_ref().and_then(|w| Some((w.id, w.as_bytes(0)?, w.size(0))));
                    let mut shape: Option<(u32, glass_icon::Shape)> = None;
                    let mut made = Vec::with_capacity(wanted.len());
                    for (id, place, papers) in wanted {
                        // (all the icons of a desktop have one size)
                        if shape.as_ref().is_none_or(|(side, _)| *side != place.side) {
                            shape = Some((place.side, glass_icon::Shape::new(place.side, scale)));
                        }
                        let Some((_, shape)) = &shape else { continue };
                        let behind = match (picture.filter(|p| Some(p.0) == place.wall), place.colour) {
                            (Some((_, data, size)), _) => Behind::Picture { data, width: size.width.0 as u32, height: size.height.0 as u32, at: place.at },
                            (None, Some(colour)) => Behind::Colour(colour),
                            (None, None) => Behind::Unseen,
                        };
                        if let Some(image) = to_render_image(&glass_icon::draw(shape, behind, &papers)) {
                            made.push((id, place, image));
                        }
                    }
                    made
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                let mut old = Vec::new();
                for (id, place, image) in made {
                    match v.glass.get_mut(&id) {
                        // (moved again, or gone, while it was being made)
                        Some(g) if g.asked == place => old.extend(g.have.replace(image)),
                        _ => {}
                    }
                }
                cx.defer(move |cx| old.into_iter().for_each(|i| cx.drop_image(i, None)));
                cx.notify();
            });
        })
        .detach();
    }

    /// The names that keep to their own cell in this frame, because the extra room of a one-line name would run into a neighbour's.
    fn crowded_names(&mut self, order: &[(usize, DesktopItem)], frame: &Frame, window: &Window) -> BTreeSet<ItemId> {
        let tl = frame.tl;
        let (text_w, one_line_w) = self.name_room(&tl);
        let unit = self.map.unit();
        let mut spread = Vec::with_capacity(order.len());
        let mut ids = Vec::with_capacity(order.len());
        for (_, it) in order {
            let Some(cell) = self.cell_rect_of(&it.id) else { continue };
            let name = self.shown_name(it, frame.show_ext);
            let width = self.wrap_label(&name, text_w, one_line_w, label::NORMAL_LINES, frame, window).width / unit;
            spread.push(label::Spread { middle: (cell.left + cell.right) as f32 / 2.0, top: cell.top as f32, width });
            ids.push(&it.id);
        }
        // (the gap two names of the normal width have between them in neighbouring cells)
        let gap = (2 * (tl.text_pad + tl.margin)) as f32;
        let crowded = label::crowded(&spread, tl.text_w() as f32, (tl.line_h * label::NORMAL_LINES as u32) as f32, gap);
        ids.into_iter().zip(crowded).filter(|(_, c)| *c).map(|(id, _)| id.clone()).collect()
    }

    /// The width of a line of a name, and of one that stands alone on its line. The second may run a few pixels into the tile's side
    /// room and the cell's margin (`label::wrap_with_slack`); it is drawn centred and unwrapped, so it stands out a little on both sides.
    fn name_room(&self, tl: &TileLayout) -> (f32, f32) {
        let text_w = self.map.len(tl.text_w() as f32);
        (text_w, text_w + self.map.len((4 * (tl.text_pad + tl.margin)) as f32))
    }

    /// The stand-in shadow and the white letters share the same text and centring on every line.
    fn label_line(text: &SharedString, w: f32, h: f32, frame: &Frame, copy: Option<f32>) -> Div {
        let one = || div().absolute().w(px(w)).h(px(h)).flex().justify_center().whitespace_nowrap().text_size(px(frame.font)).line_height(px(h)).child(text.clone());
        let mut line = div().relative().w(px(w)).h(px(h));
        if let (Some(dy), Some(copy)) = (frame.drop_y, copy) {
            line = line.child(one().left(px(0.)).top(px(dy)).text_color(black(copy)));
        }
        line.child(one().left(px(0.)).top(px(0.)).text_color(white(label_shadow::TEXT_ALPHA)))
    }

    fn icon_for(&mut self, it: &DesktopItem, frame: &Frame, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let b = self.backend.clone()?;
        let px = frame.icon_px;
        match it.origin {
            Origin::Virtual(k) => {
                // The Recycle Bin has a picture for full and one for empty: the state is part of the key, so the shell is asked again
                // when it changes, and the old picture stays up until the new one has come (no flash of the stand-in).
                let state = it.recycle_full.map_or(0u8, |full| if full { 2 } else { 1 });
                let got = self.images.update(cx, |c, cx| c.shell_icon_state(&k.parsing_name(), px, state, Some(px), cx));
                match got {
                    Some(img) => {
                        self.last_virtual.insert(k, img.clone());
                        Some(img)
                    }
                    None => self.last_virtual.get(&k).cloned(),
                }
            }
            o => {
                let dir = b.dir_of(o)?;
                let e = Entry::new(&it.name, if it.is_dir { EntryKind::Dir } else { EntryKind::File }, it.size, it.modified_ms, 0, it.attrs);
                // an online-only file is shown by its icon, never read for a thumbnail (that would download it)
                let thumbs = if it.is_dir { frame.folder_thumbs } else { frame.thumbs };
                self.images.update(cx, |c, cx| {
                    if thumbs && !it.cloud_placeholder {
                        // Even a small preview shows the same folder pictures. Fit the shell's answer on the worker.
                        c.thumbnail_fit(&dir, &e, frame.tl.icon, px, cx).or_else(|| c.file_placeholder(&dir, &e, px, false, cx))
                    } else {
                        // The list's 32 px icon was stretched even at 100 % (a medium desktop icon is 48 px).
                        c.icon_sized(&dir, &e, px, cx)
                    }
                })
            }
        }
    }

    fn fallback_icon(it: &DesktopItem, size: f32, dark: bool) -> AnyElement {
        match it.origin {
            // (only drawn until the shell's own picture, which tells full from empty, has arrived)
            Origin::Virtual(VirtualKind::RecycleBin) => Icon::new(L::Trash).size(px(size)).text_color(white(0.9)).into_any_element(),
            Origin::Virtual(VirtualKind::ThisPc) => Icon::new(L::Monitor).size(px(size)).text_color(white(0.9)).into_any_element(),
            Origin::Virtual(VirtualKind::Network) => Icon::new(L::Network).size(px(size)).text_color(white(0.9)).into_any_element(),
            Origin::Virtual(VirtualKind::UserFiles) => Icon::new(L::User).size(px(size)).text_color(white(0.9)).into_any_element(),
            Origin::Virtual(VirtualKind::ControlPanel) => Icon::new(L::Settings).size(px(size)).text_color(white(0.9)).into_any_element(),
            _ => {
                let e = Entry::new(&it.name, if it.is_dir { EntryKind::Dir } else { EntryKind::File }, it.size, it.modified_ms, 0, it.attrs);
                let cat = icons::category(&e);
                Icon::new(icons::icon_for(cat)).size(px(size * 0.7)).text_color(theme::kind_color(cat, dark)).into_any_element()
            }
        }
    }

    /// One tile. `shift`: canvas pixels to move it by (a dragged ghost).
    #[allow(clippy::too_many_arguments)]
    fn tile(&mut self, ix: usize, it: &DesktopItem, cell: Rect, shift: (i32, i32), look: Look, drop_target: bool, frame: &Frame, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let ghost = look == Look::Ghost;
        let tl = frame.tl;
        let p = &frame.p;
        let selected = self.sel.is_selected(&it.id) && !ghost;
        let renaming = self.renaming.as_ref().filter(|r| r.id == it.id).map(|r| r.input.clone());
        let name = self.shown_name(it, frame.show_ext);
        let (text_w, one_line_w) = self.name_room(&tl);
        let one_line_w = if frame.crowded.contains(&it.id) { text_w } else { one_line_w };
        let limit = if self.expanded.as_ref() == Some(&it.id) { label::FOCUSED_LINES } else { label::NORMAL_LINES };
        let lines = if renaming.is_some() { None } else { Some(self.wrap_label(&name, text_w, one_line_w, limit, frame, window)) };
        let nlines = lines.as_ref().map_or(label::NORMAL_LINES, |l| l.lines.len());
        let bounds = tl.bounds(cell, nlines, frame.work);
        // The moving copy keeps the original's shadow until the icon lands.
        let area = frame.drop_y.and(lines.as_ref()).map(|l| {
            let width = (l.width / self.map.unit()).ceil() as u32;
            let left = bounds.rect.left + (tl.tile_w as i32 - width as i32) / 2;
            let top = bounds.rect.top + bounds.label_y as i32;
            let text = Rect::from_size(left, top, width, tl.line_h * nlines as u32);
            Area { canvas: self.map.canvas, text, font: tl.font }
        });
        let previous = self.label_layout.insert(it.id.clone(), LabelLayout { hit: bounds.hit, area });
        let r = bounds.rect.offset(shift.0, shift.1);
        let (x, y, w, h) = self.map.rect(r);
        let (icon_x, icon_y) = (tl.icon_at().0, bounds.icon_y);
        let icon_l = frame.icon_px as f32 / self.map.window_scale;

        let glass = self.glass_for(it, (bounds.rect.left + icon_x as i32, bounds.rect.top + icon_y as i32), frame, cx);
        let waits_for_glass = matches!(glass, Some(None));
        let image = match glass {
            Some(image) => image,
            None => self.icon_for(it, frame, cx),
        };
        if let (true, Some(im)) = (ghost, &image) {
            // (a one-line name may stand out on both sides, as `one_line_w` lets it)
            let out = 2 * (tl.text_pad + tl.margin);
            let name = super::drag_picture::Name {
                lines: lines.as_ref().map(|l| l.lines.iter().cloned().collect()).unwrap_or_default(),
                family: frame.family.clone(),
                font: tl.font,
                at: (bounds.rect.left + tl.text_pad as i32 - out as i32, bounds.rect.top + bounds.label_y as i32),
                line: (tl.text_w() + 2 * out, tl.line_h),
            };
            self.drag_icons.push(super::drag_picture::Shown {
                image: im.clone(),
                at: (bounds.rect.left + icon_x as i32, bounds.rect.top + icon_y as i32),
                side: frame.icon_px,
                name,
            });
        }
        let visual: AnyElement = match image {
            Some(im) => img(im).size(px(icon_l)).object_fit(ObjectFit::Contain).into_any_element(),
            // (a moment without a picture, not a stand-in that flashes)
            None if waits_for_glass => div().size(px(icon_l)).into_any_element(),
            None => {
                crate::shell::timing::icon_pending(&it.name);
                Self::fallback_icon(it, icon_l, p.dark)
            }
        };
        let label_top = self.map.len(bounds.label_y as f32);
        let label: AnyElement = match (&renaming, &lines) {
            // The name wraps in the box under the icon and the box grows down with it (FOCUSED_LINES at most), drawn over the tiles
            // below so that nothing moves, as Explorer's desktop and the Grid Tiles view do it.
            (Some(inp), _) => {
                let line = px(self.map.len(tl.line_h as f32));
                let box_el = rename_frame(p.card_bg, p.accent)
                    .font_family(frame.family.clone())
                    .absolute()
                    .left(px(self.map.len(tl.text_pad as f32 / 2.0)))
                    .top(px(label_top - 2.0))
                    .w(px(w - self.map.len(tl.text_pad as f32)))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(rf_ui::input::Textarea::rename(inp, crate::text_menu::show_at, RenameSize::caption(), Some(line), px(0.)).ink(p.text));
                deferred(box_el).with_priority(1).into_any_element()
            }
            (None, Some(l)) => {
                let lh = self.map.len(tl.line_h as f32);
                let shadow = area.map_or(Shadow::FIXED, |area| {
                    PictureShadows::lookup(self.wall.as_mut().and_then(|w| w.shadows.as_mut()), area, previous.and_then(|l| l.area))
                });
                let strength = if selected || drop_target { shadow.selected } else { shadow.normal };
                let mut col = div()
                    .font_family(frame.family.clone())
                    .font_weight(LABEL_WEIGHT)
                    .absolute()
                    .left(px(self.map.len(tl.text_pad as f32)))
                    .top(px(label_top))
                    .w(px(text_w))
                    .h(px(lh * nlines as f32))
                    .flex()
                    .flex_col()
                    // (a press on the name, for the slow second click that renames: the tile's own handler runs after this one)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.label_hit = true));
                // (as wide as a one-line name may stand out on both sides, as `name_room` lets it)
                let out = 2 * (tl.text_pad + tl.margin);
                let line = (self.map.picture_px(tl.text_w() + 2 * out), self.map.picture_px(tl.line_h));
                // A piece of the wallpaper fits one place, and would hide the fill of a selected icon.
                let place = if selected || drop_target || ghost || (self.cover.is_some() && self.live_active) { None } else {
                    self.wall.as_ref().and_then(|w| w.shadows.as_ref()).map(|s| {
                        let room = label_halo::room(self.map.picture_px(tl.font)) as i32;
                        let on_picture = |canvas: i32| (canvas as f32 * self.map.shown).round() as i32 - room;
                        (s.grid.id, (on_picture(bounds.rect.left + tl.text_pad as i32 - out as i32), on_picture(bounds.rect.top + bounds.label_y as i32)))
                    })
                };
                let halo = frame.drop_y.and_then(|_| self.halo(&l.lines, line, place, frame));
                let copy = halo.is_none().then_some(strength.copy);
                let opacity = if place.is_some() { 1.0 } else { label_halo::opacity(strength.glow) };
                if let Some(im) = halo {
                    let logical = |physical: u32| physical as f32 / self.map.window_scale;
                    let room = logical(label_halo::room(self.map.picture_px(tl.font)));
                    let size = im.size(0);
                    col = col.child(
                        img(im)
                            .absolute()
                            .left(px(-self.map.len(out as f32) - room))
                            .top(px(-room))
                            .w(px(logical(size.width.0 as u32)))
                            .h(px(logical(size.height.0 as u32)))
                            .object_fit(ObjectFit::Fill)
                            .opacity(opacity),
                    );
                }
                for line in l.lines.iter() {
                    col = col.child(Self::label_line(line, text_w, lh, frame, copy));
                }
                col.into_any_element()
            }
            _ => div().into_any_element(),
        };

        // A shortcut looks like what it points at, so a copy of a file and a shortcut to it cannot be told apart: its picture gets
        // the small arrow badge Windows draws (our own drawing, over the icon's lower left corner).
        let badge: Option<AnyElement> = names::arrow(&it.name, it.is_virtual(), it.is_dir,
            cx.global::<crate::settings::Settings>().desktop_hide_arrows || crate::settings::shortcut_arrows_hidden()).then(|| {
            let side = (icon_l * 0.34).max(10.0);
            div()
                .absolute()
                .left(px(self.map.len(icon_x as f32) + icon_l * 0.03))
                .top(px(self.map.len(icon_y as f32) + icon_l - side - icon_l * 0.03))
                .size(px(side))
                .rounded(px(side * 0.2))
                .bg(white(0.97))
                .border_1()
                .border_color(black(0.35))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(L::ArrowUpRight).size(px(side * 0.78)).text_color(hsla(0.58, 0.85, 0.40, 1.0)))
                .into_any_element()
        });
        let id = it.id.clone();
        let radius = px(self.map.len(6.0 * self.scale_percent() as f32 / 100.0).max(3.0));
        let sel_bg = Hsla { a: label_shadow::SELECTION_ALPHA, ..p.accent };
        // (an item that was cut is faded until it is pasted, as in the file list and on Explorer's desktop)
        let dimmed = it.dimmed || (crate::cut_marks::any() && self.path_of(&it.id).is_some_and(|path| crate::cut_marks::is_cut(&path)));
        let base_opacity = if dimmed || look != Look::Normal {
            match look { Look::Ghost => 0.6, Look::Faded => 0.35, Look::Normal => 0.6 }
        } else {
            1.0
        };
        let tile_opacity = base_opacity * self.icon_opacity;
        let mut el = div()
            .id(("dtile", ix + if ghost { 100_000 } else { 0 }))
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .rounded(radius)
            .border_1()
            .border_color(transparent_black())
            .when(tile_opacity < 1.0, |d| d.opacity(tile_opacity))
            // (no accent bar at the left edge here: that is the file list's mark; on the desktop a selected icon has the quiet fill
            // and outline only, as on Explorer's desktop)
            .when(selected, |d| d.bg(sel_bg).border_color(p.selection_border))
            .when(drop_target, |d| d.bg(Hsla { a: 0.45, ..p.accent }).border_color(p.accent))
            .when(!selected && !ghost && !drop_target && tile_opacity > 0.0, |d| d.hover(|s| s.bg(white(0.10))))
            .child(div().absolute().left(px(self.map.len(icon_x as f32))).top(px(self.map.len(icon_y as f32))).size(px(icon_l)).flex().items_center().justify_center().child(visual))
            .children(badge)
            .child(label);
        if !ghost {
            let accepts = self.accepts_of_item(it);
            let takes = self.takes_files(it, accepts);
            let (id1, id2) = (id.clone(), id.clone());
            el = el
                .when(nlines > label::NORMAL_LINES, |d| d.block_mouse_except_scroll())
                // (the hand says that one click opens it, as in the file list: issue 5013)
                .when(super::input::opens_on_single_click(cx.global::<crate::settings::Settings>().single_click, it.is_dir), |d| d.cursor_pointer())
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.on_tile_down(&id1, ev, window, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |this, _: &MouseDownEvent, window, cx| this.on_tile_right(&id2, window, cx)));
            // (a folder that would refuse the files is not lit as a target: the drop falls through to the desktop's own decision, which
            // says why)
            if takes {
                let (acc, id3) = (p.accent, id.clone());
                el = el
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(Hsla { a: 0.45, ..acc }).border_color(acc))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| this.on_external_drop_on_tile(&id3, paths, window, cx)));
            } else if nlines > label::NORMAL_LINES {
                // The extended label hides the tile under it and the canvas's own drop handler.
                el = el.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.on_external_drop_background(paths, window, cx)));
            }
        }
        el.into_any_element()
    }

    /// Whether files dropped on this item would be taken by it (so that it is lit while they are over it).
    fn takes_files(&self, it: &DesktopItem, accepts: Accepts) -> bool {
        match accepts {
            Accepts::Nothing => false,
            Accepts::Program => true,
            Accepts::Folder | Accepts::RecycleBin => !self.read_only() && it.origin != Origin::Public,
        }
    }

    /// Cover mode: the click areas of the icons, in client pixels (the canvas is shown 1:1), told to the window whenever they change, so
    /// that a press on an icon activates the window and a press on empty space does not (see `rf_core::desktop::cover::activation`).
    fn tell_window_where_the_icons_are(&mut self) {
        let Some(hwnd) = self.cover.filter(|h| *h != 0) else { return };
        let hits: Vec<Rect> = self.placed.iter().map(|p| p.hit).collect();
        if hits != self.hot_sent {
            rf_win::desktop::cover::set_hot_regions(hwnd, &hits);
            self.hot_sent = hits;
        }
    }

    /// Cover mode has no status strip: what it would say (a refused change, a running operation, a layout file that was not used)
    /// floats over the desktop, low and in the middle, and goes when there is nothing to say.
    fn cover_notice(&self, p: &Palette) -> Option<AnyElement> {
        self.cover?;
        let (text, color) = match (&self.notice, &self.ops_line, &self.load_note) {
            (Some(n), _, _) => (n.clone(), p.danger),
            (None, Some(o), _) => (o.clone(), p.accent),
            (None, None, Some(l)) => (l.clone(), p.text_secondary),
            _ => return None,
        };
        let (w, _) = self.map.shown_size();
        let work = self.backend.as_ref().and_then(|b| b.specs.get(b.canvas)).map(|s| s.work);
        Some(
            div()
                .absolute()
                .left(px(0.))
                .top(px(self.map.note_top(work)))
                .w(px(w))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded(px(6.))
                        .bg(black(0.62))
                        .text_xs()
                        .text_color(color)
                        .child(text)
                        .children(self.ops_cancel(white(0.14), white(1.0)).filter(|_| self.notice.is_none())),
                )
                .into_any_element(),
        )
    }

    /// "Cancel" beside the running operation (issue 9393): an operation started on the desktop is in no window's Status Center, so a
    /// long one could not be stopped at all.
    fn ops_cancel(&self, fill: Hsla, text: Hsla) -> Option<AnyElement> {
        let id = self.ops_id?;
        Some(
            div()
                .id("desktop-op-cancel")
                .flex_shrink_0()
                .px_2()
                .rounded(px(4.))
                .bg(fill)
                .text_color(text)
                .cursor_pointer()
                // (a press on the desktop's empty place would begin a selection)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    if let Some(ops) = cx.try_global::<crate::status_center::OpsGlobal>().map(|g| g.0.clone()) {
                        ops.update(cx, |o, cx| o.cancel_op(id, cx));
                    }
                })
                .child(t!("İptal"))
                .into_any_element(),
        )
    }

    /// Reuse the exact bounds from painting, including a name that opened above its icon.
    fn refresh_hits(&mut self) {
        for item in &mut self.placed {
            if let Some(label) = self.label_layout.get(&item.id) {
                item.hit = label.hit;
            }
        }
    }

    pub(super) fn accepts_of_item(&self, it: &DesktopItem) -> Accepts {
        let program = !it.is_dir && drop::is_program_name(&it.name);
        drop::accepts_of(it.is_dir, program, matches!(it.origin, Origin::Virtual(VirtualKind::RecycleBin)), it.is_virtual())
    }

    /// The items that are on another display than the one drawn (they are not in the window and not in its count).
    fn on_other_display(&self) -> usize {
        let Some(b) = &self.backend else { return 0 };
        self.items.iter().filter(|it| self.resolved.placed.get(&it.id).is_some_and(|p| p.monitor != b.canvas)).count()
    }

    fn status(&self, p: &Palette, scaled: Option<u32>) -> Div {
        // (every piece may be cut with an ellipsis: on a narrow window the strip must not run over its edge)
        let piece = |text: String, color: Hsla| div().min_w_0().truncate().text_color(color).child(text);
        let mut bar = div().w_full().h(px(STATUS_H)).flex_shrink_0().px_3().flex().items_center().gap_4().bg(p.card_bg).border_t_1().border_color(p.divider).text_xs().text_color(p.text_secondary);
        if self.backend.is_none() {
            return bar.child(piece(t!("Yükleniyor…").to_string(), p.text_secondary));
        }
        if self.read_only() {
            bar = bar.child(div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).text_color(p.accent).child(t!("Salt okunur önizleme")));
        } else if self.backend.as_ref().is_some_and(|b| b.is_scratch()) {
            bar = bar.child(div().flex_shrink_0().text_color(p.accent).child(t!("Deneme klasörü masaüstü yerine geçiyor")));
        }
        if let Some(n) = &self.notice {
            bar = bar.child(piece(n.clone(), p.danger));
        }
        if let Some(l) = &self.ops_line {
            bar = bar.child(piece(l.clone(), p.accent)).children(self.ops_cancel(p.divider, p.text));
        }
        if let Some(n) = &self.load_note {
            bar = bar.child(piece(n.clone(), p.text_secondary));
        }
        if let Some(pct) = scaled {
            bar = bar.child(piece(t!("Masaüstü pencereye sığsın diye %{n} ölçeğinde gösteriliyor").replace("{n}", &pct.to_string()), p.text_secondary));
        }
        if self.wall_src.as_ref().is_some_and(|w| w.position == Position::Span) {
            bar = bar.child(piece(t!("Yayılmış duvar kâğıdı: önizleme resmin tamamını bu tek ekrana sığdırır").to_string(), p.text_secondary));
        }
        let other = self.on_other_display();
        if other > 0 {
            bar = bar.child(piece(crate::organizer::plural(other, t!("Diğer ekranda 1 öğe var"), t!("Diğer ekranda {n} öğe var")), p.text_secondary));
        }
        let n = self.sel.selected.len();
        bar.child(div().flex_1()).child(div().flex_shrink_0().child(if n > 0 { crate::i18n::items_selected(n) } else { crate::i18n::items(self.placed.len()) }))
    }
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        crate::shell::timing::mark("desktop: first render");
        if !std::mem::replace(&mut self.focused_once, true) {
            window.focus(&self.focus, cx);
            cx.on_focus(&self.focus, window, |_, _, cx| cx.notify()).detach();
            cx.on_blur(&self.focus, window, |_, _, cx| cx.notify()).detach();
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    // (the bin may have been emptied elsewhere meanwhile, as in the main window: issue 7819)
                    crate::undo::forget_emptied(cx);
                } else {
                    this.on_window_deactivated(window, cx);
                }
                cx.notify();
            })
            .detach();
        }
        // the item being renamed is gone (deleted, or renamed by another program): its box is not in the frame any more, so GPUI has
        // taken the keyboard away from it, and nothing would work until a click
        if self.renaming.as_ref().is_some_and(|r| !self.by_id.contains_key(&r.id)) {
            self.cancel_rename(window, cx);
        }
        // a new folder or file was asked for: its rename box opens as soon as the model shows it (this needs a window)
        if let Some((id, since)) = self.want_rename.clone() {
            if since.elapsed() > Duration::from_secs(5) {
                self.want_rename = None;
            } else if self.by_id.contains_key(&id) {
                self.want_rename = None;
                self.sel.only(&id);
                self.begin_rename_of(&id, window, cx);
            }
        }

        let vp = window.viewport_size();
        let (vw, vh) = (f32::from(vp.width), (f32::from(vp.height) - self.status_h()).max(1.0));
        let canvas_px = self.canvas_size();
        // cover mode: the window is the monitor less one pixel row, and the canvas is the whole monitor: shown 1:1, never scaled by that row
        self.map = if self.cover.is_some() { Mapping::full(canvas_px, window.scale_factor()) } else { Mapping::new(canvas_px, (vw, vh), window.scale_factor()) };
        let (sw, sh) = self.map.shown_size();
        let (show_ext, thumbs, folder_thumbs, radius) = {
            let settings = cx.global::<crate::settings::Settings>();
            (settings.show_extensions, settings.show_thumbnails, settings.thumbnails_for(true), f32::from(settings.desktop_corner_radius))
        };
        self.sync_snow(cx);
        let live_wallpaper = self.cover.is_some() && self.live_active;
        if live_wallpaper {
            self.drop_wallpaper(cx);
        } else {
            // the wallpaper is made for the physical size it is shown at
            let want = Size::new((sw * window.scale_factor()).round().max(1.0) as u32, (sh * window.scale_factor()).round().max(1.0) as u32);
            self.want_wallpaper(want, cx);
        }

        self.expanded = if window.is_window_active() && self.focus.is_focused(window) && self.renaming.is_none() {
            self.sel.focused_selection().cloned()
        } else {
            None
        };
        let mut frame = match (self.tl, self.backend.as_ref()) {
            (Some(tl), Some(b)) => {
                let family = cx.global::<crate::settings::InterfaceFont>().0.clone();
                let drop_y = label_shadow::drop_offset(b.label_shadow, self.map.window_scale);
                let work = b.specs.get(b.canvas).map_or(Rect::from_size(0, 0, canvas_px.w, canvas_px.h), |s| s.work);
                Some(Frame { p, tl, work, show_ext, thumbs, folder_thumbs, drop_y, font: self.map.len(tl.font as f32), family, icon_px: self.map.picture_px(tl.icon), crowded: BTreeSet::new() })
            }
            _ => None,
        };

        // the wallpaper, or the background colour until it is there (omitted while live wallpaper apps draw behind the transparent cover)
        let bg = self.wall.as_ref().map(|w| w.background).or(self.wall_src.as_ref().map(|w| w.background)).unwrap_or(Rgb(32, 32, 32));
        // Rounded corners, when the setting asks for them, with black behind them: all four, also where two monitors meet (the
        // user's choice). The radius is in logical px, so it looks the same on every monitor's scale. The bottom pixel row is not
        // this window's (`cover::geometry`); the black under the bottom corners there is `rf_win::desktop::cornerpatch`.
        let wallpaper: Option<AnyElement> = (!live_wallpaper).then(|| match self.wall.as_ref().and_then(|w| w.image.as_ref()) {
            Some(image) => img(image.clone()).absolute().left(px(0.)).top(px(0.)).w(px(sw)).h(px(sh)).object_fit(ObjectFit::Fill).rounded(px(radius)).into_any_element(),
            None => div().absolute().left(px(0.)).top(px(0.)).w(px(sw)).h(px(sh)).bg(rgb_of(bg)).rounded(px(radius)).into_any_element(),
        });
        // the season's falling snow, over the wallpaper and under the icons; the time is the view's own clock, so the
        // flakes are where they should be after a pause instead of jumping
        let snow: Option<AnyElement> = crate::seasonal::desktop_snow_on(cx)
            .then(|| crate::seasonal::falling_snow(cx.global::<crate::settings::Settings>().snow(), self.boot.elapsed().as_secs_f64()));
        self.snow_drawn = Instant::now();
        // (not while a full-screen program covers it: the timer draws again once it is gone)
        if snow.is_some() && !self.snow_covered && cx.global::<crate::settings::Settings>().seasonal_snow_smooth {
            window.request_animation_frame();
        }
        // (what shows behind a rounded corner: black, as a screen's own corner would be)
        let behind = (!live_wallpaper && radius > 0.0).then(|| div().absolute().left(px(0.)).top(px(0.)).w(px(sw)).h(px(sh)).bg(gpui::black()));

        let mut tiles: Vec<AnyElement> = Vec::new();
        let mut front = None;
        let mut ghosts: Vec<AnyElement> = Vec::new();
        let mut outline: Option<AnyElement> = None;
        // (the landing box's place for this frame: x, y, width, height in the window, and its colour)
        let mut land_at: Option<(f32, f32, f32, f32, Hsla)> = None;
        let align = self.store.get().align_to_grid;
        let order: Vec<(usize, DesktopItem)> = self.placed.iter().filter_map(|pl| self.by_id.get(&pl.id).map(|i| (*i, self.items[*i].clone()))).collect();
        if let Some(frame) = &mut frame {
            frame.crowded = self.crowded_names(&order, frame, window);
        }
        if let Some(frame) = &frame {
            let dragging: BTreeSet<ItemId> = self.drag.as_ref().map(|d| d.ids.iter().cloned().collect()).unwrap_or_default();
            // (an item is lit only when dropping on it would hand it the files; files dragged in from other programs light the tile they
            // are over through GPUI's own drag-over style, which clears itself when they leave)
            let ro = self.read_only();
            let hot: Option<ItemId> = self.drag.as_ref().and_then(|d| d.over.as_ref().filter(|o| drop::lights_up(&d.ids, o, d.files, ro)).map(|o| o.id.clone()));
            crate::shell::timing::frame_begin();
            self.drag_icons.clear();
            for (ix, it) in &order {
                let Some(cell) = self.cell_rect_of(&it.id) else { continue };
                let at_rest = !dragging.contains(&it.id);
                let look = if at_rest { Look::Normal } else { Look::Faded };
                let tile = self.tile(*ix, it, cell, (0, 0), look, hot.as_ref() == Some(&it.id), frame, window, cx);
                if self.expanded.as_ref() == Some(&it.id) {
                    front = Some(tile);
                } else {
                    tiles.push(tile);
                }
                if let (false, Some(d)) = (at_rest, self.drag.as_ref()) {
                    let delta = (d.cur.0 - d.start.0, d.cur.1 - d.start.1);
                    ghosts.push(self.tile(*ix, it, cell, delta, Look::Ghost, false, frame, window, cx));
                }
            }
            crate::shell::timing::frame_done(order.len());
            self.update_label_shadows(cx);
            self.look_inside(cx);
            self.make_glass(cx);
            self.make_halos(cx);
            // where the grabbed icon would land, outlined, unless the pointer is over something that takes the files
            if let (Some(d), Some(g)) = (self.drag.as_ref(), self.grid.as_ref())
                && let Some(cell) = self.cell_rect_of(&d.grabbed)
                && matches!(drop::decide_icons(&d.ids, &Where { over: d.over.as_ref(), cell: Some(Cell::new(0, 0)) }, d.files, ro), DropAction::MoveIcons { .. })
                && self.map.contains(d.cur)
                // (with auto arrange on an icon does not land where it is put down)
                && !self.store.get().auto_arrange
            {
                let delta = (d.cur.0 - d.start.0, d.cur.1 - d.start.1);
                let (cell_c, _, _) = g.snap(cell.left + delta.0, cell.top + delta.1, align).unwrap_or((Cell::new(0, 0), 0, 0));
                let target = if align { g.cell_rect(cell_c) } else { Rect::from_size(cell.left + delta.0, cell.top + delta.1, g.metrics.pitch_x, g.metrics.pitch_y) };
                let (x, y, w, h) = self.map.rect(target);
                land_at = Some((x, y, w, h, frame.p.accent));
            }
        }
        // Where the grabbed icon would land: a soft fill with no outline, and one box that glides from cell to cell instead of
        // vanishing here and appearing there. With the icons off the grid it stays under the pointer (nothing to glide between), and
        // with the app's animations off it steps.
        match land_at {
            Some((x, y, w, h, accent)) => {
                let now = Instant::now();
                let dur = if align && crate::settings::animations() { LANDING_MS } else { 0.0 };
                let land = self.landing.get_or_insert(Landing { from: (x, y), to: (x, y), started: now });
                land.head_for((x, y), now, dur);
                let ((bx, by), moving) = land.at(now, dur);
                if moving {
                    window.request_animation_frame();
                }
                outline = Some(div().absolute().left(px(bx)).top(px(by)).w(px(w)).h(px(h)).rounded(px(6.)).bg(Hsla { a: 0.22, ..accent }).into_any_element());
            }
            None => self.landing = None,
        }

        self.refresh_hits();
        self.tell_window_where_the_icons_are();

        // the rubber band, and its fade after the button comes up: rounded corners, the accent as border and at 0.3 as fill,
        // as KDE Plasma's desktop selection rectangle is drawn; the fade asks for frames only while it lasts
        let band: Option<AnyElement> = {
            let live = self.band.as_ref().map(|b| (rect_of(b.start, b.cur), 1.0));
            let fading = match (&self.band_fade, live.is_none()) {
                (Some(f), true) => {
                    let left = band_fade_left(f.started.elapsed().as_secs_f32() * 1000.0, f32::from(crate::settings::selection_fade_ms(cx.global::<crate::settings::Settings>())));
                    if left > 0.0 {
                        window.request_animation_frame();
                        Some((f.rect, left))
                    } else {
                        self.band_fade = None;
                        None
                    }
                }
                _ => None,
            };
            live.or(fading).and_then(|(r, left)| {
                if r.width() < 3 && r.height() < 3 {
                    return None;
                }
                let (x, y, w, h) = self.map.rect(r);
                Some(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(band_radius(w, h)))
                        .bg(Hsla { a: 0.3 * left, ..p.accent })
                        .border_1()
                        .border_color(Hsla { a: 0.85 * left, ..p.accent })
                        .into_any_element(),
                )
            })
        };

        // window-level mouse listeners: a drag or a rubber band goes on while the pointer is outside the window (the window holds the
        // mouse from the press), which element listeners would not hear
        let this = cx.entity();
        let events = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let t = this.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        t.update(cx, |v, cx| v.on_pointer_move(ev, window, cx));
                    }
                });
                let t = this.clone();
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                        t.update(cx, |v, cx| v.on_pointer_up(ev, window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();

        // while the desktop is being read, and when there is nothing on it, the canvas says so
        let note_over_canvas: Option<AnyElement> = match (&self.backend, self.items.is_empty()) {
            (None, _) => Some(t!("Yükleniyor…")),
            // (an empty desktop that is the real one says nothing: the wallpaper is the whole picture)
            (Some(_), true) if self.load_note.is_none() && self.cover.is_none() => Some(t!("Bu masaüstünde öğe yok")),
            _ => None,
        }
        .map(|text| div().absolute().left(px(0.)).top(px(0.)).w(px(sw)).h(px(sh)).flex().items_center().justify_center().text_color(white(0.85)).child(text).into_any_element());
        let scaled = self.map.scaled_down().then(|| self.map.percent());
        let area = div()
            .id("desktop-canvas")
            .relative()
            .w_full()
            .h(px(vh))
            .flex_shrink_0()
            .overflow_hidden();
        let area = if live_wallpaper { area } else { area.bg(p.card_bg) };
        let area = area
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| this.on_background_down(ev, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, window, cx| this.on_background_right(window, cx)))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| this.on_wheel(ev, cx)))
            .on_drag_move::<ExternalPaths>(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, _, cx| this.on_external_move(ev, cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.on_external_drop_background(paths, window, cx)))
            .child(events)
            .children(behind)
            .children(wallpaper)
            .children(snow)
            .children(tiles)
            .children(front)
            .children(outline)
            .children(ghosts)
            .children(band)
            .children(note_over_canvas)
            .children(self.cover_notice(&p));

        let root = div()
            .id("desktop-view")
            .key_context(KeyContext::parse(super::CTX).unwrap_or_default())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .text_color(p.text);
        let root = self.bind_actions(root, cx).child(area);
        let root = if self.cover.is_some() { root } else { root.child(self.status(&p, scaled)) };
        // A dialog of ours that this window asked for stands last over all else. The prompt
        // store and the conflict store only hold the dialog. The asking window has to draw
        // it. The main window did and the desktop did not. Its dialogs took the keyboard
        // and were never seen. A desktop move that met the same name waited the same way.
        root.children(crate::prompt::current(window, cx)).children(crate::conflict_dialog::current(window, cx))
    }
}

impl Drop for DesktopView {
    fn drop(&mut self) {
        // the last half second of arranging is not lost by closing the window
        self.save_now();
    }
}

#[cfg(test)]
mod label_tests {
    use super::super::label_shadow::Strength;
    use super::{Area, LightGrid, PictureShadows, Rect, Size, Shadow, WrapKey};

    #[test]
    fn a_move_uses_the_last_shadow_until_the_new_position_has_been_measured_once() {
        let canvas = Size::new(128, 48);
        let left = Area { canvas, text: Rect::new(16, 16, 48, 31), font: 12 };
        let right = Area { text: left.text.offset(64, 0), ..left };
        let fallback = PictureShadows::lookup(None, left, None);
        assert_eq!(fallback.normal, Strength { glow: 0.42, copy: 0.26 });
        assert_eq!(fallback.selected, fallback.normal);

        let data = (0..canvas.w * canvas.h).flat_map(|i| {
            let c = if i % canvas.w < 64 { 0 } else { 255 };
            [c, c, c, 255]
        }).collect();
        let grid = LightGrid::new(&rf_win::thumbs::Bgra { width: canvas.w, height: canvas.h, data });
        let mut picture = PictureShadows::new(grid, vec![left]);
        let dark = PictureShadows::lookup(Some(&mut picture), left, None);
        assert_eq!(dark.normal.glow, 0.0);
        assert!(picture.pending.is_empty());
        assert_eq!(PictureShadows::lookup(Some(&mut picture), right, Some(left)), dark);
        assert_eq!(PictureShadows::lookup(Some(&mut picture), right, Some(right)), dark);
        assert_eq!(picture.pending, [right]);
        for area in picture.pending.drain(..) {
            picture.strengths.insert(area, Shadow::for_area(&picture.grid, area));
        }
        assert_eq!(PictureShadows::lookup(Some(&mut picture), right, None).normal.glow, 0.6);
        assert_eq!(PictureShadows::lookup(Some(&mut picture), left, Some(right)), dark);
        assert!(picture.pending.is_empty());
    }

    #[test]
    fn only_the_same_name_width_size_family_and_line_limit_reuse_the_line_breaks() {
        let key = |name: &str, width, size, family: &'static str| WrapKey::new(name, width, 79.0, size, &family.into(), 2);
        let mut cache = std::collections::HashSet::new();
        assert!(cache.insert(key("Notes.txt", 71.0, 12.0, "Segoe UI")));
        assert!(!cache.insert(key("Notes.txt", 71.0, 12.0, "Segoe UI")));
        assert!(cache.insert(WrapKey::new("Notes.txt", 71.0, 79.0, 12.0, &"Segoe UI".into(), 8)));
        assert!(cache.insert(WrapKey::new("Notes.txt", 71.0, 71.0, 12.0, &"Segoe UI".into(), 2)), "beside a long neighbour");
        assert!(cache.insert(key("Notes.txt", 71.0, 12.0, "Inal Sans")));
        assert!(cache.insert(key("Notes.txt", 71.0, 13.0, "Segoe UI")));
        assert!(cache.insert(key("Notes.txt", 70.0, 12.0, "Segoe UI")));
        assert!(cache.insert(key("Other.txt", 71.0, 12.0, "Segoe UI")));
    }
}

#[cfg(test)]
mod landing_tests {
    use super::{BAND_FADE_MS, Band, Landing, SNOW_FRAME, band_fade_left, band_radius, landing_progress, snow_next};
    use std::collections::BTreeSet;
    use std::time::{Duration, Instant};

    #[test]
    fn moving_the_selection_box_to_the_same_canvas_point_does_nothing() {
        let mut band = Band {
            start: (10, 20),
            cur: (10, 20),
            base: BTreeSet::new(),
            additive: false,
            can_toggle_desktop: true,
            moved: false,
        };
        assert!(!band.move_to((10, 20)), "the start point again needs no work");
        assert!(!band.moved, "a move to the same point does not start a drag");

        assert!(band.move_to((11, 20)), "a new point updates the box");
        assert_eq!(band.cur, (11, 20));
        assert!(!band.moved, "a 2 px box is not yet a drag");
        assert!(!band.move_to((11, 20)), "repeating the current point needs no work");

        assert!(band.move_to((12, 20)), "reaching 3 px marks the box as moved");
        assert!(band.moved, "a 3 px box counts as a drag");
        assert!(!band.move_to((12, 20)), "repeating the point after moving still does nothing");

        assert!(band.move_to((10, 20)), "returning to the start still updates the box");
        assert!(band.moved, "returning to the start keeps moved true so it is not a click");
    }

    #[test]
    fn the_snow_keeps_its_pace_and_rests_after_a_slow_picture() {
        let (due, ms) = (Instant::now(), Duration::from_millis);
        // a picture of 2 ms that began 5 ms late does not move the next one
        assert_eq!(snow_next(due, SNOW_FRAME, due + ms(7), ms(2)), due + SNOW_FRAME);
        // one that took longer than a picture stays leaves the thread to the others for three times as long, and never no time at all
        assert_eq!(snow_next(due, SNOW_FRAME, due + ms(40), ms(40)), due + ms(160));
        // after a long pause (sleep) the missed pictures are not made up for
        assert_eq!(snow_next(due, SNOW_FRAME, due + ms(60_000), Duration::ZERO), due + ms(60_000));
    }

    /// The landing box glides: it starts where it was, is most of the way soon, and arrives; with no time to glide in it is there
    /// at once.
    #[test]
    fn the_landing_box_glides_to_the_next_cell_and_turns_mid_way() {
        assert_eq!(landing_progress(0.0, 110.0), 0.0);
        assert_eq!(landing_progress(110.0, 110.0), 1.0);
        assert_eq!(landing_progress(500.0, 110.0), 1.0);
        assert!(landing_progress(55.0, 110.0) > 0.8, "fast first, gentle at the end");
        assert_eq!(landing_progress(0.0, 0.0), 1.0, "animations off: it steps");
        let t0 = Instant::now();
        let mut b = Landing { from: (0.0, 0.0), to: (0.0, 0.0), started: t0 };
        assert_eq!(b.at(t0, 110.0), ((0.0, 0.0), false));
        // the next cell is asked for: it sets off from where it is
        b.head_for((100.0, 0.0), t0, 110.0);
        let (mid, moving) = b.at(t0 + Duration::from_millis(55), 110.0);
        assert!(moving && mid.0 > 80.0 && mid.0 < 100.0, "{mid:?}");
        // asked for the same cell again: it keeps going, it does not start over
        b.head_for((100.0, 0.0), t0 + Duration::from_millis(55), 110.0);
        assert_eq!(b.at(t0 + Duration::from_millis(110), 110.0), ((100.0, 0.0), false));
        // turned mid way: from the place it had reached, not from a cell
        let turn = t0 + Duration::from_millis(165);
        b.head_for((100.0, 80.0), turn, 110.0);
        b.head_for((0.0, 80.0), turn + Duration::from_millis(55), 110.0);
        let ((x, y), _) = b.at(turn + Duration::from_millis(55), 110.0);
        assert!(x == 100.0 && y > 60.0 && y < 80.0, "it turns from ({x}, {y})");
    }

    /// The released rubber band fades along KDE's bezier: whole at the release, gone at the end, most of it still there
    /// at half time (the ease-in), and never back. Its corners round by 4 px, less on a thin band.
    #[test]
    fn the_released_rubber_band_fades_out_and_its_corners_round() {
        assert_eq!(band_fade_left(0.0, BAND_FADE_MS), 1.0);
        assert_eq!(band_fade_left(BAND_FADE_MS, BAND_FADE_MS), 0.0);
        assert_eq!(band_fade_left(BAND_FADE_MS * 2.0, BAND_FADE_MS), 0.0);
        assert!(band_fade_left(BAND_FADE_MS / 2.0, BAND_FADE_MS) > 0.5, "the ease-in holds it early");
        let steps: Vec<f32> = (0..=10).map(|i| band_fade_left(BAND_FADE_MS * i as f32 / 10.0, BAND_FADE_MS)).collect();
        assert_eq!(band_fade_left(0.0, 0.0), 0.0, "zero duration is gone at once");
        assert!(band_fade_left(100.0, 400.0) > band_fade_left(100.0, BAND_FADE_MS), "a longer setting fades slower");
        assert!(steps.windows(2).all(|w| w[0] >= w[1]), "never back: {steps:?}");
        assert_eq!(band_radius(200.0, 100.0), 4.0);
        assert_eq!(band_radius(200.0, 4.0), 2.0);
        assert_eq!(band_radius(0.0, 100.0), 0.0);
    }
}
