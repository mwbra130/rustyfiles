//! Preview / details pane: large thumbnail, text/code preview and file properties for the
//! focused item. Content is read on background threads; nothing here blocks the UI.

use crate::t;
use std::path::{Path, PathBuf};

use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::{Entry, format};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::icons::{self, Category};
use crate::image_cache::ImageCache;
use crate::look::viewers::rd_video::RdVideo;
use crate::theme::{self, Palette};

// the same pane laid out for a wide and low box (setting preview_position = bottom)
#[path = "preview_wide.rs"]
mod wide;
#[path = "preview_histogram.rs"]
mod histogram;

const TEXT_LIMIT: usize = 48 * 1024;
/// A longer line is shown in pieces (see `break_long_lines`).
const TEXT_LINE_LIMIT: usize = 1000;
const PREVIEW_PX: u32 = 384;

/// The picture size the pane asks for, for a pane `device_px` wide: the next of a few steps up (so a resize by a few pixels asks for
/// no new picture), never under [`PREVIEW_PX`] and never over 2048.
fn pane_picture_px(device_px: f32) -> u32 {
    const STEPS: [u32; 5] = [PREVIEW_PX, 640, 960, 1440, 2048];
    STEPS.into_iter().find(|&s| s as f32 >= device_px).unwrap_or(2048)
}

// A stepped thumbnail needs a second resize in the renderer. Let WIC fit a local
// PNG to both sides of its display box, including on a scaled screen (#4855).
fn png_bounds(e: &Entry, width: f32, height: f32, scale: f32) -> Option<(u32, u32)> {
    if !cfg!(windows) || e.is_dir() || e.is_cloud_placeholder() || !e.ext.eq_ignore_ascii_case("png") {
        return None;
    }
    // A fractional last row may be clipped. Keep the fitted bitmap inside the box.
    let pixels = |x: f32| ((x * scale).floor() as u32).max(1);
    Some((pixels(width), pixels(height)))
}

// A held arrow key moves on before the 110 ms timer fires (#7991). Only skip
// the wait for a step through small PNGs. A jump gives no direction.
#[cfg(windows)]
fn next_picture(old: Option<&Path>, path: &Path, current: &Entry, [before, after]: [Option<Entry>; 2]) -> Option<(Entry, bool)> {
    let was = |e: &Entry| old.is_some_and(|p| p.parent() == path.parent() && p.file_name() == Some(std::ffi::OsStr::new(&*e.name)));
    let (from, next) = if after.as_ref().is_some_and(was) { (after, before?) } else { (before, after?) };
    let small_png = |e: &Entry| e.ext.eq_ignore_ascii_case("png") && (1..=8 << 20).contains(&e.size);
    let early = from.as_ref().is_some_and(|e| was(e) && small_png(e)) && small_png(current) && small_png(&next);
    Some((next, early))
}

#[cfg(test)]
mod pane_picture_tests {
    use super::{PREVIEW_PX, pane_picture_px};

    #[cfg(windows)]
    #[test]
    fn only_single_steps_through_small_pngs_skip_the_wait() {
        use std::path::Path;
        let file = |name: &str, size| rf_core::Entry::new(name, rf_core::EntryKind::File, size, 0, 0, 0);
        let step = |old: Option<&str>, current, next| {
            super::next_picture(old.map(Path::new), Path::new("dir/b.png"), &current, [Some(file("a.PNG", 1)), next])
                .map(|(e, early)| (e.name.to_string(), early))
        };
        let go = |old| step(old, file("b.png", 1), Some(file("c.png", 8 << 20)));
        assert_eq!(go(Some("dir/a.PNG")), Some(("c.png".into(), true)));
        assert_eq!(go(Some("dir/c.png")), Some(("a.PNG".into(), true)));
        for old in [None, Some("dir/x.png"), Some("other/a.PNG")] {
            assert_eq!(go(old), Some(("c.png".into(), false)));
        }
        let old = Some("dir/a.PNG");
        assert!(step(old, file("b.png", 1), None).is_none());
        for other in [file("x.jpeg", 1), file("x.png", (8 << 20) + 1)] {
            assert!(!step(old, other.clone(), Some(file("c.png", 1))).unwrap().1);
            assert!(!step(old, file("b.png", 1), Some(other)).unwrap().1);
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_local_png_previews_use_the_display_box() {
        let bounds = |name: &str, attrs| {
            let e = rf_core::Entry::new(name, rf_core::EntryKind::File, 0, 0, 0, attrs);
            super::png_bounds(&e, 320., 348., 1.5)
        };
        assert_eq!(bounds("photo.PNG", 0), Some((480, 522)));
        let e = rf_core::Entry::new("photo.png", rf_core::EntryKind::File, 0, 0, 0, 0);
        assert_eq!(super::png_bounds(&e, 350. / 1.5, 175., 1.5), Some((350, 262)));
        assert_eq!(bounds("photo.jpg", 0), None);
        assert_eq!(bounds("photo.png", rf_core::attrs::RECALL_ON_DATA_ACCESS), None);
    }

    #[test]
    fn the_picture_is_as_wide_as_the_pane_in_steps() {
        assert_eq!(pane_picture_px(300.), PREVIEW_PX);
        assert_eq!(pane_picture_px(384.), PREVIEW_PX);
        assert_eq!(pane_picture_px(400. * 1.5), 640, "a 400 px pane at 150 %");
        assert_eq!(pane_picture_px(700.), 960);
        assert_eq!(pane_picture_px(5000.), 2048);
    }
}

/// Shared folder-size cache (Size column, preview pane, Properties window).
pub fn size_cache() -> &'static rf_win::foldersize::FolderSizeCache {
    rf_win::foldersize::shared_cache()
}

#[derive(Clone)]
enum PreviewText {
    Plain(SharedString),
    Markdown(rf_ui::text::Markdown),
    /// The Markdown `rf_win::docs` made of an Office file, drawn by `office_text`.
    Office(SharedString),
}

pub struct Preview {
    target: Option<(PathBuf, Entry)>,
    text: Option<(PathBuf, PreviewText)>,
    /// The code colours of the text above, made off the UI thread by the same highlighter the Space preview uses
    /// (issue 3679). None while they are on their way and for a file that is not code.
    spans: Option<(PathBuf, std::sync::Arc<crate::look::viewers::text::Spans>)>,
    folder_size: Option<(PathBuf, Option<rf_win::foldersize::FolderSize>)>,
    /// The listing was refreshed since the pane was last fed: the folder shown is measured again (`measured_again`).
    refreshed: bool,
    /// Media/document properties (duration, resolution, …) for the current target.
    media: Option<(PathBuf, Vec<(&'static str, String)>)>,
    _media_task: Option<Task<()>>,
    size_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    images: Entity<ImageCache>,
    _task: Option<Task<()>>,
    /// A Word, Excel or PowerPoint target and whether Windows marked it as downloaded from the internet (`None` while that is read
    /// off the UI thread). Office's preview handlers refuse such a file, so it is not handed to them and its text, read by
    /// `rf_win::docs`, is shown in their place (see `rf_win::preview_host::from_the_internet`).
    /// With the "Office files read by rustyfiles" setting (`preview_office_reader`) a chosen kind is read here, marked or not: then
    /// `Some(true)` means "read here" and `downloaded` tells the two apart, for the line over the text.
    internet: Option<(PathBuf, Option<bool>)>,
    /// The target is an Illustrator file of which only the small picture saved in it can be shown (read off the UI thread): a line
    /// under the picture says so, whether Adobe's preview handler shows that picture or we do.
    small_only: bool,
    _small_only_task: Option<Task<()>>,
    /// The Office file of `internet` that Windows marked as downloaded from the internet (the line over its text says why Office's
    /// preview is not shown; a file read here because of the setting has no such line).
    downloaded: Option<PathBuf>,
    _internet_task: Option<Task<()>>,
    /// Extension → Windows preview-handler lookup result (`None` while looked up off the UI thread).
    handlers: std::collections::HashMap<String, Option<rf_win::preview_host::HandlerLookup>>,
    /// The pane's scrolling, for its scrollbar (issue 401: a long list of details went under the pane's edge with nothing to show
    /// that there was more).
    scroll: ScrollHandle,
    /// The selected PDF drawn here (setting `preview_pdf_own`) instead of by the installed PDF program's preview handler.
    pdf: Option<(PathBuf, OwnPdf)>,
    /// What the hosted preview handler currently shows: (file, screen rect).
    host: Option<(PathBuf, [i32; 4])>,
    /// Pane hidden or covered by a dialog/flyout: the host window must not show.
    occluded: bool,
    /// Hosting window minimized, hidden, or cloaked (e.g. another virtual desktop): kept
    /// separately from `occluded` so per-frame occlusion updates never undo it (issue 4315).
    window_hidden: bool,
    /// Observes window visibility transitions (minimize/hide/restore) even while GPUI pauses frames.
    _visibility_sub: Option<Subscription>,
    /// Quick Look (Space): one big visual and a one-line summary instead of the pane layout.
    large: bool,
    /// Quick Look: size of the visual box (measured while painting).
    ql_box: std::cell::Cell<(f32, f32)>,
    /// Archive top level / shortcut target for the current target.
    extra: Option<(PathBuf, Extra)>,
    /// The file list the pane follows: a click on a row of its Folder contents selects that item there (issue 4163).
    folder: Option<WeakEntity<crate::folder_view::FolderView>>,
    /// Which folders of the Folder contents tree are open, and the children read for them so far.
    tree: FolderTree,
    /// A file of the Folder contents tree the pointer rests on (hover peek), and one a single click keeps shown.
    peek_hover: Option<(PathBuf, Entry)>,
    peek_hover_pending: Option<PathBuf>,
    _peek_hover_task: Option<Task<()>>,
    peek_click: Option<(PathBuf, Entry)>,
    /// The text of the peeked file, when it is a text file.
    peek_text: Option<(PathBuf, PreviewText)>,
    /// The file whose real times and attributes have been read (the picture is not asked for until then).
    peek_ready: Option<PathBuf>,
    _peek_task: Option<Task<()>>,
    _extra_task: Option<Task<()>>,
    /// Our own audio / video player for the current target (Media Foundation, in the host
    /// window): created on the first Play, never by just selecting a file.
    player: Option<PlayerUi>,
    /// The file whose playback was last stopped part way, where (seconds) and its length: Play on it goes on from there (`left_at`).
    resume: Option<(PathBuf, f64, f64)>,
    #[cfg(windows)]
    settle_jpeg: Option<Task<()>>,
    #[cfg(windows)]
    adjacent: Option<(Entry, bool)>,
    /// The box `adjacent` will be fitted to, when it is a PNG: its picture is kept under it, and made for another box is never found.
    #[cfg(windows)]
    adjacent_bounds: Option<(u32, u32)>,
    #[cfg(windows)]
    warm: Option<Task<()>>,
    #[cfg(windows)]
    power_watch: Option<rf_win::sysstatus::Subscription>,
    #[cfg(windows)]
    draft: Option<std::sync::Arc<RenderImage>>,
    #[cfg(windows)]
    draft_task: Option<(u32, Task<()>)>,
    /// Keep a picture briefly between files of one kind, until the target is refreshed.
    last_thumb: Option<(std::sync::Arc<RenderImage>, u32)>,
    histogram: Option<histogram::Histogram>,
    /// An item inside an archive and its extracted copy (thumbnails come from the copy).
    archive_copy: Option<(PathBuf, PathBuf)>,
    _archive_task: Option<Task<()>>,
    /// The target is an item inside an archive: there is no file on disk for it until `archive_copy` has one.
    in_archive: bool,
    /// Set when the target changes: an extraction still running for the previous one stops there.
    archive_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Stops reading the selected folder's contents when another item is selected.
    contents_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// An extraction for the target is on its way (or resting before it starts).
    fetching: bool,
    /// Play was pressed on a member that is not extracted yet: (video, owner window). It starts once the copy is there.
    play_wait: Option<(bool, isize)>,
    changed_at: std::time::Instant,
    _hold_task: Option<Task<()>>,
    _autoplay_task: Option<Task<()>>,
    /// Debounced settings write after the picture's height in the right pane is dragged (issue 1133).
    _picture_save: Option<Task<()>>,
    /// The pane sits at the bottom of the window: the size of its box (width, height), set by the window every frame.
    /// None = at the right (the tall and narrow layout, which is all that was there before).
    wide: Option<(f32, f32)>,
    /// Time marks (a test copy with RUSTYFILES_PREVIEW_TRACE only).
    trace: crate::preview_trace::PaneTrace,
    /// Sniffed `.ts` classification for the current target (`true` = MPEG transport stream, `false` = text/TypeScript).
    ts_video: Option<(PathBuf, bool)>,
    /// Two files selected in the list, or one in each pane of a split tab (issue 1915): the upper (or left pane's) one first.
    pair: Option<(PathBuf, PathBuf)>,
    /// Their diff, shown in place of one file's preview once "Karşılaştır" is pressed. It is never made unasked: two files that
    /// have nothing to do with each other would fill the pane with red and green. It goes when the selection changes.
    diff: Option<((PathBuf, PathBuf), Entity<crate::look::viewers::compare::CompareView>)>,
}

/// A PDF drawn by rustyfiles itself, with the pages of DirectLook (`look::viewers::pdf`).
enum OwnPdf {
    Opening { _task: Task<()> },
    Shown(Entity<crate::look::viewers::pdf::PdfView>),
    /// Windows' engine cannot show it (a password): it goes to the preview handler, as without the setting.
    Refused,
}

/// Whether the pane draws this file as a PDF itself.
fn own_pdf_for(on: bool, e: &Entry) -> bool {
    on && !e.is_dir() && !e.is_cloud_placeholder() && e.ext.eq_ignore_ascii_case("pdf")
}

/// Files with a picture saved in them whose preview handler goes first, if one is installed: Adobe's for Illustrator and EPS draws the
/// artwork itself, and a G-code file may have no picture at all.
fn handler_before_saved_picture(ext: &str) -> bool {
    matches!(ext, "ai" | "eps" | "epsf" | "gcode" | "gco" | "bgcode")
}

/// Whether the pane shows this file as the page it makes (issue 6544), not as its text.
fn html_page_for(on: bool, e: &Entry) -> bool {
    on && (e.ext.eq_ignore_ascii_case("html") || e.ext.eq_ignore_ascii_case("htm"))
}

/// How long the previous picture may stand in for one that is still loading.
const HOLD: std::time::Duration = std::time::Duration::from_millis(300);

/// Drag payload of the line under the picture at the right of the list (issue 1133).
#[derive(Clone)]
struct ResizePicture;

struct PictureResizeGhost;
impl Render for PictureResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A thin invisible strip over the picture's bottom edge (with a hairline through its middle) that starts a resize. The pointer
/// shows the row-resize cursor over it, and the press is the handle's alone so it does not start a selection or scroll the pane.
fn picture_resize_handle(p: &Palette) -> impl IntoElement {
    div()
        .id("preview-picture-resize")
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(-rf_core::previewpane::SPLITTER / 2.))
        .h(px(rf_core::previewpane::SPLITTER))
        .cursor_row_resize()
        .flex()
        .items_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_drag(ResizePicture, |_, _, _, cx| cx.new(|_| PictureResizeGhost))
        .child(div().w_full().h(px(1.)).bg(p.divider))
}

struct PlayerUi {
    path: PathBuf,
    /// Play was pressed at least once: a video now shows in the host window.
    started: bool,
    video: Option<RdVideo>,
    /// The sound our own player plays now (see `own_sound`); let go while it is paused.
    sound: Option<crate::sound_helper::Playing>,
    /// rustdecoder cannot play this video (the graphics card does not decode it, say): Windows' own player does, as in DirectLook.
    /// The same for a sound our own player could not begin.
    mf: bool,
    failed: bool,
    /// The video's screen rect last sent to the host.
    rect: Option<[i32; 4]>,
    state: Option<rf_win::preview_host::MediaState>,
    /// The seek bar's bounds (window coordinates), for click-to-seek.
    bar: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Where the first play starts (the place this file was left at), until it has been used.
    resume_at: Option<f64>,
    _poll: Option<Task<()>>,
}

impl PlayerUi {
    /// Whether this plays in the preview host (audio, and a video of Windows' player), not in a window of its own.
    fn in_host(&self) -> bool {
        self.started && (self.mf || (self.rect.is_none() && !own_sound(&self.path)))
    }

    /// Leaves the file to Windows' player: the next frame starts it in the same place.
    fn fall_back(&mut self, reason: &str) {
        log::info!("video preview: rustdecoder cannot play this file: {reason}; falling back");
        self.video = None;
        self.mf = true;
        self.rect = None;
        self.state = None;
        self._poll = None; // (called from that task: dropped once its update is over)
    }

    fn video_error(&mut self, reason: &str) {
        log::warn!("video preview: {reason}");
        self.video = None;
        self.rect = None;
        self.started = false;
        self.state = None;
        self.failed = true;
        self._poll = None;
    }
}

/// Whether a sound is played by our own player (in its helper process) and not by Windows'.
///
/// WHY (issue 8090): Windows plays OGG only with the Web Media Extensions, which Windows LTSC comes without. Play did nothing there,
/// while the same file played in DirectLook, which has always used our player.
fn own_sound(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ogg") || e.eq_ignore_ascii_case("opus"))
}

/// Where (0 to 1) a sound of our own player goes on from: not from the end, there it starts over.
fn sound_from(position: f64, duration: f64) -> Option<f32> {
    let place = position / duration;
    (duration > 0.0 && place > 0.0 && place < SOUND_END).then_some(place as f32)
}

/// From here on a sound has played to its end.
const SOUND_END: f64 = 0.999;

/// A screen rectangle as the preview host takes it.
#[cfg(windows)]
fn host_rect(r: [i32; 4]) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] }
}
#[cfg(not(windows))]
fn host_rect(r: [i32; 4]) -> [i32; 4] {
    r
}

/// The place a file that stopped at `position` of `duration` seconds is taken up again, `None` when it starts over: one that had
/// hardly begun, and one that was at its end.
///
/// WHY (issue 326): the pane has one player, and it stops whenever the pane shows something else. Switching to another tab, or
/// clicking another file, threw the place in a long recording away: back on the file, Play began at 0:00.
fn left_at(position: f64, duration: f64) -> Option<f64> {
    const EDGE: f64 = 2.0;
    (duration > 0.0 && position >= EDGE && position < duration - EDGE).then_some(position)
}

/// A closing window (or tab) must not leave audio playing: the app can stay in the tray. Nor a folder being measured: a file dialog
/// closed with C: selected went on reading the whole drive for 25 minutes.
impl Drop for Preview {
    fn drop(&mut self) {
        self.size_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        if self.host.take().is_some() || self.player.as_ref().is_some_and(|p| p.in_host()) {
            rf_win::preview_host::detach_for_hide();
            rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
        }
    }
}

enum Extra {
    /// (name, is folder, size) of the top-level entries, and how many there are in total.
    Archive(Vec<(String, bool, u64)>, usize),
    /// The same of a selected folder (issue 4163).
    Folder(Vec<(String, bool, u64)>, usize),
    Shortcut { target: String, args: String, dir: String },
}

/// The opened folders of the Folder contents tree: which are open, the children read for them, and the ones being read now.
#[derive(Default)]
struct FolderTree {
    open: std::collections::HashSet<PathBuf>,
    /// The rows read for a folder and how many items it has in all; None when it could not be read.
    children: std::collections::HashMap<PathBuf, Option<(Vec<(String, bool, u64)>, usize)>>,
    loading: std::collections::HashSet<PathBuf>,
}

/// One row of the Folder contents tree while it is drawn.
struct FolderRow {
    path: PathBuf,
    name: String,
    dir: bool,
    size: u64,
    depth: usize,
    open: bool,
    /// Not an item: a line about the folder above it (being read, unreadable, more items than the list holds).
    note: bool,
}

/// The rows of `list` under `base`, with the children of every open folder in between.
fn flatten_folder_rows(list: &[(String, bool, u64)], base: &Path, tree: &FolderTree, depth: usize, out: &mut Vec<FolderRow>) {
    for (name, dir, size) in list {
        let path = base.join(name);
        let open = *dir && tree.open.contains(&path);
        out.push(FolderRow { path: path.clone(), name: name.clone(), dir: *dir, size: *size, depth, open, note: false });
        if open {
            let note = match tree.children.get(&path) {
                Some(Some((children, total))) => {
                    flatten_folder_rows(children, &path, tree, depth + 1, out);
                    (*total > children.len()).then(|| t!("ve {n} öğe daha").replace("{n}", &(total - children.len()).to_string()))
                }
                Some(None) => Some(t!("Klasör okunamadı").to_string()),
                None => tree.loading.contains(&path).then(|| t!("Yükleniyor…").to_string()),
            };
            if let Some(name) = note {
                out.push(FolderRow { path, name, dir: false, size: 0, depth: depth + 1, open: false, note: true });
            }
        }
    }
}

/// What the pane lists of a folder: the items the file list would show (`shown`), folders first and by name, no more of them than an
/// archive's list has, and how many there are.
fn folder_rows(mut all: Vec<Entry>, shown: &rf_core::entry::Filter) -> (Vec<(String, bool, u64)>, usize) {
    let shown = shown.prepare();
    all.retain(|e| shown.accepts(e));
    let total = all.len();
    let first = first_sorted(all, LISTED, |a, b| b.is_dir().cmp(&a.is_dir()).then_with(|| rf_core::sort::natural_cmp(a.shown(), b.shown())));
    (first.into_iter().map(|e| (e.shown().to_string(), e.is_dir(), e.size)).collect(), total)
}

/// The first `n` of `all` in `cmp` order, ties in listing order as a stable sort leaves them:
/// the rest is partitioned away instead of sorted, so a folder of a hundred thousand entries
/// is not sorted whole to show [`LISTED`] rows.
fn first_sorted<T>(all: Vec<T>, n: usize, cmp: impl Fn(&T, &T) -> std::cmp::Ordering) -> Vec<T> {
    if all.len() <= n {
        let mut all = all;
        all.sort_by(|a, b| cmp(a, b));
        return all;
    }
    let mut indexed: Vec<(usize, T)> = all.into_iter().enumerate().collect();
    let by = |a: &(usize, T), b: &(usize, T)| cmp(&a.1, &b.1).then(a.0.cmp(&b.0));
    indexed.select_nth_unstable_by(n - 1, by);
    indexed.truncate(n);
    indexed.sort_by(by);
    indexed.into_iter().map(|(_, v)| v).collect()
}

/// The file list's filter, for the folder contents the preview shows.
fn folder_filter(s: &crate::settings::Settings) -> rf_core::entry::Filter {
    rf_core::entry::Filter {
        show_hidden: s.show_hidden,
        show_system: s.show_system_files,
        dot_hidden: !s.show_dot_files,
        hide_names: crate::settings::hide_names(s),
        ..Default::default()
    }
}

/// What is in `path` as the file list shows it, for the preview's folder contents (issue 4163). `None` when it cannot be read.
fn list_folder_rows(path: &Path, shown: &rf_core::entry::Filter, stopped: &dyn Fn() -> bool) -> Option<(Vec<(String, bool, u64)>, usize)> {
    let mut all = Vec::new();
    match crate::archive_view::split_inside(path) {
        // a folder inside an archive is not on disk: the archive's own list has what is in it
        Some((archive, _)) if crate::archive_view::password_gate(&archive).is_some() => return None,
        Some((archive, inner)) => all = crate::archive_view::list_inside(&archive, &inner).ok()?,
        // (a drive that is not there is left alone: on Linux listing one mounts it, which is for opening it)
        None if !path.is_dir() => return None,
        // (a folder that cannot be read has no list: opening it says why)
        None => {
            rf_win::list_dir(path, 512, stopped, &mut |b| all.extend(b)).ok()?;
        }
    }
    if stopped() {
        return None;
    }
    Some(folder_rows(all, shown))
}

/// How long an archive that has just changed is left alone before it is listed again.
const ARCHIVE_REST: std::time::Duration = std::time::Duration::from_secs(2);

/// The most rows of an archive's or a folder's list.
const LISTED: usize = 200;

fn is_markdown(e: &Entry) -> bool {
    matches!(&*e.ext, "md" | "markdown" | "mdx")
}

fn preview_properties(path: &Path) -> Vec<(&'static str, String)> {
    let mut props = rf_win::props::media_props(path);
    #[cfg(windows)]
    if let Some(colour) = rf_win::pane_picture::source_colour(path) {
        let at = props.iter().rposition(|(k, _)| matches!(*k, "Boyutlar" | "Bit derinliği")).map_or(props.len(), |i| i + 1);
        props.insert(at, ("Renk uzayı", colour));
    }
    props
}

/// Types whose properties hold more than the file system knows (a length, a resolution, an author).
fn is_rich(e: &Entry) -> bool {
    matches!(icons::category(e), Category::Image | Category::Video | Category::Audio | Category::Pdf | Category::Document | Category::Spreadsheet)
}

fn category_for_ts(path: &Path, e: &Entry, ts_video: Option<&(PathBuf, bool)>) -> Category {
    if !e.is_dir() && !e.is_cloud_placeholder() && e.ext.eq_ignore_ascii_case("ts") {
        if ts_video.is_some_and(|(tp, is_vid)| tp == path && *is_vid) {
            return Category::Video;
        }
        return Category::Code;
    }
    icons::category(e)
}

fn is_playable_entry(path: &Path, e: &Entry, ts_video: Option<&(PathBuf, bool)>) -> bool {
    !e.is_dir()
        && !e.is_cloud_placeholder()
        && matches!(category_for_ts(path, e, ts_video), Category::Video | Category::Audio)
        && rf_win::preview_host::is_playable(path)
}

/// The line over an Office file's text read by rustyfiles: why it is text and not the page Office draws.
fn downloaded_note(p: &Palette) -> AnyElement {
    div()
        .w_full()
        .text_xs()
        .text_color(p.text_secondary)
        .child(t!("İnternetten indirildiği için Office önizleme göstermiyor; metnini rustyfiles okudu."))
        .into_any_element()
}

/// The line under the picture of an Illustrator file that has no artwork in it which another program could draw.
fn small_only_note(p: &Palette) -> AnyElement {
    div()
        .w_full()
        .text_xs()
        .text_color(p.text_secondary)
        .child(t!("Illustrator bu dosyayı PDF içeriği olmadan kaydetti; yalnızca içindeki küçük resim gösterilebiliyor."))
        .into_any_element()
}

/// An Office file's text read by rustyfiles (`rf_win::docs`), drawn for the pane: its prose as Markdown, and each table as a grid
/// of its own that scrolls sideways under a scrollbar once it is wider than the pane. The Markdown view's table showed neither: a
/// wide sheet was cut off with no bar ("you can't scroll sideways, and there is no bar for it", where Excel's own preview could),
/// and it drew grey on grey. `sheet`: a spreadsheet's cells stay on one line, as in Excel; a Word table's cells wrap.
fn office_text(id: &'static str, text: &SharedString, sheet: bool, p: &Palette, window: &mut Window, cx: &mut App) -> AnyElement {
    if sheet {
        return sheet_view(id, text, p, window, cx);
    }
    let mut col = v_flex().w_full().gap_3();
    // (cut into its pieces once, not at every frame)
    // The stored clone keeps the text alive, so identity is a safe same-text test: comparing the whole document
    // every frame read every byte of an unchanged file. A different allocation with the same words reparses once.
    let blocks = window.use_keyed_state((id, usize::MAX), cx, |_, _| (text.clone(), std::rc::Rc::new(office_blocks(text))));
    if !std::ptr::eq(blocks.read(cx).0.as_ref(), text.as_ref()) {
        blocks.update(cx, |b, _| *b = (text.clone(), std::rc::Rc::new(office_blocks(text))));
    }
    let blocks = blocks.read(cx).1.clone();
    for (i, block) in blocks.iter().enumerate() {
        col = match block {
            OfficeBlock::Text(md) => {
                // (parsed once: this runs at every frame)
                let doc = window.use_keyed_state((id, i), cx, |_, _| (md.clone(), crate::look::viewers::markdown::parse(md)));
                if !std::ptr::eq(doc.read(cx).0.as_ref(), md.as_ref()) {
                    doc.update(cx, |d, _| *d = (md.clone(), crate::look::viewers::markdown::parse(md)));
                }
                let doc = doc.read(cx).1.clone();
                col.child(doc.in_pane(div().id((id, i)).w_full(), window))
            }
            OfficeBlock::Table(rows) => {
                let scroll = window.use_keyed_state((id, i), cx, |_, _| ScrollHandle::default()).read(cx).clone();
                col.child(
                    div()
                        .relative()
                        .w_full()
                        .child(
                            div()
                                .id((id, i))
                                .w_full()
                                // room under the grid for the bar, which lies along the scroll area's own bottom edge
                                .pb_3()
                                .overflow_x_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(&scroll)
                                .child(office_grid(rows, sheet, p)),
                        )
                        // always there while the table is wider than the pane (it hides when the table fits): the bar is how one sees there is more
                        .child(Scrollbar::horizontal((id, i), &scroll, ScrollbarMode::Always)),
                )
            }
        };
    }
    col.into_any_element()
}

/// One sheet of a workbook read by rustyfiles: its name (from the `## name` heading `rf_win::docs` writes over it), its rows, and
/// whether the reader stopped before its end (the `*…*` line after it).
#[derive(Debug, PartialEq)]
struct OfficeSheet {
    name: String,
    rows: Vec<Vec<String>>,
    cut: bool,
}

/// The sheets of a workbook's Markdown (`rf_win::docs::xlsx`: a `## name` heading per sheet, its table, `*…*` when cut short).
fn office_sheets(md: &str) -> Vec<OfficeSheet> {
    let mut sheets: Vec<OfficeSheet> = Vec::new();
    for block in office_blocks(md) {
        match block {
            OfficeBlock::Text(text) => {
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    if let Some(name) = line.strip_prefix("## ") {
                        let mut plain = String::new();
                        let mut chars = name.chars();
                        while let Some(c) = chars.next() {
                            if c == '\\' { plain.extend(chars.next()) } else { plain.push(c) }
                        }
                        sheets.push(OfficeSheet { name: plain, rows: Vec::new(), cut: false });
                    } else if line == "*…*" {
                        if let Some(last) = sheets.last_mut() { last.cut = true }
                    }
                }
            }
            OfficeBlock::Table(rows) => match sheets.last_mut() {
                Some(last) if last.rows.is_empty() => last.rows = rows,
                _ => sheets.push(OfficeSheet { name: String::new(), rows, cut: false }),
            },
        }
    }
    sheets
}

/// A workbook read by rustyfiles, shown as Excel shows it: its sheets as tabs over one sheet at a time (the user asked for "the
/// sheets as choices at the top"), the sheet in a box that scrolls both ways, with its two bars always on the box's edges: a bar
/// under a long table was out of sight until one had scrolled down to its end. The caller gives the height (the box fills it).
fn sheet_view(id: &'static str, text: &SharedString, p: &Palette, window: &mut Window, cx: &mut App) -> AnyElement {
    // (read out of the text once, not at every frame)
    let sheets = window.use_keyed_state((id, usize::MAX), cx, |_, _| (text.clone(), std::rc::Rc::new(office_sheets(text))));
    if !std::ptr::eq(sheets.read(cx).0.as_ref(), text.as_ref()) {
        sheets.update(cx, |s, _| *s = (text.clone(), std::rc::Rc::new(office_sheets(text))));
    }
    let sheets = sheets.read(cx).1.clone();
    // which tab is chosen, for which workbook (a cheap print of the text: its length and its start), so another file opens on its
    // first sheet, scrolled to the top
    let print = (text.len(), text.chars().take(200).collect::<String>());
    let chosen = window.use_keyed_state((id, 0usize), cx, |_, _| (print.clone(), 0usize));
    let scroll = window.use_keyed_state((id, 1usize), cx, |_, _| ScrollHandle::default()).read(cx).clone();
    if chosen.read(cx).0 != print {
        chosen.update(cx, |c, _| *c = (print.clone(), 0));
        scroll.set_offset(point(px(0.), px(0.)));
    }
    let at = chosen.read(cx).1.min(sheets.len().saturating_sub(1));
    let mut tabs = h_flex().flex_none().flex_wrap().gap_1().pb_2();
    for (i, sheet) in sheets.iter().enumerate() {
        let on = i == at;
        let name = if sheet.name.is_empty() { format!("{}", i + 1) } else { sheet.name.clone() };
        let (chosen, scroll) = (chosen.clone(), scroll.clone());
        tabs = tabs.child(
            rf_ui::a11y::tab(div().id((id, 100 + i)), name.clone(), on)
                .px_3()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .text_color(if on { p.text } else { p.text_secondary })
                .when(on, |d| d.bg(p.accent.opacity(if p.dark { 0.22 } else { 0.14 })).font_weight(FontWeight::SEMIBOLD))
                .when(!on, |d| d.hover(|s| s.bg(p.hover)).cursor_pointer())
                .on_click(move |_, _, cx| {
                    chosen.update(cx, |c, cx| {
                        if c.1 != i {
                            c.1 = i;
                            scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }
                    })
                })
                .child(name),
        );
    }
    let sheet = sheets.get(at);
    v_flex()
        .size_full()
        .min_w_0()
        .when(sheets.len() > 1, |d| d.child(tabs))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(
                    div()
                        .id((id, 2usize))
                        .size_full()
                        // room on the right and under the grid for the two bars, which lie along the box's own edges
                        .pr_3()
                        .pb_3()
                        .overflow_scroll()
                        .track_scroll(&scroll)
                        .when_some(sheet.filter(|s| !s.rows.is_empty()), |d, s| d.child(office_grid(&s.rows, true, p))),
                )
                .child(Scrollbar::horizontal((id, 3usize), &scroll, ScrollbarMode::Always))
                .child(Scrollbar::vertical((id, 4usize), &scroll, ScrollbarMode::Always)),
        )
        .when(sheet.is_some_and(|s| s.cut), |d| {
            d.child(div().flex_none().pt_1().text_xs().text_color(p.text_secondary).child(t!("Önizleme sayfanın yalnızca başını gösteriyor")))
        })
        .into_any_element()
}

/// One table of `office_text`: a head row on the accent's tint, the rows striped, lines between the columns as in a sheet. Each
/// column is as wide as its longest cell (a Word column at most `WORD_COL` wide, its text wrapping inside).
fn office_grid(rows: &[Vec<String>], sheet: bool, p: &Palette) -> impl IntoElement {
    const CHAR_PX: f32 = 8.0;
    const PAD_PX: f32 = 20.0;
    const SHEET_COL: f32 = 320.0;
    const WORD_COL: f32 = 260.0;
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<f32> = (0..cols)
        .map(|c| {
            let chars = rows.iter().filter_map(|r| r.get(c)).map(|s| s.chars().count()).max().unwrap_or(0).max(4);
            (chars as f32 * CHAR_PX + PAD_PX).min(if sheet { SHEET_COL } else { WORD_COL })
        })
        .collect();
    let head_bg = p.accent.opacity(if p.dark { 0.22 } else { 0.14 });
    // as wide as its columns (and the frame's two border pixels): a grid that took the pane's width let its rows run over the
    // edge unseen by the scroll area around it, which then had nothing to scroll and showed no bar
    let total = widths.iter().sum::<f32>() + 2.0;
    let mut grid = v_flex().flex_none().w(px(total)).border_1().border_color(p.border).rounded(theme::RADIUS_SM).overflow_hidden();
    for (ri, row) in rows.iter().enumerate() {
        let head = ri == 0;
        let mut line = h_flex()
            .items_stretch()
            .when(head, |d| d.bg(head_bg).font_weight(FontWeight::SEMIBOLD))
            .when(!head && ri % 2 == 0, |d| d.bg(p.hover))
            .when(ri > 0, |d| d.border_t_1().border_color(p.divider));
        for (c, w) in widths.iter().enumerate() {
            let text = row.get(c).cloned().unwrap_or_default();
            line = line.child(
                div()
                    .w(px(*w))
                    .flex_none()
                    .px(px(PAD_PX / 2.0))
                    .py(px(4.))
                    .text_color(p.text)
                    .when(c > 0, |d| d.border_l_1().border_color(p.divider))
                    .when(sheet, |d| d.whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .child(text),
            );
        }
        grid = grid.child(line);
    }
    grid
}

/// A piece of the Markdown `rf_win::docs` makes of an Office file: prose, or a table's rows (head first) with its cells unescaped.
#[derive(Debug, PartialEq)]
enum OfficeBlock {
    Text(std::rc::Rc<str>),
    Table(Vec<Vec<String>>),
}

/// `rf_win::docs` writes each table as `| a | b |` lines with a `| --- |` line under the head (`docs::table`), cells escaped with a
/// backslash; everything between is Markdown prose.
fn office_blocks(md: &str) -> Vec<OfficeBlock> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut lines = md.lines().peekable();
    while let Some(line) = lines.next() {
        let is_row = |l: &str| l.trim_start().starts_with('|');
        let is_rule = |l: &str| l.trim().trim_matches('|').split('|').all(|c| !c.trim().is_empty() && c.trim().chars().all(|ch| ch == '-' || ch == ':'));
        if is_row(line) && lines.peek().is_some_and(|n| is_row(n) && is_rule(n)) {
            lines.next();
            let mut rows = vec![table_cells(line)];
            while let Some(n) = lines.next_if(|n| is_row(n)) {
                rows.push(table_cells(n));
            }
            if !text.trim().is_empty() {
                out.push(OfficeBlock::Text(std::mem::take(&mut text).into()));
            }
            text.clear();
            out.push(OfficeBlock::Table(rows));
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    if !text.trim().is_empty() {
        out.push(OfficeBlock::Text(text.into()));
    }
    out
}

/// The cells of one `| a | b |` line: split on the bars that are not escaped, each cell's backslashes taken off.
fn table_cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => cells.last_mut().unwrap().extend(chars.next()),
            '|' => cells.push(String::new()),
            c => cells.last_mut().unwrap().push(c),
        }
    }
    if cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

/// Word, Excel and PowerPoint files that `rf_win::docs` reads (the extensions its `kind_of` takes for them): the types whose
/// Office preview handler refuses a file downloaded from the internet.
fn is_office_doc(e: &Entry) -> bool {
    matches!(&*e.ext, "docx" | "docm" | "dotx" | "xlsx" | "xlsm" | "xltx" | "pptx" | "pptm" | "ppsx" | "potx")
}

/// A spreadsheet among them: its cells stay on one line in rustyfiles' reading (`office_text`).
fn is_sheet(e: &Entry) -> bool {
    matches!(&*e.ext, "xlsx" | "xlsm" | "xltx")
}

fn is_text_like(e: &Entry) -> bool {
    // code and text by their kind, and every other type DirectLook knows as text (a `.conf`, a `.diff`, a `.csproj`): those showed
    // an icon here and their text there
    if matches!(icons::category(e), Category::Code | Category::Text) || is_table(e) || crate::look::viewers::text::EXTENSIONS.contains(&&*e.ext) {
        return true;
    }
    let lower = e.name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "makefile"
            | "gnumakefile"
            | "go.mod"
            | "go.sum"
            | "go.work"
            | "dockerfile"
            | "license"
            | "copying"
            | "readme"
            | "changelog"
            | "authors"
            | "notice"
            | ".bashrc"
            | ".profile"
            | ".zshrc"
            | ".bash_profile"
            | ".gitconfig"
            | ".vimrc"
            | "fstab"
            | "hosts"
            | "resolv.conf"
    )
}

/// Separated values, shown as a table (the user, 2026-12-10: "our preview pane doesn't support CSV": it showed the raw lines).
fn is_table(e: &Entry) -> bool {
    matches!(&*e.ext, "csv" | "tsv" | "tab" | "psv")
}

/// The head of a CSV / TSV as a small table: the first row as the header, long cells cut, the columns as wide as their text (to a
/// limit), the whole sideways-scrollable. DirectLook's own parser and separator guess (comma, semicolon, tab, bar).
fn table_preview(id: &'static str, text: &str, ext: &str, p: &Palette) -> AnyElement {
    use crate::look::viewers::csv::{detect, parse};
    const ROWS: usize = 60;
    const COLS: usize = 12;
    const CELL_CHARS: usize = 24;
    let text = text.trim_start_matches('\u{feff}');
    let sep = if ext == "tsv" || ext == "tab" { '\t' } else { detect(text) };
    let (rows, _) = parse(text, sep, ROWS);
    let cut = |s: &str| -> String {
        let s = s.trim();
        if s.chars().count() > CELL_CHARS { format!("{}…", s.chars().take(CELL_CHARS - 1).collect::<String>()) } else { s.to_string() }
    };
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0).min(COLS);
    let widths: Vec<f32> = (0..cols)
        .map(|c| {
            let chars = rows.iter().filter_map(|r| r.get(c)).map(|f| cut(f).chars().count()).max().unwrap_or(1).max(2);
            chars as f32 * 7.0 + 16.0
        })
        .collect();
    let mut table = v_flex();
    for (ri, row) in rows.iter().enumerate() {
        let head = ri == 0;
        let mut line = h_flex()
            .when(head, |d| d.border_b_1().border_color(p.border).font_weight(FontWeight::SEMIBOLD).text_color(p.text))
            .when(!head, |d| d.text_color(p.text_secondary))
            .when(!head && ri % 2 == 0, |d| d.bg(p.hover));
        for (c, w) in widths.iter().enumerate() {
            let cell = row.get(c).map(|f| cut(f)).unwrap_or_default();
            line = line.child(div().w(px(*w)).flex_shrink_0().px(px(8.)).py(px(3.)).whitespace_nowrap().overflow_hidden().child(cell));
        }
        table = table.child(line);
    }
    div().id(id).w_full().overflow_x_scroll().child(table).into_any_element()
}

/// Whether the preview asks the cache for `e`'s own picture: a content thumbnail, or the icon a program, a shortcut or a `.url` draws
/// for itself (`icons::has_own_icon`, issue 3290). Anything else has no picture to ask for and shows the type's glyph.
fn has_picture_to_ask(e: &Entry) -> bool {
    icons::has_thumbnail(e) || icons::has_own_icon(e)
}

/// The pixel size the pane asks the picture for: a file's own icon comes at 256 px at most (Windows' largest), whatever the box.
fn pane_ask_px(e: &Entry, want: u32) -> u32 {
    if icons::has_own_icon(e) { want.min(256) } else { want }
}

/// Avoid flashing a type icon between photos or videos (issue 3667). A new export
/// at the same path must not keep the picture it replaced (#4192).
fn hold_between_same_kind(shown: &Option<(PathBuf, Entry)>, next: &Option<(PathBuf, Entry)>) -> bool {
    match (shown, next) {
        (Some((old, a)), Some((new, b))) => {
            let kind = icons::category(a);
            kind == icons::category(b) && (old != new || a.is_cloud_placeholder() == b.is_cloud_placeholder())
                && (kind != Category::Image || old != new
                || (a.size == b.size && a.modified_ms == b.modified_ms && a.created_ms == b.created_ms))
        }
        _ => false,
    }
}

/// F5 also invalidates a held photo when an editor preserved its size and timestamp (#4192).
fn hold_generation(dir: &Path, e: &Entry) -> u32 {
    if icons::category(e) == Category::Image { crate::image_cache::picture_generation(dir, &e.name) } else { 0 }
}

/// What [`Preview::set_target`] does with the item the workspace now points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetDecision {
    /// Nothing changed in a way the pane shows: keep the stored entry and its picture.
    Same,
    /// The same path, size and timestamps, but the entry's name or localized label changed (a rename's
    /// listing just landed, issue 3526): keep the picture and text open and refresh the stored
    /// entry only, so the name line follows. A reload here would flash the pane for no reason.
    Renamed,
    /// A different item, or the same path with new contents: the full reload below.
    New,
}

/// Whether the pane keeps, refreshes or reloads for `next` beside the entry it already shows.
fn target_decision(shown: &Option<(PathBuf, Entry)>, next: &Option<(PathBuf, Entry)>) -> TargetDecision {
    match (shown, next) {
        (Some((a, ea)), Some((b, eb))) if a == b && ea.modified_ms == eb.modified_ms && ea.size == eb.size
            // Downloading or freeing a cloud file can leave both dates and its size unchanged (#1745).
            && ea.is_cloud_placeholder() == eb.is_cloud_placeholder()
            && (ea.created_ms == eb.created_ms || icons::category(eb) != Category::Image) => {
            if ea.shown() == eb.shown() { TargetDecision::Same } else { TargetDecision::Renamed }
        }
        (None, None) => TargetDecision::Same,
        _ => TargetDecision::New,
    }
}

/// The folder to measure again because the listing was refreshed (F5) while the item stayed the same: a change inside a folder
/// often shows in neither the time nor the size the listing has for it, so the pane kept the old size (issue 5465). None for a
/// folder whose size was not asked for yet: it goes on waiting for its button.
fn measured_again(refreshed: bool, decision: TargetDecision, size: &Option<(PathBuf, Option<rf_win::foldersize::FolderSize>)>) -> Option<PathBuf> {
    if !refreshed || decision == TargetDecision::New {
        return None;
    }
    size.as_ref().map(|(path, _)| path.clone())
}

impl Preview {
    pub fn new(images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        Self {
            target: None,
            text: None,
            pdf: None,
            spans: None,
            folder_size: None,
            refreshed: false,
            media: None,
            _media_task: None,
            size_cancel: Default::default(),
            images,
            _task: None,
            internet: None,
            small_only: false,
            _small_only_task: None,
            downloaded: None,
            _internet_task: None,
            handlers: Default::default(),
            scroll: ScrollHandle::new(),
            host: None,
            occluded: false,
            window_hidden: false,
            _visibility_sub: None,
            large: false,
            ql_box: Default::default(),
            extra: None,
            folder: None,
            tree: FolderTree::default(),
            peek_hover: None,
            peek_hover_pending: None,
            _peek_hover_task: None,
            peek_click: None,
            peek_text: None,
            peek_ready: None,
            _peek_task: None,
            _extra_task: None,
            player: None,
            resume: None,
            #[cfg(windows)]
            settle_jpeg: None,
            #[cfg(windows)]
            adjacent: None,
            #[cfg(windows)]
            adjacent_bounds: None,
            #[cfg(windows)]
            warm: None,
            #[cfg(windows)]
            power_watch: None,
            #[cfg(windows)]
            draft: None,
            #[cfg(windows)]
            draft_task: None,
            last_thumb: None,
            histogram: None,
            archive_copy: None,
            _archive_task: None,
            in_archive: false,
            archive_cancel: Default::default(),
            contents_cancel: Default::default(),
            fetching: false,
            play_wait: None,
            changed_at: std::time::Instant::now(),
            _hold_task: None,
            _autoplay_task: None,
            _picture_save: None,
            wide: None,
            trace: Default::default(),
            ts_video: None,
            pair: None,
            diff: None,
        }
    }

    /// The two files selected in the list, or none (issue 1915). A diff that was asked for stays only while the same two are.
    pub fn set_pair(&mut self, pair: Option<(PathBuf, PathBuf)>, cx: &mut Context<Self>) {
        // only with the setting on (off by default): the bar would come up for any two files
        let pair = pair.filter(|_| cx.global::<crate::settings::Settings>().preview_compare);
        if self.pair == pair {
            return;
        }
        if self.diff.as_ref().is_some_and(|(shown, _)| Some(shown) != pair.as_ref()) {
            self.diff = None;
        }
        self.pair = pair;
        cx.notify();
    }

    /// Lets the temporary picture go. Dropping the `Arc` alone would leave it in the window's sprite atlas, one for every photo
    /// passed on the way (see `ImageCache::release_evicted`, which waits for the end of the update for the same reason).
    #[cfg(windows)]
    fn free_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(im) = self.draft.take() {
            cx.defer(move |cx| cx.drop_image(im, None));
        }
    }

    /// The thumbnail to draw for `e`, with a short hold between files of one kind.
    fn thumb_or_hold(&mut self, dir: &Path, e: &Entry, size: u32, bounds: Option<(u32, u32)>, cx: &mut Context<Self>) -> Option<std::sync::Arc<RenderImage>> {
        // an item inside an archive: its extracted copy, once there
        let copy_dir = self
            .archive_copy
            .as_ref()
            .filter(|(p, _)| p.parent() == Some(dir) && p.file_name().is_some_and(|n| n.to_string_lossy() == *e.name))
            .and_then(|(_, real)| real.parent().map(Path::to_path_buf));
        let dir = copy_dir.as_deref().unwrap_or(dir);
        let wants = has_picture_to_ask(e);
        let want = pane_ask_px(e, size);
        #[cfg(windows)]
        let local_jpeg = wants && !e.is_cloud_placeholder() && !e.is_dir()
            && (4 << 20..=32 << 20).contains(&e.size)
            && (e.ext.eq_ignore_ascii_case("jpg") || e.ext.eq_ignore_ascii_case("jpeg"))
            && !rf_win::ftp::is_remote(dir) && !rf_win::sftp::is_sftp(dir)
            && !crate::nav_touch::may_hold_archive(dir) && copy_dir.is_none();
        // On key repeat let the draft run, but keep the urgent workers free
        // for the photo the user stops on. Never postpone a cached revisit.
        #[cfg(windows)]
        let defer = local_jpeg && self.settle_jpeg.is_some() && !self.images.read(cx).pane_photo_cached(dir, e, want);
        #[cfg(windows)]
        let wants = wants && !defer;
        if wants {
            self.trace.asked(want, true, self.last_thumb.is_some());
        }
        // (the pane's picture is what the user waits for: it is not made behind the list's own tiles)
        let (thumb, source) = if wants { self.images.update(cx, |c, cx| c.pane_picture(dir, e, want, bounds, cx)) } else { (None, None) };
        // Neither a held picture nor an icon tells us anything about the selected photo.
        if let (Some(im), Some(source)) = (&thumb, source) && !self.large && self.wide.is_none() && matches!(icons::category(e), Category::Image)
            && cx.global::<crate::settings::Settings>().preview_histogram
        {
            histogram::Histogram::request(&mut self.histogram, im, source, cx);
        } else {
            self.histogram = None;
        }
        // Ask for the selected picture first. A change of selection drops the task.
        #[cfg(windows)]
        if want <= 1024 && copy_dir.is_none() && (thumb.is_some() || (wants && self.adjacent.as_ref().is_some_and(|(_, early)| *early)))
            && let Some((next, early)) = self.adjacent.take()
        {
            self.power_watch.get_or_insert_with(rf_win::sysstatus::power::watch_energy_saver);
            let directory = dir.to_path_buf();
            let bounds = self.adjacent_bounds;
            self.warm = Some(cx.spawn(async move |this, cx| {
                if !early {
                    cx.background_executor().timer(std::time::Duration::from_millis(110)).await;
                }
                let drive = directory.clone();
                if !cx.background_executor().spawn(async move {
                    rf_win::sysstatus::power::can_prefetch() && rf_win::organize::on_fixed_drive(&drive)
                }).await {
                    return;
                }
                let _ = this.update(cx, |pv, cx| {
                    if cx.global::<crate::settings::Settings>().preview_prefetch_jpeg
                        && (!early || !pv.images.read(cx).picture_waiting())
                        && (bounds.is_some() || !pv.images.read(cx).pane_photo_cached(&directory, &next, want))
                    {
                        pv.images.update(cx, |cache, cx| { let _ = cache.pane_picture(&directory, &next, want, bounds, cx); });
                    }
                });
            }));
        }
        match thumb {
            Some(im) => {
                #[cfg(windows)]
                {
                    self.draft_task = None;
                    self.free_draft(cx);
                }
                self.trace.shown();
                self.last_thumb = Some((im.clone(), hold_generation(dir, e)));
                Some(im)
            }
            #[cfg(windows)]
            None if local_jpeg => {
                let generation = hold_generation(dir, e);
                if self.draft_task.as_ref().is_none_or(|(g, _)| *g != generation) {
                    self.free_draft(cx);
                    let path = dir.join(&*e.name);
                    let len = e.size;
                    let work = cx.background_spawn(async move { rf_win::dc_thumb::pane_draft(&path, len) });
                    self.draft_task = Some((generation, cx.spawn(async move |this, cx| {
                        let Some(b) = work.await else { return };
                        let Some(im) = crate::image_cache::to_render_image(&b) else { return };
                        let _ = this.update(cx, |pv, cx| {
                            if crate::preview_trace::on() {
                                crate::preview_trace::mark(&format!("JPEG draft ready after {:.1} ms", pv.changed_at.elapsed().as_secs_f64() * 1000.));
                            }
                            pv.free_draft(cx);
                            pv.draft = Some(im);
                            cx.notify();
                        });
                        cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                        let _ = this.update(cx, |pv, cx| {
                            pv.free_draft(cx);
                            cx.notify();
                        });
                    })));
                }
                self.draft.clone().or_else(|| {
                    let (picture, generation) = self.last_thumb.as_ref()?;
                    (self.changed_at.elapsed() < HOLD && *generation == hold_generation(dir, e)).then(|| picture.clone())
                })
            }
            None if wants && self.changed_at.elapsed() < HOLD => {
                let (picture, generation) = self.last_thumb.as_ref()?;
                (*generation == hold_generation(dir, e)).then(|| picture.clone())
            }
            None => None,
        }
    }

    fn render_large(&mut self, path: PathBuf, e: Entry, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_window(window);
        let cat = self.effective_category(&path, &e);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let real = self.real_of(&path);
        let pdf = self.own_pdf(real.as_ref(), &e, p.hover, cx);
        let handler = pdf.is_none() && !self.is_hidden() && real.is_some() && self.wants_handler(&path, &e, cx);
        let text = self.text.as_ref().filter(|(tp, _)| *tp == path).map(|(_, t)| t.clone());
        // audio / video: our player, as in the pane
        let playable = !handler && self.playable(&path, &e);
        let video = matches!(cat, Category::Video);
        self.maybe_autoplay(&path, cat, playable, real.as_ref(), window, cx);
        let video_on = playable && video && !self.is_hidden() && self.player.as_ref().is_some_and(|pl| pl.path == path && pl.started);
        let visual: AnyElement = if video_on {
            let me = cx.entity().downgrade();
            let hp = path.clone();
            div()
                .size_full()
                .bg(gpui::black())
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let _ = me.update(cx, |pv, cx| pv.place_video(hp.clone(), bounds, window, cx));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
        } else if let Some(pages) = pdf {
            pages
        } else if handler {
            let me = cx.entity().downgrade();
            let hp = real.unwrap_or_else(|| path.clone());
            div()
                .size_full()
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let _ = me.update(cx, |pv, _| pv.place_host(hp.clone(), bounds, window));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
        } else if let Some(text) = text {
            self.hide_host();
            div()
                .id("ql-text")
                .size_full()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .p_4()
                .rounded(theme::RADIUS_SM)
                .bg(p.content_bg)
                .text_sm()
                .map(|d| match text {
                    PreviewText::Markdown(doc) => doc.in_pane(d, window),
                    PreviewText::Office(t) => d.child(office_text("ql-md-office", &t, is_sheet(&e), &p, window, cx)),
                    PreviewText::Plain(t) if is_table(&e) => d.child(table_preview("ql-table", &t, &e.ext, &p)),
                    PreviewText::Plain(t) => d.font_family("Cascadia Mono")
                        .child(code_text(&t, self.spans.as_ref().filter(|(sp, _)| *sp == path).map(|(_, s)| s.as_ref()), window, cx)),
                })
                .into_any_element()
        } else {
            self.hide_host();
            let thumb = self.thumb_or_hold(&dir, &e, 1280, None, cx);
            match thumb {
                Some(im) => {
                    // fit by hand: GPUI sizes images by their aspect ratio from the width, which
                    // overflows a wide box with a tall image
                    let s = im.size(0);
                    let (iw, ih) = ((s.width.0 as f32).max(1.), (s.height.0 as f32).max(1.));
                    let (bw, bh) = self.ql_box.get();
                    let k = (bw / iw).min(bh / ih);
                    // (a program's or a shortcut's own icon is a 256 px picture of the file, not a photo to stretch over the window:
                    //  drawn at one image pixel per screen pixel at most — issue 3290)
                    let k = if icons::has_own_icon(&e) { k.min(window.scale_factor()) } else { k };
                    let me = cx.entity().downgrade();
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            canvas(
                                move |bounds, _, cx| {
                                    let b = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                                    let _ = me.update(cx, |pv, cx| {
                                        if pv.ql_box.get() != b {
                                            pv.ql_box.set(b);
                                            cx.notify();
                                        }
                                    });
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .children((bw > 0.).then(|| img(im).w(px(iw * k)).h(px(ih * k))))
                        .into_any_element()
                }
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match self.images.update(cx, |c, cx| c.file_placeholder(&dir, &e, 256, false, cx)) {
                        Some(icon) => img(icon).size(px(160.)).object_fit(ObjectFit::Contain).into_any_element(),
                        None => Icon::new(icons::icon_for(cat)).size(px(160.)).text_color(theme::kind_color(cat, p.dark)).into_any_element(),
                    })
                    .into_any_element(),
            }
        };
        // one line: type · size · the first media facts (resolution, duration…)
        let mut facts = vec![icons::type_label(&e).to_string()];
        if !e.is_dir() {
            facts.push(format::size(e.size));
        }
        if let Some((mp, list)) = &self.media {
            if *mp == path {
                facts.extend(list.iter().take(2).map(|(_, v)| v.clone()));
            }
        }
        facts.push(format::datetime(e.modified_ms));
        v_flex()
            .size_full()
            .gap_3()
            // absolute child = a definite box, so `contain` fits instead of overflowing
            .child(div().flex_1().min_h_0().w_full().relative().overflow_hidden().child(div().absolute().inset_0().child(visual)))
            .when(playable, |c| c.child(self.render_player_bar(&p, video, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_baseline()
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(crate::rtl::display_text(&e.name)))
                    .child(div().text_sm().text_color(p.text_secondary).child(facts.join(" · "))),
            )
            .into_any_element()
    }

    /// Whether the hosted preview / video window must stay hidden (pane covered or window minimized/hidden).
    pub(super) fn is_hidden(&self) -> bool {
        host_hidden(self.occluded, self.window_hidden)
    }

    /// The workspace reports each frame whether the pane is shown and uncovered.
    pub fn set_occluded(&mut self, occluded: bool) {
        if occluded && !self.occluded {
            self.hide_host();
            self._autoplay_task = None;
            // a video window would float over the menu / dialog: stop (audio may keep playing)
            if self.player.as_ref().is_some_and(|pl| pl.rect.is_some()) {
                self.stop_player();
            }
        }
        self.occluded = occluded;
    }

    /// Reacts to the hosting window being minimized, hidden or restored (issue 4315).
    /// GPUI pauses frames while a window is minimized, so `Workspace::render` cannot hide the
    /// native preview host; `observe_window_visibility` still runs on minimize and restore.
    fn set_window_visible(&mut self, visible: bool, owner: Option<isize>, cx: &mut Context<Self>) {
        let hidden = !visible;
        if self.window_hidden == hidden {
            return;
        }
        self.window_hidden = hidden;
        if hidden {
            let had_host = self.host.take().is_some();
            self._autoplay_task = None;
            if self.player.as_ref().is_some_and(|pl| pl.rect.is_some()) {
                self.stop_player_for(owner);
            }
            if let Some(owner) = owner {
                rf_win::preview_host::hide_for_owner(owner);
            } else if had_host {
                rf_win::preview_host::detach_for_hide();
                rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
            }
        } else {
            self.invalidate_host();
            cx.notify();
        }
    }

    fn maybe_autoplay(&mut self, path: &Path, cat: Category, playable: bool, real: Option<&PathBuf>, window: &Window, cx: &mut Context<Self>) {
        let s = cx.global::<crate::settings::Settings>();
        let Some(video) = should_autoplay(cat, s.preview_autoplay_video, s.preview_autoplay_audio) else { return };
        if !playable || self.is_hidden() || self.player.is_some() || self._autoplay_task.is_some() || real.is_none() {
            return;
        }
        let Some(owner) = Self::owner(window) else { return };
        let target_path = path.to_path_buf();
        self._autoplay_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(80)).await;
            let _ = this.update(cx, |pv, cx| {
                pv._autoplay_task = None;
                if pv.is_hidden() || pv.player.is_some() {
                    return;
                }
                if pv.target.as_ref().is_some_and(|(p, _)| *p == target_path) && pv.real_of(&target_path).is_some() {
                    pv.player_start(video, owner, cx);
                }
            });
        }));
    }

    /// The window moved: re-send the host position on the next frame.
    pub fn invalidate_host(&mut self) {
        if let Some((_, r)) = &mut self.host {
            *r = [i32::MIN; 4];
        }
    }

    /// The drive is about to be ejected: drop a target on it (a hosted preview handler keeps
    /// the file open, which would block the removal).
    pub fn release_drive(&mut self, letter: char, cx: &mut Context<Self>) {
        if self.target.as_ref().is_some_and(|(p, _)| crate::workspace::on_drive(p, letter)) {
            self.hide_host();
            self.set_target(None, cx);
            cx.notify();
        }
    }

    fn hide_host(&mut self) {
        if self.host.take().is_some() {
            rf_win::preview_host::detach_for_hide();
            rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
        }
    }

    /// Like [`hide_host`], scoping the host hide to `owner` when given so another window's
    /// preview is not disturbed.
    fn hide_host_for(&mut self, owner: Option<isize>) {
        if self.host.take().is_some() {
            if let Some(owner) = owner {
                rf_win::preview_host::hide_for_owner(owner);
            } else {
                rf_win::preview_host::detach_for_hide();
                rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
            }
        }
    }

    /// Stops our player (and hides its video).
    fn stop_player(&mut self) {
        self.stop_player_for(None);
    }

    /// Like [`stop_player`], scoping the host hide to `owner` when given so another window's
    /// preview is not disturbed.
    fn stop_player_for(&mut self, owner: Option<isize>) {
        let Some(pl) = self.player.take() else { return };
        if !pl.started {
            return;
        }
        let in_host = pl.in_host();
        // (remembered for the one file that played last; a file played to its end starts over)
        if let Some(st) = pl.state {
            match left_at(st.position, st.duration) {
                Some(at) => self.resume = Some((pl.path, at, st.duration)),
                None if self.resume.as_ref().is_some_and(|r| r.0 == pl.path) => self.resume = None,
                None => {}
            }
        }
        // A pane video owns its own popup, which closes with PlayerUi.
        if !in_host {
            return;
        }
        if let Some(owner) = owner {
            rf_win::preview_host::hide_for_owner(owner);
        } else {
            rf_win::preview_host::detach_for_hide();
            rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
        }
    }

    /// The file on disk for the target `path`: itself, or for an item inside an archive its extracted copy (None until it is there).
    ///
    /// WHY (rustyfiles Discord, 2026-11-24: "MP3 & MP4 files inside archives" showed in DirectLook and not in the pane): a Windows
    /// preview handler and our player were both handed the path inside the archive, which no program can open.
    fn real_of(&self, path: &Path) -> Option<PathBuf> {
        if !self.in_archive {
            return Some(path.to_path_buf());
        }
        self.archive_copy.as_ref().filter(|(v, _)| v == path).map(|(_, real)| real.clone())
    }

    /// Extracts the target (an item inside an archive) in the background, after `rest` when given; `copy_arrived` takes the result.
    fn fetch_copy(&mut self, path: PathBuf, rest: Option<std::time::Duration>, cx: &mut Context<Self>) {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.archive_cancel = cancel.clone();
        self.fetching = true;
        self._archive_task = Some(cx.spawn(async move |this, cx| {
            if let Some(rest) = rest {
                cx.background_executor().timer(rest).await;
            }
            let p2 = path.clone();
            let work = cx.background_spawn(async move { crate::archive_view::real_copy_with(&p2, &|| cancel.load(std::sync::atomic::Ordering::Relaxed)) });
            let real = work.await;
            let _ = this.update(cx, |v, cx| v.copy_arrived(path, real, cx));
        }));
    }

    /// The extraction of `path` ended (None: it failed).
    fn copy_arrived(&mut self, path: PathBuf, real: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(e) = self.target.as_ref().filter(|(t, _)| *t == path).map(|(_, e)| e.clone()) else { return };
        self.fetching = false;
        let play = self.play_wait.take();
        cx.notify();
        let Some(real) = real else { return };
        self.archive_copy = Some((path.clone(), real.clone()));
        // the length, the resolution and the like are read from the copy
        if is_rich(&e) {
            let work = cx.background_spawn(async move { preview_properties(&real) });
            let p = path.clone();
            self._media_task = Some(cx.spawn(async move |this, cx| {
                let props = work.await;
                let _ = this.update(cx, |v, cx| {
                    if v.target.as_ref().is_some_and(|(tp, _)| *tp == p) {
                        v.media = Some((p, props));
                        cx.notify();
                    }
                });
            }));
        }
        // (where Windows has a preview handler for the type, the pane now shows that instead of our player)
        if let Some((video, owner)) = play {
            if self.is_hidden() || !self.wants_handler(&path, &e, cx) {
                self.player_start(video, owner, cx);
            }
        }
    }

    fn effective_category(&self, path: &Path, e: &Entry) -> Category {
        category_for_ts(path, e, self.ts_video.as_ref())
    }

    /// Audio / video with no Windows preview handler: our own player.
    fn playable(&self, path: &Path, e: &Entry) -> bool {
        is_playable_entry(path, e, self.ts_video.as_ref())
    }

    fn owner(window: &Window) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
            _ => None,
        }
    }

    fn screen_rect(bounds: Bounds<Pixels>, window: &Window) -> [i32; 4] {
        let scale = window.scale_factor();
        let origin = window.bounds().origin;
        [
            ((f32::from(origin.x) + f32::from(bounds.origin.x)) * scale).round() as i32,
            ((f32::from(origin.y) + f32::from(bounds.origin.y)) * scale).round() as i32,
            ((f32::from(origin.x) + f32::from(bounds.origin.x + bounds.size.width)) * scale).round() as i32,
            ((f32::from(origin.y) + f32::from(bounds.origin.y + bounds.size.height)) * scale).round() as i32,
        ]
    }

    /// Physical screen rect for the visible portion of `bounds`, or `None` when scrolled or
    /// clipped completely out of view (including sub-pixel slivers that round to zero).
    fn visible_screen_rect(bounds: Bounds<Pixels>, window: &Window) -> Option<[i32; 4]> {
        let shown = visible_part(bounds, window)?;
        let r = Self::screen_rect(shown, window);
        (r[2] > r[0] && r[3] > r[1]).then_some(r)
    }

    /// Play / pause pressed.
    fn player_toggle(&mut self, video: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = self.target.clone() else { return };
        let Some(owner) = Self::owner(window) else { return };
        if self.real_of(&path).is_none() {
            // inside an archive and not extracted yet: Play fetches it first, whatever its size (as DirectLook does)
            self.play_wait = Some((video, owner));
            if !self.fetching {
                self.fetch_copy(path, None, cx);
            }
            cx.notify();
            return;
        }
        self.player_start(video, owner, cx);
    }

    /// Starts, pauses or goes on with the target, whose file is on disk (`real_of`).
    fn player_start(&mut self, video: bool, owner: isize, cx: &mut Context<Self>) {
        let Some((path, _)) = self.target.clone() else { return };
        let Some(media) = self.real_of(&path) else { return };
        let resume_at = self.resume.as_ref().filter(|r| r.0 == path).map(|r| r.1);
        let pl = self.player.get_or_insert_with(|| PlayerUi { path: path.clone(), started: false, video: None, sound: None, mf: false, failed: false, rect: None, state: None, bar: Default::default(), resume_at, _poll: None });
        if video && !pl.mf {
            if let Some(player) = &pl.video {
                player.toggle();
            } else if !pl.started {
                // The next frame supplies the video's screen coordinates.
                pl.started = true;
                pl.failed = false;
            }
            cx.notify();
            return;
        }
        if !video && !pl.mf && own_sound(&path) {
            if pl.sound.take().is_some() {
                // (the helper lets the file go; Play opens it again at this place)
                if let Some(st) = pl.state.as_mut() {
                    st.playing = false;
                }
                pl._poll = None;
                cx.notify();
                return;
            }
            let left = self.resume.as_ref().filter(|r| r.0 == path).map(|r| (r.1, r.2));
            let from = pl.state.map(|s| (s.position, s.duration)).or(left).and_then(|(at, len)| sound_from(at, len));
            pl.started = true;
            pl.sound = crate::sound_helper::play(media.clone(), 1.0);
            if let (Some(sound), Some(place)) = (&pl.sound, from) {
                sound.seek(place);
            }
            self.poll_sound(media, owner, cx);
            cx.notify();
            return;
        }
        if pl.state.is_some_and(|s| s.playing) {
            rf_win::sta::run_preview(|_| rf_win::preview_host::media_pause());
        } else if pl.mf {
            let rect = pl.rect.map(host_rect);
            rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play(owner, &media, rect));
        } else {
            pl.started = true;
            let from = pl.resume_at.take();
            rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play_from(owner, &media, None, from));
        }
        self.poll_host(cx);
        cx.notify();
    }

    /// Follows our own player's sound for the bar and the time, until it stops.
    fn poll_sound(&mut self, media: PathBuf, owner: isize, cx: &mut Context<Self>) {
        const EVERY: std::time::Duration = std::time::Duration::from_millis(100);
        /// A file that has not begun after this many looks (5 s) is left to Windows' player.
        const LOOKS: u32 = 50;
        let Some(pl) = self.player.as_mut() else { return };
        pl._poll = Some(cx.spawn(async move |this, cx| {
            let mut waited = 0u32;
            loop {
                cx.background_executor().timer(EVERY).await;
                let media = media.clone();
                let alive = this.update(cx, |pv, cx| {
                    let Some(pl) = pv.player.as_mut() else { return false };
                    let Some(sound) = &pl.sound else {
                        // (the helper's thread could not be started)
                        pl._poll = None;
                        pv.sound_to_windows(media, owner, cx);
                        return false;
                    };
                    let begun = sound.place().map(|place| (f64::from(place), f64::from(sound.seconds())));
                    let over = sound.over();
                    let before = pl.state;
                    let mut goes_on = !over;
                    match begun {
                        Some((place, seconds)) => {
                            goes_on &= place < SOUND_END;
                            pl.state = Some(rf_win::preview_host::MediaState { playing: goes_on, position: place * seconds, duration: seconds });
                        }
                        None => {
                            waited += 1;
                            goes_on &= waited < LOOKS;
                        }
                    }
                    if !goes_on {
                        pl.sound = None;
                        pl._poll = None; // drops this task after the update
                    }
                    if pl.state != before || !goes_on {
                        cx.notify();
                    }
                    if !goes_on && begun.is_none() {
                        pv.sound_to_windows(media, owner, cx);
                    }
                    goes_on
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Our own player could not begin this sound: Windows' player gets it, as it did before there was a choice.
    fn sound_to_windows(&mut self, media: PathBuf, owner: isize, cx: &mut Context<Self>) {
        let Some(pl) = self.player.as_mut() else { return };
        log::info!("preview: our own player did not begin this sound; Windows' player is asked");
        pl.mf = true;
        let from = pl.resume_at.take();
        rf_win::preview_host::begin_show(owner);
        rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play_from(owner, &media, None, from));
        self.poll_host(cx);
        cx.notify();
    }

    /// Follows the preview host's player for the bar and the time.
    fn poll_host(&mut self, cx: &mut Context<Self>) {
        let Some(pl) = self.player.as_mut() else { return };
        if pl._poll.is_none() {
            pl._poll = Some(cx.spawn(async move |this, cx| {
                // stops after ~2 s without playback (idle: no wake-ups); Play starts it again
                let mut idle = 0u32;
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                    let (tx, rx) = futures::channel::oneshot::channel();
                    rf_win::sta::run_preview(move |_| {
                        let _ = tx.send(rf_win::preview_host::media_state());
                    });
                    let st = rx.await.ok().flatten();
                    idle = if st.is_some_and(|s| s.playing) { 0 } else { idle + 1 };
                    let alive = this.update(cx, |pv, cx| {
                        let Some(pl) = pv.player.as_mut() else { return false };
                        if pl.state != st {
                            pl.state = st;
                            cx.notify();
                        }
                        if idle >= 8 {
                            pl._poll = None; // drops this task after the update
                            return false;
                        }
                        true
                    });
                    if !matches!(alive, Ok(true)) {
                        break;
                    }
                }
            }));
        }
    }

    /// Keeps the video window over `bounds`; the first call starts playback. MFPlay can fault in the Direct3D 9 video
    /// renderer, taking down the file manager: the pane asks DirectLook's D3D11 player first, and leaves audio alone.
    fn place_video(&mut self, path: PathBuf, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if self.is_hidden() || !window.is_visible() {
            return;
        }
        let Some(r) = Self::visible_screen_rect(bounds, window) else {
            if self.player.as_ref().is_some_and(|p| p.path == path && p.started && p.rect.is_some()) {
                self.stop_player_for(Self::owner(window));
            }
            return;
        };
        let Some(owner) = Self::owner(window) else { return };
        let Some(media) = self.real_of(&path) else { return };
        let Some(pl) = self.player.as_mut().filter(|p| p.path == path && p.started) else { return };
        let before = pl.rect.replace(r);
        if before == Some(r) {
            return;
        }
        if pl.mf {
            let rect = host_rect(r);
            if before.is_some() {
                rf_win::sta::run_preview(move |_| rf_win::preview_host::media_reposition(rect));
                return;
            }
            let from = pl.resume_at.take();
            rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play_from(owner, &media, Some(rect), from));
            self.poll_host(cx);
            return;
        }
        if let Some(player) = &pl.video {
            player.reposition(r);
            return;
        }
        if pl._poll.is_some() {
            return;
        }
        let job = cx.background_spawn(async move { RdVideo::prepare_preview(&media, owner, r) });
        // Changing selection drops the task along with the old PlayerUi.
        pl._poll = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let started = this.update(cx, |pv, cx| {
                let Some(pl) = pv.player.as_mut().filter(|p| p.path == path && p.started) else { return false };
                let Some(rect) = pl.rect else { return false };
                let player = match result {
                    Ok(player) => player,
                    Err(e) => {
                        pl.fall_back(&e);
                        cx.notify();
                        return false;
                    }
                };
                player.show_preview(rect, pl.resume_at.take());
                pl.video = Some(player);
                cx.notify();
                true
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let alive = this.update(cx, |pv, cx| {
                    let Some(pl) = pv.player.as_mut().filter(|p| p.path == path) else { return false };
                    let Some(player) = &pl.video else { return false };
                    let state = player.state();
                    // (what the graphics card cannot decode is known only once the picture is asked for, after the open)
                    if let Some(e) = &state.error {
                        pl.resume_at = Some(state.position).filter(|at| *at > 0.0).or(pl.resume_at);
                        pl.fall_back(e);
                        cx.notify();
                        return false;
                    }
                    if state.closed {
                        pl.video_error("video window closed");
                        cx.notify();
                        return false;
                    }
                    for event in player.take_events() {
                        if matches!(event, crate::look::viewers::rd_video::WindowEvent::Click) {
                            player.toggle();
                        }
                    }
                    let st = rf_win::preview_host::MediaState { playing: state.playing, position: state.position, duration: state.duration };
                    if pl.state != Some(st) {
                        pl.state = Some(st);
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Play / pause, a seek bar and the time, under the visual.
    fn render_player_bar(&self, p: &Palette, video: bool, cx: &mut Context<Self>) -> AnyElement {
        if video && self.player.as_ref().is_some_and(|pl| pl.failed) {
            return div().text_sm().text_color(p.text_secondary).child(t!("Bu dosya oynatılamıyor")).into_any_element();
        }
        // (before Play is pressed on a file that was left part way: the bar and the time stand where it will go on)
        let left = || {
            let (path, at, len) = self.resume.as_ref()?;
            self.target.as_ref().is_some_and(|(t, _)| t == path).then_some(rf_win::preview_host::MediaState { playing: false, position: *at, duration: *len })
        };
        let st = self.player.as_ref().and_then(|pl| pl.state).or_else(left);
        let playing = st.is_some_and(|s| s.playing);
        let (pos, dur) = st.map_or((0.0, 0.0), |s| (s.position, s.duration));
        let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let clock = |t: f64| {
            let t = t.max(0.0) as u64;
            if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
        };
        // before the first Play: the length from the file's properties ("Süre", 00:01:23)
        let known_len = self
            .media
            .as_ref()
            .filter(|(mp, _)| self.target.as_ref().is_some_and(|(t, _)| t == mp))
            .and_then(|(_, list)| list.iter().find(|(k, _)| *k == "Süre"))
            .and_then(|(_, v)| v.split(':').try_fold(0u64, |acc, part| part.trim().parse::<u64>().ok().map(|n| acc * 60 + n)))
            .map(|secs| secs as f64);
        let bar_cell = self.player.as_ref().map(|pl| pl.bar.clone()).unwrap_or_default();
        let bar_for_click = bar_cell.clone();
        // Reuse the grid's isolated helper and cache for audio waveforms (#6383); falls back to the thin bar while loading.
        // (under the same switch as the grid's: reading one starts a helper process, and it is off by default)
        let wave = (!video && !self.in_archive && cx.global::<crate::settings::Settings>().sound_waves)
            .then(|| self.target.as_ref())
            .flatten()
            .filter(|(_, e)| crate::sound_tiles::is_sound(e))
            .and_then(|(path, e)| crate::sound_tiles::wave(path, e, cx.entity_id(), cx));
        let wave_len = wave.as_ref().map(|w| f64::from(w.seconds)).filter(|&s| s > 0.0);
        let has_wave = wave.as_ref().is_some_and(|w| !w.peaks.is_empty());
        let seek_visual: AnyElement = match wave {
            Some(w) if !w.peaks.is_empty() => {
                let peaks = w.peaks;
                let rest = p.text.opacity(0.22);
                let accent = p.accent;
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        let Some((bars, pitch, bar_w)) = waveform_layout(width, peaks.len()) else { return };
                        if height <= 0.0 {
                            return;
                        }
                        let middle = f32::from(bounds.origin.y) + height / 2.0;
                        for (i, value) in crate::sound_tiles::bar_heights(&peaks, bars).into_iter().enumerate() {
                            let tall = ((0.12 + 0.88 * value) * height * 0.9).max(2.0);
                            let left = f32::from(bounds.origin.x) + i as f32 * pitch;
                            let color = if (i as f32 + 0.5) / bars as f32 <= frac { accent } else { rest };
                            window.paint_quad(fill(Bounds::new(point(px(left), px(middle - tall / 2.0)), size(px(bar_w), px(tall))), color));
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            _ => div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(p.pressed)
                .child(crate::rtl::from_the_left(div()).h_full().rounded_full().bg(p.accent).w(relative(frac)))
                .into_any_element(),
        };
        h_flex()
            .w_full()
            .h(px(36.))
            .gap_2()
            .items_center()
            .child(
                rf_ui::a11y::button(div().id("pl-toggle"), if playing { t!("Duraklat") } else { t!("Oynat") })
                    .size(px(32.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(p.accent)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    // (a member of an archive is being extracted for Play: the button waits)
                    .child(Icon::new(if self.play_wait.is_some() { L::LoaderCircle } else if playing { L::Pause } else { L::Play }).size(icon::MD).text_color(Hsla::white()))
                    .on_click(cx.listener(move |this, _, window, cx| this.player_toggle(video, window, cx))),
            )
            .child(
                div()
                    .id("pl-seek")
                    .flex_1()
                    .h(px(if has_wave { 32. } else { 16. }))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(seek_visual)
                    .child(
                        canvas(
                            move |bounds, _, _| bar_cell.set(Some(bounds)),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            let Some(b) = bar_for_click.get() else { return };
                            let w = f32::from(b.size.width).max(1.0);
                            let f = ((f32::from(e.position.x) - f32::from(b.origin.x)) / w).clamp(0.0, 1.0) as f64;
                            if let Some(pl) = this.player.as_mut().filter(|pl| pl.started) {
                                if let Some(player) = &pl.video {
                                    player.seek_fraction(f);
                                } else if let Some(sound) = &pl.sound {
                                    sound.seek(f as f32);
                                } else if own_sound(&pl.path) && !pl.mf {
                                    // (paused: Play goes on from the place set below)
                                } else if !video || pl.mf {
                                    rf_win::sta::run_preview(move |_| rf_win::preview_host::media_seek(f));
                                }
                                if let Some(st) = pl.state.as_mut() {
                                    st.position = st.duration * f;
                                }
                                cx.notify();
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(format!("{} / {}", clock(pos), if dur > 0.0 { clock(dur) } else { known_len.or(wave_len).map_or_else(|| "–".to_string(), clock) })),
            )
            .into_any_element()
    }

    /// The box a PDF is drawn in by rustyfiles itself: its pages, or nothing yet while it is opened (off the interface thread).
    /// None when it is not ours to draw. `real`: the file on disk.
    fn own_pdf(&mut self, real: Option<&PathBuf>, e: &Entry, bg: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        let real = real.filter(|_| own_pdf_for(cx.global::<crate::settings::Settings>().preview_pdf_own, e))?;
        if self.pdf.as_ref().is_none_or(|(p, _)| p != real) {
            let path = real.clone();
            let open = cx.background_spawn(async move { crate::look::viewers::pdf::open_pdf(path, std::time::Duration::from_secs(120)) });
            let path = real.clone();
            let _task = cx.spawn(async move |this, cx| {
                let opened = open.await;
                let _ = this.update(cx, |v, cx| {
                    let pages = crate::look::viewers::pdf::pane_view(opened, bg, cx);
                    v.pdf = Some((path, pages.map_or(OwnPdf::Refused, OwnPdf::Shown)));
                    cx.notify();
                });
            });
            self.pdf = Some((real.clone(), OwnPdf::Opening { _task }));
        }
        let pages = match &self.pdf.as_ref()?.1 {
            OwnPdf::Refused => return None,
            OwnPdf::Opening { .. } => None,
            OwnPdf::Shown(pages) => Some(pages.clone()),
        };
        self.hide_host();
        Some(div().size_full().overflow_hidden().rounded(theme::RADIUS).bg(bg).children(pages).into_any_element())
    }

    /// Whether the text shown for `path` is an Office file read by rustyfiles itself (one downloaded from the internet).
    fn read_by_us(&self, path: &Path) -> bool {
        self.internet.as_ref().is_some_and(|(ip, marked)| ip == path && *marked == Some(true))
    }

    /// Whether the line "downloaded from the internet" goes over `path`'s text: it was read here because Office refuses it.
    fn shows_downloaded_note(&self, path: &Path) -> bool {
        self.read_by_us(path) && self.downloaded.as_deref() == Some(path)
    }

    /// Whether `path` should go to a Windows preview handler (Office, PDF, video, fonts…):
    /// everything we don't preview ourselves, when a handler is registered.
    fn wants_handler(&mut self, path: &Path, e: &Entry, cx: &mut Context<Self>) -> bool {
        // HTML is text-like, but the built-in text/code preview would show its source.
        // Let a registered system preview handler render the page instead, where the user turned that on.
        let html = html_page_for(cx.global::<crate::settings::Settings>().preview_html_page, e);
        if e.is_dir() || e.is_cloud_placeholder() || matches!(icons::category(e), Category::Image)
            || (is_text_like(e) && !html)
        {
            return false;
        }
        // An Office file downloaded from the internet: its handler refuses it, so it gets its text instead (`internet`). While that
        // is being read the handler waits too, so Word or Excel is not started for a file it will not show.
        if self.internet.as_ref().is_some_and(|(ip, marked)| ip == path && *marked != Some(false)) {
            return false;
        }
        let ext = e.ext.to_string();
        if ext.is_empty() {
            return false;
        }
        // Design files show the picture saved inside them (their thumbnail): CorelDRAW's preview
        // handler draws only the page, an empty sheet when the design sits beside it.
        if rf_win::design::is_design_ext(&ext) && !handler_before_saved_picture(&ext) {
            return false;
        }
        let playable = self.playable(path, e);
        match self.handlers.get(&ext) {
            Some(Some(rf_win::preview_host::HandlerLookup::Found(_))) => true,
            Some(_) => false,
            None => {
                self.handlers.insert(ext.clone(), None);
                let p = path.to_path_buf();
                let task = cx.background_spawn(async move { rf_win::preview_host::lookup_handler(&p) });
                cx.spawn(async move |this, cx| {
                    let lookup = task.await;
                    let _ = this.update(cx, |pv, cx| {
                        let ok = matches!(lookup, rf_win::preview_host::HandlerLookup::Found(_));
                        // Report clearly broken preview-handler registrations once per extension
                        // per session in the Status Center, while keeping the icon fallback (issue 2280).
                        // Skip types our built-in media player handles so we don't claim preview is unavailable.
                        let notice = (!playable)
                            .then(|| REPORTED_BROKEN_HANDLERS.with(|r| broken_handler_notice(&lookup, &mut r.borrow_mut())))
                            .flatten();
                        pv.handlers.insert(ext, Some(lookup));
                        if let Some((title, body)) = notice {
                            crate::status_center::start(cx, title, move |_| Err(anyhow::anyhow!(body)));
                        }
                        if ok {
                            cx.notify();
                        }
                    });
                })
                .detach();
                false
            }
        }
    }

    /// Shows / moves the hosted preview over `bounds` (window coordinates).
    fn place_host(&mut self, path: PathBuf, bounds: Bounds<Pixels>, window: &Window) {
        if self.is_hidden() || !window.is_visible() {
            return;
        }
        let Some(r) = Self::visible_screen_rect(bounds, window) else {
            self.hide_host_for(Self::owner(window));
            return;
        };
        if self.host.as_ref().is_some_and(|(p, rr)| *p == path && *rr == r) {
            return;
        }
        let Some(owner) = Self::owner(window) else { return };
        let same_file = self.host.as_ref().is_some_and(|(p, _)| *p == path);
        self.host = Some((path.clone(), r));
        let dark = Palette::for_window(window).dark;
        #[cfg(windows)]
        let rect = windows::Win32::Foundation::RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] };
        #[cfg(not(windows))]
        let rect = r;
        if same_file {
            rf_win::sta::run_preview(move |_| rf_win::preview_host::reposition(rect));
        } else {
            let epoch = rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| {
                let colors = if dark {
                    rf_win::preview_host::Colors { background: 0x2B2B2B, text: 0xF0F0F0 }
                } else {
                    rf_win::preview_host::Colors { background: 0xF9F9F9, text: 0x1B1B1B }
                };
                rf_win::preview_host::show_gen(epoch, owner, &path, rect, &colors);
            });
        }
    }

    /// The lines of the property block, in order (label, value): the same for the pane at the right and at the bottom.
    fn property_rows(&self, path: &Path, e: &Entry, cx: &App) -> Vec<(&'static str, String)> {
        // (on request and not asked for yet: no size line, the button below asks for it)
        let waits = cx.global::<crate::settings::Settings>().preview_folder_size_on_request && self.folder_size.as_ref().is_none_or(|(fp, _)| fp != path);
        let folder_size = if e.is_dir() && crate::archive_view::folder_has_size(path) && !waits {
            let on_disk = cx.global::<crate::settings::Settings>().folder_size_on_disk;
            Some(match &self.folder_size {
                Some((fp, Some(fs))) if fp == path => {
                    let shown = if on_disk { fs.allocated.unwrap_or(fs.bytes) } else { fs.bytes };
                    format!("{} · {} {}, {} {}", format::size(shown), group(fs.files), t!("dosya"), group(fs.dirs), t!("klasör"))
                }
                _ => t!("Hesaplanıyor…").to_string(),
            })
        } else {
            None
        };
        let media = self.media.as_ref().filter(|(mp, _)| mp == path).map_or(&[][..], |(_, list)| list.as_slice());
        item_property_rows(path, e, folder_size, media)
    }

    /// The workspace tells the pane every frame where it sits: Some((w, h)) = at the bottom with that box, None = at the right.
    pub fn set_wide(&mut self, wide: Option<(f32, f32)>, cx: &mut Context<Self>) {
        if self.wide != wide {
            self.wide = wide;
            cx.notify();
        }
    }

    /// The listing was refreshed. Nothing is measured here: a closed pane is not fed, and walks the folder once it is shown again.
    pub fn listing_refreshed(&mut self) {
        self.refreshed = true;
    }

    pub(crate) fn set_browsing_target(&mut self, target: Option<(PathBuf, Entry)>, folder: &Entity<crate::folder_view::FolderView>, cx: &mut Context<Self>) {
        self.folder = Some(folder.downgrade());
        #[cfg(windows)]
        let enabled = cx.global::<crate::settings::Settings>().preview_prefetch_jpeg && std::env::var_os("RUSTYFILES_NO_PREFETCH").is_none();
        #[cfg(windows)]
        if !enabled {
            self.warm = None;
            self.adjacent = None;
            self.power_watch = None;
        }
        #[cfg(windows)]
        let next = if enabled && matches!(target_decision(&self.target, &target), TargetDecision::New) {
            target.as_ref().and_then(|(path, entry)| {
                if !crate::folder_view::is_photo(&entry.ext)
                    || path.starts_with(r"\") || crate::nav_touch::may_hold_archive(path)
                    || rf_win::ftp::is_remote(path) || rf_win::sftp::is_sftp(path) || entry.is_cloud_placeholder() { return None; }
                next_picture(self.target.as_ref().map(|(old, _)| old.as_path()), path, entry, folder.read(cx).photo_neighbours(path)?)
            })
        } else { None };
        self.set_target(target, cx);
        #[cfg(windows)]
        if next.is_some() { self.adjacent = next; }
    }

    /// Called by the workspace whenever the focused item may have changed.
    pub fn set_target(&mut self, target: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        let decision = target_decision(&self.target, &target);
        if let Some(path) = measured_again(std::mem::take(&mut self.refreshed), decision, &self.folder_size) {
            self.size_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.start_folder_size(path, cx);
        }
        match decision {
            TargetDecision::Same => return,
            TargetDecision::Renamed => {
                // The same file, but the name it is drawn under has changed: a rename whose listing has
                // just landed (issue 3526), or a folder's localized label arriving. The picture and the
                // text already open belong to this path and stay; only the stored entry is refreshed, so
                // the name line shows the new name instead of the one from before the rename. Comparing
                // only path, size and time used to drop this update, leaving the pane one rename behind.
                if let (Some((_, eb)), Some((_, stored))) = (&target, &mut self.target) {
                    *stored = eb.clone();
                }
                cx.notify();
                return;
            }
            TargetDecision::New => {
                self.tree = FolderTree::default();
                self.peek_hover = None;
                self.peek_hover_pending = None;
                self._peek_hover_task = None;
                self.peek_click = None;
                self.peek_text = None;
                self.peek_ready = None;
                self._peek_task = None;
            }
        }
        self.histogram = None;
        // A video poster must not stand in for a document while its handler is being looked up.
        if !hold_between_same_kind(&self.target, &target) {
            self.last_thumb = None;
        } else if let (Some((_, generation)), Some((path, entry))) = (&mut self.last_thumb, &target)
            && self.target.as_ref().is_some_and(|(old, _)| old != path)
            && let Some(dir) = path.parent()
        {
            // A named refresh belongs to one file. Compare future refreshes with the
            // incoming file's generation, never with its neighbour's.
            *generation = hold_generation(dir, entry);
        }
        if should_reset_scroll(&self.target, &target) {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        #[cfg(windows)]
        {
            self.draft_task = None;
            self.free_draft(cx);
            self.adjacent = None;
            self.warm = None;
            // Dropping the timer on a new selection cancels the previous request.
            let repeat = self.changed_at.elapsed() < std::time::Duration::from_millis(100)
                && matches!((&self.target, &target), (Some((old, _)), Some((path, e)))
                    if old != path && (4 << 20..=32 << 20).contains(&e.size)
                        && (e.ext.eq_ignore_ascii_case("jpg") || e.ext.eq_ignore_ascii_case("jpeg")));
            self.settle_jpeg = repeat.then(|| cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(62)).await;
                let _ = this.update(cx, |pv, cx| {
                    pv.settle_jpeg = None;
                    cx.notify();
                });
            }));
        }
        // the same file with another size or date: it is being written
        let changed = matches!((&self.target, &target), (Some((old, _)), Some((path, _))) if old == path);
        self.target = target;
        self.changed_at = std::time::Instant::now();
        if let Some((_, e)) = &self.target {
            self.trace.selected(&e.ext, e.size);
        }
        // redraw once the hold is over: the icon then shows if the thumbnail still isn't there
        self._hold_task = self.last_thumb.as_ref().map(|_| cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOLD).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
        self.stop_player();
        self.pdf = None;
        self._autoplay_task = None;
        self._task = None;
        self.ts_video = None;
        self.spans = None;
        self.media = None;
        self._media_task = None;
        self.extra = None;
        self._extra_task = None;
        self.contents_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        // (an extraction still running for the previous target stops)
        self.archive_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        self._archive_task = None;
        self.fetching = false;
        self.play_wait = None;
        // by the path alone (no disk access on the UI thread): a parent named like an archive
        let in_archive = self.target.as_ref().is_some_and(|(path, _)| path.ancestors().skip(1).any(|a| a.as_os_str().len() > 3 && crate::archive_view::is_browsable(a)));
        self.in_archive = in_archive;
        self.small_only = false;
        self._small_only_task = None;
        if let Some((path, e)) = &self.target
            && e.ext.eq_ignore_ascii_case("ai")
            && !e.is_dir()
            && !e.is_cloud_placeholder()
            && !in_archive
        {
            let p = path.clone();
            let work = cx.background_spawn(async move { rf_win::design::has_only_small_picture(&p) });
            // (a new selection drops the task)
            self._small_only_task = Some(cx.spawn(async move |this, cx| {
                if work.await {
                    let _ = this.update(cx, |v, cx| {
                        v.small_only = true;
                        cx.notify();
                    });
                }
            }));
        }
        self.internet = None;
        self.downloaded = None;
        self._internet_task = None;
        let reader = cx.global::<crate::settings::Settings>().preview_office_reader;
        let always = self.target.as_ref().is_some_and(|(_, e)| match reader {
            crate::settings::OfficeReader::Downloaded => false,
            crate::settings::OfficeReader::Sheets => is_sheet(e),
            crate::settings::OfficeReader::All => true,
        });
        if let Some((path, e)) = &self.target
            && is_office_doc(e)
            && !e.is_dir()
            && !e.is_cloud_placeholder()
            && !in_archive
            && e.size > 0
        {
            // Downloaded from the internet? Then read it here (Office's handler would refuse it, see `internet`); with the setting,
            // every Office file is.
            self.internet = Some((path.clone(), None));
            let (p, ext) = (path.clone(), e.ext.to_string());
            let work = cx.background_spawn(async move {
                let downloaded = rf_win::preview_host::from_the_internet(&p);
                if !downloaded && !always {
                    return (false, false, None);
                }
                let mut head = [0u8; 8];
                let n = std::fs::File::open(&p).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
                let md = rf_win::docs::kind_of(&ext, &head[..n])
                    .and_then(|kind| rf_win::docs::read(&p, kind, &|s| crate::i18n::t(s).to_string()).ok())
                    .map(|doc| match doc {
                        rf_win::docs::Doc::Markdown(md) => md,
                        rf_win::docs::Doc::Html(html) => crate::look::viewers::markdown::html_page_as_text(&html),
                    })
                    .map(|md| PreviewText::Office(md.into()));
                (true, downloaded, md)
            });
            let p = path.clone();
            self._internet_task = Some(cx.spawn(async move |this, cx| {
                let (read, downloaded, md) = work.await;
                let _ = this.update(cx, |v, cx| {
                    if v.internet.as_ref().is_some_and(|(ip, _)| *ip == p) {
                        // a file read only because of the setting, that could not be read, still gets Office's preview
                        v.internet = Some((p.clone(), Some(read && (downloaded || md.is_some()))));
                        v.downloaded = downloaded.then(|| p.clone());
                        if let Some(md) = md {
                            v.text = Some((p, md));
                        }
                        cx.notify();
                    }
                });
            }));
        }
        if let Some((path, e)) = &self.target {
            let p = path.clone();
            let work: Option<Task<Option<Extra>>> = if e.is_cloud_placeholder() {
                None
            } else if e.is_dir() {
                // with the setting on, what is in the folder (issue 4163); read off this thread, and not to the end when the
                // selection goes on
                let s = cx.global::<crate::settings::Settings>();
                s.preview_folder_contents.then(|| {
                    let shown = folder_filter(s);
                    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    self.contents_cancel = stop.clone();
                    cx.background_spawn(async move {
                        let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
                        let (rows, total) = list_folder_rows(&p, &shown, &stopped)?;
                        Some(Extra::Folder(rows, total))
                    })
                })
            } else if crate::archive_view::is_browsable(path) {
                // Given up when the selection goes on, and an archive that is still being written is listed once it rests. Each size it
                // grew to started another reading of it beside the ones before, which all went on to the end (issue 8945: a tar of
                // 18 GB, every processor core busy, also after the tab was closed).
                let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.contents_cancel = stop.clone();
                let rest = changed.then(|| cx.background_executor().timer(ARCHIVE_REST));
                Some(cx.background_spawn(async move {
                    if let Some(rest) = rest {
                        rest.await;
                    }
                    let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
                    let all = crate::archive_view::list_inside_until(&p, Path::new(""), &stopped).ok()?;
                    let total = all.len();
                    // each name lowered once, not once per comparison
                    let v: Vec<(String, bool, u64, String)> = all.into_iter().map(|e| {
                        let name = e.name.to_string();
                        let lower = name.to_lowercase();
                        (name, e.is_dir(), e.size, lower)
                    }).collect();
                    let v: Vec<(String, bool, u64)> = first_sorted(v, LISTED, |a, b| b.1.cmp(&a.1).then_with(|| a.3.cmp(&b.3)))
                        .into_iter()
                        .map(|(name, dir, size, _)| (name, dir, size))
                        .collect();
                    Some(Extra::Archive(v, total))
                }))
            } else if &*e.ext == "lnk" {
                Some(cx.background_spawn(async move {
                    let s = rf_win::shortcut::resolve(&p).ok()?;
                    Some(Extra::Shortcut {
                        target: s.target.to_string_lossy().into_owned(),
                        args: s.args,
                        dir: s.working_dir.to_string_lossy().into_owned(),
                    })
                }))
            } else {
                None
            };
            if let Some(work) = work {
                let p = path.clone();
                self._extra_task = Some(cx.spawn(async move |this, cx| {
                    let r = work.await;
                    let _ = this.update(cx, |v, cx| {
                        if let Some(x) = r {
                            v.extra = Some((p, x));
                            cx.notify();
                        }
                    });
                }));
            }
        }
        if let Some((path, e)) = &self.target {
            // (an item inside an archive: from its copy, in `copy_arrived`)
            if is_rich(e) && !e.is_dir() && !e.is_cloud_placeholder() && !in_archive {
                let p = path.clone();
                let p2 = path.clone();
                let work = cx.background_spawn(async move { preview_properties(&p2) });
                self._media_task = Some(cx.spawn(async move |this, cx| {
                    let props = work.await;
                    let _ = this.update(cx, |v, cx| {
                        if v.target.as_ref().is_some_and(|(tp, _)| *tp == p) {
                            v.media = Some((p, props));
                            cx.notify();
                        }
                    });
                }));
            }
        }
        self.size_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        self.folder_size = None;
        if let Some((path, e)) = &self.target {
            // a folder inside an archive has no size on disk to walk; with "on request" set, it waits for the pane's button
            // (discussion 1127: a big folder or a share was walked just by being selected)
            let on_request = cx.global::<crate::settings::Settings>().preview_folder_size_on_request;
            if e.is_dir() && crate::archive_view::folder_has_size(path) && !on_request {
                self.start_folder_size(path.clone(), cx);
            }
        }
        if let Some((path, e)) = self.target.clone() {
            // pictures, sound, video and the other pictured files inside an archive: extracted, then the thumbnail, a Windows preview
            // handler and our player all work on the copy
            let shown = icons::has_thumbnail(&e) || matches!(icons::category(&e), Category::Video | Category::Audio);
            if in_archive && !e.is_dir() && shown {
                use crate::archive_view::PaneCopy;
                match crate::archive_view::pane_copy(e.size) {
                    PaneCopy::AtOnce => self.fetch_copy(path.clone(), None, cx),
                    PaneCopy::Rested => self.fetch_copy(path.clone(), Some(crate::archive_view::PREVIEW_REST), cx),
                    PaneCopy::Asked => {}
                }
            }
        }
        // the colours the pane draws code with follow the theme the pane itself is drawn in (issue 3679)
        let dark = match crate::settings::theme_override() {
            crate::settings::ThemePref::Light => false,
            crate::settings::ThemePref::Dark | crate::settings::ThemePref::Black => true,
            crate::settings::ThemePref::System => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
        };
        if let Some((path, e)) = &self.target {
            if !e.is_dir() && e.ext.eq_ignore_ascii_case("ts") && e.size > 0 && !e.is_cloud_placeholder() && (!in_archive || e.size <= crate::archive_view::PREVIEW_EXTRACT_MAX) {
                let path = path.clone();
                let p2 = path.clone();
                let read = cx.background_spawn(async move {
                    let real = if p2.exists() { Some(p2.clone()) } else { crate::archive_view::real_copy(&p2) };
                    match real {
                        Some(r) if crate::video_thumb::is_video_file(&r) => (true, None, None),
                        Some(r) => {
                            let text = read_text_head(&r).map(|t| rf_core::textload::break_long_lines(t, TEXT_LINE_LIMIT));
                            let spans = text.as_deref().and_then(|t| crate::look::viewers::text::syntax_highlight(&p2, t, dark));
                            (false, text, spans)
                        }
                        None => (false, None, None),
                    }
                });
                self._task = Some(cx.spawn(async move |this, cx| {
                    let (is_video, text, spans) = read.await;
                    let _ = this.update(cx, |v, cx| {
                        v.ts_video = Some((path.clone(), is_video));
                        v.text = text.map(|t| (path.clone(), PreviewText::Plain(t.into())));
                        v.spans = spans.map(|s| (path, std::sync::Arc::new(s)));
                        cx.notify();
                    });
                }));
            } else if !e.is_dir() && is_text_like(e) && e.size > 0 && !e.is_cloud_placeholder() && (!in_archive || e.size <= crate::archive_view::PREVIEW_EXTRACT_MAX) {
                let path = path.clone();
                let p2 = path.clone();
                let md = is_markdown(e);
                let read = cx.background_spawn(async move {
                    // inside an archive: the extracted copy (small members only)
                    let real = if p2.exists() { Some(p2.clone()) } else { crate::archive_view::real_copy(&p2) };
                    // (Markdown without HTML blocks: they close the app, see `html_blocks_as_text`; GitHub's alerts as titled quotes,
                    // as DirectLook shows them, Discord 2026-12-09)
                    real.and_then(|r| read_text_head(&r)).map(|t| {
                        if md {
                            (PreviewText::Markdown(crate::look::viewers::markdown::parse(&t)), None)
                        } else {
                            let t = rf_core::textload::break_long_lines(t, TEXT_LINE_LIMIT);
                            let spans = crate::look::viewers::text::syntax_highlight(&p2, &t, dark);
                            (PreviewText::Plain(t.into()), spans)
                        }
                    })
                });
                self._task = Some(cx.spawn(async move |this, cx| {
                    let text = read.await;
                    let _ = this.update(cx, |v, cx| {
                        let (text, spans) = match text {
                            Some((t, s)) => (Some(t), s),
                            None => (None, None),
                        };
                        v.text = text.map(|t| (path.clone(), t));
                        v.spans = spans.map(|s| (path, std::sync::Arc::new(s)));
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }
}

impl Preview {
    /// Opens or closes a folder in the Folder contents tree; its children are read off the UI thread the first time.
    fn toggle_folder_tree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.tree.open.remove(&path) {
            // (a folder that could not be read is tried again when it is opened again)
            if matches!(self.tree.children.get(&path), Some(None)) {
                self.tree.children.remove(&path);
            }
            cx.notify();
            return;
        }
        self.tree.open.insert(path.clone());
        if self.tree.children.contains_key(&path) || self.tree.loading.contains(&path) {
            cx.notify();
            return;
        }
        self.tree.loading.insert(path.clone());
        cx.notify();
        let shown = folder_filter(cx.global::<crate::settings::Settings>());
        let root = self.target.as_ref().map(|(p, _)| p.clone());
        let p = path.clone();
        let work = cx.background_spawn(async move { list_folder_rows(&p, &shown, &|| false) });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |v, cx| {
                let still = v.target.as_ref().is_some_and(|(p, _)| root.as_deref() == Some(p.as_path()));
                if !still {
                    return;
                }
                v.tree.loading.remove(&path);
                v.tree.children.insert(path, r);
                cx.notify();
            });
        })
        .detach();
    }

    /// The pointer has rested on a file row of the Folder contents tree: after a short dwell its picture shows in the visual
    /// box above the tree, until the pointer leaves.
    fn hover_peek_enter(&mut self, path: PathBuf, entry: Entry, cx: &mut Context<Self>) {
        if self.peek_hover.as_ref().is_some_and(|(p, _)| *p == path) || self.peek_hover_pending.as_ref().is_some_and(|p| *p == path) {
            return;
        }
        self.peek_hover_pending = Some(path.clone());
        let p = path.clone();
        self._peek_hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            let _ = this.update(cx, |v, cx| {
                if v.peek_hover_pending.as_ref().is_some_and(|q| *q == p) {
                    v.peek_hover_pending = None;
                    v.peek_hover = Some((path.clone(), entry));
                    v.refresh_peek_text(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn hover_peek_leave(&mut self, path: &Path, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.peek_hover_pending.as_deref() == Some(path) {
            self.peek_hover_pending = None;
            self._peek_hover_task = None;
            changed = true;
        }
        if self.peek_hover.as_ref().is_some_and(|(p, _)| p == path) {
            self.peek_hover = None;
            changed = true;
        }
        if changed {
            self.refresh_peek_text(cx);
            cx.notify();
        }
    }

    /// A single click on a file row of the Folder contents tree keeps its picture up; a second click on the same row puts the
    /// folder's own picture back. (Single clicks on folder rows toggle the tree; double clicks open the row as before.)
    fn toggle_click_peek(&mut self, path: PathBuf, entry: Entry, cx: &mut Context<Self>) {
        if self.peek_click.as_ref().is_some_and(|(p, _)| *p == path) {
            self.peek_click = None;
        } else {
            self.peek_click = Some((path, entry));
        }
        self.refresh_peek_text(cx);
        cx.notify();
    }

    fn clear_click_peek(&mut self, cx: &mut Context<Self>) {
        self.peek_click = None;
        self.refresh_peek_text(cx);
        cx.notify();
    }

    /// Reads the text of the file a peek shows, off the UI thread; a file already read stays as it is.
    fn refresh_peek_text(&mut self, cx: &mut Context<Self>) {
        let peek = self.peek_click.clone().or_else(|| self.peek_hover.clone());
        let Some((path, e)) = peek else {
            self.peek_text = None;
            self.peek_ready = None;
            self._peek_task = None;
            return;
        };
        if self.peek_ready.as_ref().is_some_and(|p| *p == path) || self.peek_text.as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        self.peek_text = None;
        self.peek_ready = None;
        self._peek_task = None;
        if e.is_dir() {
            return;
        }
        let p = path.clone();
        let e = e.clone();
        let work = cx.background_spawn(async move {
            let real = if p.exists() { Some(p.clone()) } else { crate::archive_view::real_copy(&p) };
            // (the listing's row has only the name, folder and size: the details need the times too)
            let meta = std::fs::metadata(&p).ok();
            let ms = |t: Option<std::time::SystemTime>| t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(e.size);
            let modified = meta.as_ref().map(|m| ms(m.modified().ok())).filter(|&v| v > 0).unwrap_or(e.modified_ms);
            let created = meta.as_ref().map(|m| ms(m.created().ok())).filter(|&v| v > 0).unwrap_or(e.created_ms);
            #[cfg(windows)]
            let attrs = {
                use std::os::windows::fs::MetadataExt;
                meta.as_ref().map(|m| m.file_attributes()).unwrap_or(e.attrs)
            };
            #[cfg(not(windows))]
            let attrs = e.attrs;
            let entry = Entry::new(&e.name, if e.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File }, size, modified, created, attrs);
            let text = if is_text_like(&e) && e.size > 0 && !entry.is_cloud_placeholder() {
                real.and_then(|r| read_text_head(&r)).map(|t| rf_core::textload::break_long_lines(t, TEXT_LINE_LIMIT))
            } else {
                None
            };
            (entry, text)
        });
        self._peek_task = Some(cx.spawn(async move |this, cx| {
            let (entry, t) = work.await;
            let _ = this.update(cx, |v, cx| {
                let same = v.peek_hover.as_ref().is_some_and(|(p, _)| *p == path) || v.peek_click.as_ref().is_some_and(|(p, _)| *p == path);
                if same {
                    if let Some((_, e)) = v.peek_hover.as_mut().filter(|(p, _)| *p == path) { *e = entry.clone(); }
                    if let Some((_, e)) = v.peek_click.as_mut().filter(|(p, _)| *p == path) { *e = entry; }
                    if v.peek_text.as_ref().is_none_or(|(tp, _)| *tp != path) {
                        v.peek_text = t.map(|t| (path.clone(), PreviewText::Plain(t.into())));
                    }
                    v.peek_ready = Some(path.clone());
                    cx.notify();
                }
            });
        }));
    }

    /// Walks `path` for the pane's folder size, on a background thread (the shared size cache); a newer target stops it.
    fn start_folder_size(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.size_cancel = cancel.clone();
        self.folder_size = Some((path.clone(), None));
        let p = path.clone();
        let work = cx.background_spawn(async move {
            let cache = size_cache();
            cache.get_or_compute(&p, &|| cancel.load(std::sync::atomic::Ordering::Relaxed), &mut |_| {}).ok()
        });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |v, cx| {
                if let (Some((cur, slot)), Some(r)) = (v.folder_size.as_mut(), r) {
                    if *cur == path {
                        *slot = Some(r);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
}

/// ComfyUI stores its whole graph in picture metadata and Windows hands it back as Title or
/// Comment. That graph belongs in Properties and not in the preview pane. Issue 2715.
fn media_value_is_machine_graph(value: &str) -> bool {
    let value = value.trim_start();
    if value.starts_with("Workflow:") || value.starts_with("Prompt:") {
        return true;
    }
    value.chars().count() > 200
        && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(value).is_ok()
}

pub(crate) fn item_property_rows(
    path: &Path,
    e: &Entry,
    folder_size: Option<String>,
    media: &[(&'static str, String)],
) -> Vec<(&'static str, String)> {
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut rows: Vec<(&'static str, String)> = vec![(t!("Tür"), icons::type_label(e).to_string())];
    if e.is_dir() && crate::archive_view::folder_has_size(path) {
        if let Some(size) = folder_size {
            rows.push((t!("Boyut"), size));
        }
    } else if !e.is_dir() {
        rows.push((t!("Boyut"), size_and_bytes(e.size)));
    }
    for (label, value) in media {
        if !media_value_is_machine_graph(value) {
            rows.push((crate::i18n::t(label), value.clone()));
        }
    }
    rows.push((t!("Değiştirilme"), format::datetime(e.modified_ms)));
    rows.push((t!("Oluşturulma"), format::datetime(e.created_ms)));
    // zero-width space after each separator: long paths wrap at folder boundaries
    rows.push((t!("Konum"), dir.to_string_lossy().replace('\\', "\\\u{200B}")));
    let mut flags = Vec::new();
    if e.is_hidden() {
        flags.push(t!("Gizli"));
    }
    if e.is_system() {
        flags.push(t!("Sistem"));
    }
    if e.attrs & rf_core::attrs::READONLY != 0 {
        flags.push(t!("Salt okunur"));
    }
    if e.is_cloud_placeholder() {
        flags.push(t!("Yalnızca çevrimiçi"));
    }
    if e.is_symlink() {
        flags.push(t!("Bağlantı"));
    }
    if !flags.is_empty() {
        rows.push((t!("Öznitelikler"), flags.join(", ")));
    }
    rows
}

/// The text of the pane with its code colours, from the same highlighter the Space preview uses (issue 3679: the pane showed
/// a code file as plain text while the Space preview coloured it). Plain text and text with right to left letters keep the
/// plain drawing: its right to left rows are laid out by rf-ui, which knows nothing of the colours.
fn code_text(text: &SharedString, spans: Option<&crate::look::viewers::text::Spans>, window: &Window, cx: &App) -> AnyElement {
    let Some(spans) = spans.filter(|s| !s.is_empty()) else {
        return rf_ui::text::plain_text(text, window, cx);
    };
    if crate::rtl::has_rtl(text) {
        return rf_ui::text::plain_text(text, window, cx);
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .children(text.lines().enumerate().map(|(i, line)| {
            let raw = spans.get(i).cloned().unwrap_or_default();
            let (line, raw) = crate::look::viewers::text::expand_tabs(line, &raw);
            let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = raw
                .into_iter()
                .filter(|(r, _)| r.end <= line.len() && line.is_char_boundary(r.start) && line.is_char_boundary(r.end))
                .map(|(r, c)| (r, HighlightStyle { color: Some(rgb(c).into()), ..Default::default() }))
                .collect();
            // (an empty line keeps its height)
            let shown = if line.is_empty() { " ".to_string() } else { line };
            div().child(StyledText::new(shown).with_highlights(highlights)).into_any_element()
        }))
        .into_any_element()
}

fn read_text_head(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; TEXT_LIMIT];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    // UTF-16 LE BOM: check before the null-byte binary sniff because ASCII characters in UTF-16 LE have zero high bytes.
    let s = if buf.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = buf[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else if buf.starts_with(&[0xFE, 0xFF]) {
        // (the same with the bytes of each letter the other way round)
        let u: Vec<u16> = buf[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else if buf.iter().take(4096).filter(|&&b| b == 0).count() > 2 {
        return None; // binary
    } else {
        // UTF-8 (with or without BOM), else the locale's legacy ANSI page (Turkish: Windows-1254)
        rf_win::encoding::decode_text(buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf))
    };
    // keep it light: at most 400 lines
    Some(s.lines().take(400).collect::<Vec<_>>().join("\n"))
}

/// Archive contents / shortcut target block of the pane. A folder's rows select the item in the file list they came from.
fn render_extra_sized(
    p: &Palette,
    x: &Extra,
    folder: &Option<WeakEntity<crate::folder_view::FolderView>>,
    tree: &FolderTree,
    folder_path: &Path,
    tall: bool,
    cx: &mut Context<Preview>,
) -> AnyElement {
    match x {
        Extra::Archive(list, total) | Extra::Folder(list, total) => {
            let title = if matches!(x, Extra::Folder(..)) { t!("Klasör içeriği") } else { t!("Arşiv içeriği") };
            // (an archive's items are not files on the disk: only a folder's rows open)
            let following = matches!(x, Extra::Folder(..));
            let flat: Vec<FolderRow> = if following {
                let mut out = Vec::new();
                flatten_folder_rows(list, folder_path, tree, 0, &mut out);
                out
            } else {
                list.iter().map(|(name, dir, size)| FolderRow { path: folder_path.join(name), name: name.clone(), dir: *dir, size: *size, depth: 0, open: false, note: false }).collect()
            };
            let rows = flat.into_iter().enumerate().map(|(i, row)| {
                let folder = folder.clone();
                let row_path = row.path.clone();
                let is_dir = row.dir;
                let toggle_path = row.path.clone();
                let hover_path = row.path.clone();
                let peek_entry = Entry::new(&row.name, if row.dir { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File }, row.size, 0, 0, 0);
                let hover_entry = peek_entry.clone();
                let chevron: AnyElement = if following && row.dir {
                    div()
                        .id(("pv-extra-toggle", i))
                        .w(px(14.))
                        .h(px(14.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.pressed))
                        .child(Icon::new(if row.open { L::ChevronDown } else { L::ChevronRight }).size(icon::XS).text_color(p.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_folder_tree(toggle_path.clone(), cx);
                            }),
                        )
                        .into_any_element()
                } else {
                    div().w(px(14.)).flex_shrink_0().into_any_element()
                };
                h_flex()
                    .id(("pv-extra-row", i))
                    .pl(px(row.depth as f32 * 12.))
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .when(following && !row.note, |d| {
                        d.cursor_pointer().hover(|s| s.bg(p.hover)).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                // (a single click stays: selecting the item would change the pane under the pointer
                                // before the second click arrives)
                                if ev.click_count >= 2 {
                                    this.clear_click_peek(cx);
                                    if let Some(folder) = folder.clone().and_then(|f| f.upgrade()) {
                                        folder.update(cx, |v, cx| v.open_preview_row(row_path.clone(), is_dir, cx));
                                    }
                                } else if !is_dir {
                                    this.toggle_click_peek(row_path.clone(), peek_entry.clone(), cx);
                                }
                            }),
                        )
                        .when(!row.dir, |d| {
                            d.on_hover(cx.listener(move |this, on: &bool, _, cx| {
                                if *on {
                                    this.hover_peek_enter(hover_path.clone(), hover_entry.clone(), cx);
                                } else {
                                    this.hover_peek_leave(&hover_path, cx);
                                }
                            }))
                        })
                    })
                    // (an archive's list has nothing to open, and keeps its rows at the edge)
                    .when(following, |d| d.child(chevron))
                    .when(!row.note, |d| {
                        d.child(Icon::new(if row.dir { L::Folder } else { L::File }).size(icon::XS).text_color(p.text_secondary))
                            .child(crate::rtl::cut_name(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap(), crate::rtl::display_text(&row.name)))
                            .children((!row.dir).then(|| div().text_color(p.text_tertiary).child(format::size(row.size))))
                    })
                    .when(row.note, |d| d.child(div().flex_1().min_w_0().text_color(p.text_tertiary).child(row.name)))
            });
            v_flex()
                .id("pv-archive")
                .w_full()
                // (its own height, and the pane scrolls: as the thing in the pane that could shrink, it was cut to a row or two)
                .when(!tall, |d| d.max_h(px(300.)).flex_shrink_0())
                .when(tall, |d| d.h_full())
                .overflow_y_scroll()
                .p_2()
                .gap_1()
                .rounded(theme::RADIUS_SM)
                .bg(p.tile_bg)
                .border_1()
                .border_color(p.border)
                .child(div().text_xs().text_color(p.text_secondary).child(format!("{title} — {}", crate::i18n::items(*total))))
                .children(rows)
                .into_any_element()
        }
        Extra::Shortcut { target, args, dir } => v_flex()
            .w_full()
            .gap_1p5()
            .child(prop_row(p, t!("Hedef"), target.replace('\\', "\\\u{200B}")))
            .when(!args.is_empty(), |d| d.child(prop_row(p, t!("Bağımsız değişkenler"), args.clone())))
            .when(!dir.is_empty(), |d| d.child(prop_row(p, t!("Başlangıç yeri"), dir.replace('\\', "\\\u{200B}"))))
            .into_any_element(),
    }
}

fn prop_row(p: &Palette, k: &'static str, v: String) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_2()
        .items_start()
        .text_xs()
        .child(div().w(px(92.)).flex_shrink_0().text_color(p.text_secondary).child(k))
        .child(div().flex_1().min_w_0().overflow_hidden().child(v))
}

/// The height of the bar over the pane while two files are selected (issue 1915): the column header's, which it stands beside.
fn pair_bar_height(cx: &App) -> f32 {
    crate::folder_view::header_height(cx.global::<crate::settings::Settings>())
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._visibility_sub.is_none() {
            self.window_hidden = !window.is_visible();
            self._visibility_sub = Some(cx.observe_window_visibility(window, |pv, visibility, window, cx| {
                pv.set_window_visible(visibility.is_visible(), Self::owner(window), cx);
            }));
        } else if window.is_visible() {
            self.window_hidden = false;
        } else {
            self.set_window_visible(false, Self::owner(window), cx);
        }
        tips_frame(window, cx);
        // two files selected: a bar over the pane offers their diff (issue 1915); Quick Look's pane is never given a pair
        let Some(pair) = self.pair.clone() else { return self.render_pane(window, cx) };
        let p = Palette::for_window(window);
        let diff = self.diff.as_ref().map(|(_, v)| v.clone());
        let body = match &diff {
            Some(v) => {
                // a Windows preview handler's own window would stay over the diff
                self.hide_host();
                v.clone().into_any_element()
            }
            None => {
                // the bottom pane lays its parts out from its height (`render_wide`): the bar takes its share of it
                let (wide, bar_h) = (self.wide, pair_bar_height(cx));
                self.wide = wide.map(|(w, h)| (w, (h - bar_h).max(0.)));
                let body = self.render_pane(window, cx);
                self.wide = wide;
                body
            }
        };
        v_flex()
            .size_full()
            .child(self.pair_bar(pair, diff.is_some(), &p, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

impl Preview {
    /// "2 files selected · Compare", or the two names and "Back to the preview" while their diff is shown.
    fn pair_bar(&self, pair: (PathBuf, PathBuf), shown: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let name = |x: &Path| x.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (label, words) =
            if shown { (format!("{}  ↔  {}", name(&pair.0), name(&pair.1)), t!("Önizlemeye dön")) } else { (t!("2 dosya seçili").to_string(), t!("Karşılaştır")) };
        h_flex()
            .w_full()
            .flex_shrink_0()
            .h(px(pair_bar_height(cx)))
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().text_color(p.text_secondary).child(label))
            .child(
                rf_ui::a11y::button(div().id("pair-compare"), words)
                    .flex_shrink_0()
                    .px_3()
                    .py(px(2.))
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .hover(|s| s.bg(p.pressed))
                    .cursor_pointer()
                    .text_sm()
                    .child(words)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.diff.take().is_none() {
                            // a song or a video of the file under the cursor stops: the pane no longer shows it
                            this.stop_player();
                            let (left, right) = pair.clone();
                            let view = cx.new(|cx| crate::look::viewers::compare::CompareView::new(left, right, cx));
                            this.diff = Some((pair.clone(), view));
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// Live resize of the picture at the right (issue 1133); the height is kept in the settings and written 400 ms after the drag
    /// settles, as the pane's width is.
    fn set_picture_height(&mut self, h: f32, cx: &mut Context<Self>) {
        let h = rf_core::previewpane::stored_picture_height(Some(h), rf_core::previewpane::PICTURE_DEFAULT_H);
        if cx.global::<crate::settings::Settings>().preview_picture_height.is_some_and(|cur| (cur - h).abs() < 0.5) {
            return;
        }
        cx.update_global::<crate::settings::Settings, _>(|s, _| s.preview_picture_height = Some(h));
        self._picture_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = cx.update(|cx| {
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                snapshot.save_in_background(|_| {});
            });
        }));
        cx.notify();
    }

    /// The pane as it is for one item (what `render` shows under the bar of a pair).
    fn render_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_window(window);
        // (restricted to its axis: a sideways wheel over a table turned into this column's own vertical scroll, so the whole pane
        // moved while the table scrolled)
        let mut col = v_flex().id("preview").size_full().p_3().gap_3().overflow_y_scroll().restrict_scroll_to_axis().track_scroll(&self.scroll);
        let Some((path, e)) = self.target.clone() else {
            self.hide_host();
            return col
                .items_center()
                .justify_center()
                .child(Icon::new(if self.wide.is_some() { L::PanelBottom } else { L::PanelRight }).size(px(32.)).text_color(p.text_tertiary))
                .child(div().text_sm().text_color(p.text_secondary).child(t!("Önizleme için bir öğe seçin")))
                .into_any_element();
        };
        if self.large {
            return self.render_large(path, e, window, cx);
        }
        if let Some(size) = self.wide {
            return self.render_wide(path, e, size, window, cx);
        }
        let cat = self.effective_category(&path, &e);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        // (hovering or clicking a file of the Folder contents tree shows it in the box above the tree)
        let peek = self.peek_click.clone().or_else(|| self.peek_hover.clone());
        let peek_text = self.peek_text.as_ref().filter(|(tp, _)| peek.as_ref().is_some_and(|(pp, _)| pp == tp)).map(|(_, t)| t.clone());
        let peek_name = peek.as_ref().map(|(_, pe)| pe.name.clone());
        let real = self.real_of(&path);
        let pdf = self.own_pdf(real.as_ref(), &e, p.hover, cx);
        let handler = pdf.is_none() && !self.is_hidden() && real.is_some() && self.wants_handler(&path, &e, cx);
        let playable = !handler && self.playable(&path, &e);
        let video = matches!(cat, Category::Video);
        self.maybe_autoplay(&path, cat, playable, real.as_ref(), window, cx);
        let video_on = playable && video && !self.is_hidden() && self.player.as_ref().is_some_and(|pl| pl.path == path && pl.started);
        // (an HTML file's text is read whatever is shown of it: it must not take the place of the page, issue 6544)
        let has_text = !(handler && html_page_for(true, &e)) && self.text.as_ref().is_some_and(|(tp, _)| *tp == path);
        // Without the file details under it the picture takes the pane's whole height, as Explorer's preview pane does (asked on the
        // rustyfiles Discord: "full half of the screen view would make it work like Windows"); a text or an archive's list below
        // keeps the fixed sizes.
        let fill = !cx.global::<crate::settings::Settings>().preview_details
            && !has_text
            && !self.extra.as_ref().is_some_and(|(xp, _)| *xp == path);
        // The picture's height at the right: dragged from the line under it (issue 1133); a document page starts taller than a picture.
        let picture_default = if handler || pdf.is_some() { rf_core::previewpane::PICTURE_HANDLER_DEFAULT_H } else { rf_core::previewpane::PICTURE_DEFAULT_H };
        let picture_h = rf_core::previewpane::stored_picture_height(cx.global::<crate::settings::Settings>().preview_picture_height, picture_default);
        let visual_box: AnyElement = if video_on {
            // our player draws the video here (its own window, kept over this box)
            let me = cx.entity().downgrade();
            let hp = path.clone();
            div()
                .w_full()
                .map(|d| if fill { d.flex_1().min_h(px(232.)) } else { d.h(px(picture_h)).flex_shrink_0() })
                .rounded(theme::RADIUS)
                .bg(gpui::black())
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let _ = me.update(cx, |pv, cx| pv.place_video(hp.clone(), bounds, window, cx));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
        } else if let Some(pages) = pdf {
            div().w_full().map(|d| if fill { d.flex_1().min_h(px(232.)) } else { d.h(px(picture_h)).flex_shrink_0() }).child(pages).into_any_element()
        } else if handler {
            // a Windows preview handler draws here (in its own window, kept over this box)
            let me = cx.entity().downgrade();
            let hp = real.unwrap_or_else(|| path.clone());
            div()
                .w_full()
                .map(|d| if fill { d.flex_1().min_h(px(232.)) } else { d.h(px(picture_h)) })
                .rounded(theme::RADIUS)
                .bg(p.hover)
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let _ = me.update(cx, |pv, _| pv.place_host(hp.clone(), bounds, window));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
        } else {
            self.hide_host();
            // as many pixels as the pane shows (issue 805: a fixed 384 px picture was blown up in a wide pane or on a 150 % screen)
            let want = {
                let st = cx.global::<crate::settings::Settings>();
                let logical = if st.preview_position.is_right() {
                    st.preview_width.max(picture_h)
                } else {
                    st.preview_height.max(st.preview_width)
                };
                pane_picture_px(logical * window.scale_factor())
            };
            let has_text = matches!(peek_text, Some(PreviewText::Plain(_)));
            let peek_ready = peek.as_ref().is_some_and(|(p, _)| self.peek_ready.as_ref().is_some_and(|q| q == p));
            let peek_cat = peek.as_ref().filter(|(_, pe)| !pe.is_dir()).map(|(pp, pe)| self.effective_category(pp, pe));
            let thumb = if has_text || (peek.is_some() && !peek_ready) {
                None
            } else if let Some((pp, pe)) = peek.as_ref().filter(|(_, pe)| !pe.is_dir()) {
                if pe.is_cloud_placeholder() {
                    None
                } else {
                    let pdir = pp.parent().map(Path::to_path_buf).unwrap_or_default();
                    let want = pane_ask_px(pe, want);
                    self.images.update(cx, |c, cx| c.pane_picture(&pdir, pe, want, None, cx)).0
                }
            } else {
                let st = cx.global::<crate::settings::Settings>();
                let bounds = |e: &Entry| {
                    if fill || !st.preview_position.is_right() {
                        return None;
                    }
                    // The column's left border and p_3 padding, and the picture's vertical inset below.
                    let width = st.preview_width - 1. - 1.5 * f32::from(window.rem_size());
                    png_bounds(e, width, picture_h - 12., window.scale_factor())
                };
                #[cfg(windows)]
                {
                    self.adjacent_bounds = self.adjacent.as_ref().and_then(|(next, _)| bounds(next));
                }
                let bounds = bounds(&e);
                self.thumb_or_hold(&dir, &e, want, bounds, cx)
            };
            // Settings › "Windows' icons while pictures load" › "Preview pane": what has no picture shows Windows' own big icon for its
            // type (a folder's, a program's own), as Explorer's preview pane does, instead of ours
            let preview_win_icons = !has_text && peek_cat.is_none() && peek.is_none() && cx.global::<crate::settings::Settings>().effective_windows_preview_icons().applies(e.is_dir());
            // (a program's, a shortcut's or a `.url`'s own icon is the file's own picture, not a placeholder for one still loading: it comes
            //  from `thumb_or_hold` whatever this setting says, so it is not asked for twice — issue 3290)
            let placeholder = if !has_text && peek.is_none() && thumb.is_none() && !icons::has_own_icon(&e) {
                self.images.update(cx, |c, cx| c.file_placeholder(&dir, &e, 256, preview_win_icons, cx))
            } else {
                None
            };
            // The picture keeps a 12 px breathing room inside its box, as it did before the box could be dragged taller.
            let image_h = (picture_h - 12.).max(0.);
            let shown_cat = peek_cat.unwrap_or(cat);
            let has_text = matches!(peek_text, Some(PreviewText::Plain(_)));
            let visual: AnyElement = if let Some(PreviewText::Plain(text)) = &peek_text {
                div()
                    .id("pv-peek-text")
                    .w_full()
                    .h_full()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p_2()
                    .font_family("Cascadia Mono")
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(code_text(text, None, window, cx))
                    .into_any_element()
            } else {
                match (thumb, placeholder) {
                    (Some(im), _) => img(im).w_full().map(|i| if fill { i.h_full() } else { i.h(px(image_h)) }).object_fit(ObjectFit::Contain).into_any_element(),
                    (None, Some(icon)) => img(icon).size(px(128.)).object_fit(ObjectFit::Contain).into_any_element(),
                    (None, None) if preview_win_icons => div().size(px(96.)).flex_shrink_0().into_any_element(),
                    (None, None) => Icon::new(icons::icon_for(shown_cat)).size(px(96.)).text_color(theme::kind_color(shown_cat, p.dark)).into_any_element(),
                }
            };
            let peek_badge = peek_name.clone().map(|name| {
                h_flex()
                    .absolute()
                    .bottom_2()
                    .left_2()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.tile_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(div().max_w(px(150.)).overflow_hidden().whitespace_nowrap().text_xs().text_color(p.text_secondary).child(crate::rtl::display_text(&name)))
                    .when(self.peek_click.is_some(), |d| {
                        d.child(
                            rf_ui::a11y::button(div().id("pv-peek-close"), t!("Kapat"))
                                .cursor_pointer()
                                .hover(|s| s.bg(p.pressed))
                                .child(Icon::new(L::X).size(icon::XS).text_color(p.text_secondary))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_click_peek(cx))),
                        )
                    })
                    .into_any_element()
            });
            div()
                .relative()
                .w_full()
                .map(|d| if fill { d.flex_1().min_h(px(232.)) } else { d.h(px(picture_h)) })
                .flex()
                .when(has_text, |d| d.items_start().justify_start())
                .when(!has_text, |d| d.items_center().justify_center())
                .rounded(theme::RADIUS)
                .bg(p.hover)
                .child(visual)
                .children(peek_badge)
                .into_any_element()
        };
        // a text file whose text is shown: no big type icon above it, the text takes the room (issue 800)
        // (as is an Office file's text read by rustyfiles: in the place of the page its handler would have drawn)
        let read_by_us = self.read_by_us(&path);
        let text_only = !playable && (!icons::has_thumbnail(&e) || read_by_us) && has_text;
        // A horizontal line under the picture starts a drag that makes the picture taller or shorter (issue 1133). Where the picture
        // fills the pane (no file details) there is no line: it already takes the pane's whole height.
        let resizable_picture = !fill && !text_only;
        col = col
            .when(!text_only, |c| {
                if !resizable_picture {
                    c.child(visual_box)
                } else {
                    c.child(
                        div()
                            .relative()
                            .w_full()
                            .flex_shrink_0()
                            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizePicture>, _, cx| {
                                let h = rf_core::previewpane::picture_height_from_drag(f32::from(e.event.position.y), f32::from(e.bounds.top()));
                                this.set_picture_height(h, cx);
                            }))
                            .child(visual_box)
                            .child(picture_resize_handle(&p)),
                    )
                }
            })
            .when(matches!(cat, Category::Image) && !handler, |c| {
                c.children(self.histogram.as_ref().and_then(|h| h.chart(&p)))
            })
            .when(playable, |c| c.child(self.render_player_bar(&p, video, cx)))
            .when(self.small_only, |c| c.child(small_only_note(&p)))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::rtl::display_text(&e.name)),
            );

        if let Some((_, text)) = &self.text {
            if has_text {
                // an Office file read here can be 16 sheets of 500 rows: its box shows a bar for how far down one is
                let sheet = read_by_us && is_sheet(&e);
                let down = (read_by_us && !sheet).then(|| window.use_keyed_state("preview-text-scroll", cx, |_, _| ScrollHandle::default()).read(cx).clone());
                let body = div()
                        .id("preview-text")
                        .w_full()
                        .when(!read_by_us, |d| d.max_h(px(if text_only { 640. } else { 360. })))
                        // an Office file's text is as tall as it is, and gives way (scrolling inside) when the pane has no room
                        // for it and the details under it (see the sheet's box below)
                        .when(read_by_us, |d| d.flex_shrink(1.).min_h_0())
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .when_some(down.as_ref(), |d, s| d.track_scroll(s))
                        .p_2()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.tile_bg)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .map(|d| match text {
                            PreviewText::Markdown(doc) => doc.in_pane(d, window),
                            // (a workbook has its own box, below)
                            PreviewText::Office(_) if sheet => d,
                            PreviewText::Office(t) => d.child(office_text("pv-md-office", t, false, &p, window, cx)),
                            PreviewText::Plain(t) if is_table(&e) => d.p_0().child(table_preview("pv-table", t, &e.ext, &p)),
                            PreviewText::Plain(t) => d.font_family("Cascadia Mono").text_color(p.text_secondary)
                                .child(code_text(t, self.spans.as_ref().filter(|(sp, _)| *sp == path).map(|(_, s)| s.as_ref()), window, cx)),
                        });
                col = col.when(self.shows_downloaded_note(&path), |c| c.child(downloaded_note(&p)));
                col = if let (true, PreviewText::Office(text)) = (sheet, text) {
                    // a workbook's sheet scrolls in a box of its own (`sheet_view`), of a fixed height: inside the text box, which
                    // scrolls itself, it grew to the whole sheet and the pane moved with it
                    col.child(
                        div()
                            .flex_none()
                            .w_full()
                            // as tall as the pane has room for, so the file's details stay in sight under it and the pane itself
                            // does not scroll as well (the user: "no double scrolling, and always the file info under it");
                            // its floor is for a short window, where the pane scrolls after all
                            .flex_1()
                            .min_h(px(220.))
                            .overflow_hidden()
                            .p_2()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.tile_bg)
                            .border_1()
                            .border_color(p.border)
                            .text_xs()
                            .child(sheet_view("pv-sheet", text, &p, window, cx)),
                    )
                } else {
                    col.child(div().relative().w_full().when(read_by_us, |d| d.flex().flex_col().flex_shrink(1.).min_h(px(160.))).child(body).when_some(down, |d, s| {
                        d.child(Scrollbar::vertical("preview-text-bar", &s, ScrollbarMode::Always))
                    }))
                };
            }
        }
        if let Some((xp, x)) = &self.extra {
            if *xp == path {
                col = col.child(render_extra_sized(&p, x, &self.folder, &self.tree, &path, false, cx));
            }
        }

        // (a peeked file's own details are shown, not the folder's)
        let (prop_path, prop_entry) = peek.as_ref().map(|(pp, pe)| (pp.clone(), pe.clone())).unwrap_or_else(|| (path.clone(), e.clone()));
        let mut props = v_flex().w_full().gap_1p5();
        for (k, v) in self.property_rows(&prop_path, &prop_entry, cx) {
            props = props.child(prop_row(&p, k, v));
        }
        let hash_section: Option<AnyElement> = if peek.is_some() {
            None
        } else if e.is_dir() {
            // a folder's size on request (discussion 1127): the button until it is asked for
            let asked = self.folder_size.as_ref().is_some_and(|(fp, _)| *fp == path);
            (cx.global::<crate::settings::Settings>().preview_folder_size_on_request && !asked && crate::archive_view::folder_has_size(&path)).then(|| {
                let path2 = path.clone();
                rf_ui::a11y::button(div().id("folder-size-btn"), t!("Boyutu hesapla"))
                    .px_3()
                    .py_1p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .hover(|s| s.bg(p.pressed))
                    .cursor_pointer()
                    .text_sm()
                    .child(t!("Boyutu hesapla"))
                    .on_click(cx.listener(move |this, _, _, cx| this.start_folder_size(path2.clone(), cx)))
                    .into_any_element()
            })
        } else if rf_win::sftp::is_sftp(&path) {
            // (no hashes for a file on an SFTP server: hashing reads the file, which is on the server, issue 1379)
            None
        } else {
            let path2 = path.clone();
            Some(
                rf_ui::a11y::button(div().id("hash-btn"), t!("Hash hesapla (MD5, SHA…)"))
                    .px_3()
                    .py_1p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .hover(|s| s.bg(p.pressed))
                    .cursor_pointer()
                    .text_sm()
                    .child(t!("Hash hesapla (MD5, SHA…)"))
                    // (the hashes open in Properties, on their own page: in the pane they squeezed the preview)
                    .on_click(cx.listener(move |this, _, _, cx| crate::properties_view::open_hashes(path2.clone(), this.images.clone(), cx)))
                    .into_any_element(),
            )
        };
        // (the details can be switched off: Settings, "File details in the preview")
        if !cx.global::<crate::settings::Settings>().preview_details {
            return self.with_scrollbar(col.into_any_element());
        }
        self.with_scrollbar(col.child(div().w_full().h(px(1.)).flex_shrink_0().bg(p.divider)).child(props).children(hash_section).into_any_element())
    }
}

impl Preview {
    /// The pane's column with the file list's scrollbar beside it (shown as the list's is: Settings › scrollbars).
    fn with_scrollbar(&self, body: AnyElement) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(body)
            .child(Scrollbar::vertical("preview-scrollbar", &self.scroll, crate::folder_view::scrollbar_mode()))
            .into_any_element()
    }
}

/// A size as the details say it: "2,4 MB (2.516.582 bayt)", the short form and the exact count of bytes. A size that is
/// below one unit is its count of bytes already, and it is said once: "14 bayt", not "14 bayt (14 bayt)".
pub(crate) fn size_and_bytes(n: u64) -> String {
    let short = format::size(n);
    if short.starts_with(&format!("{n} ")) { short } else { format!("{short} ({} {})", group(n), t!("bayt")) }
}

/// 1234567 → "1.234.567", with the thousands mark of the sizes beside it ("2,40 Mo (2 516 582 octets)" in French)
pub(crate) fn group(n: u64) -> String {
    let sep = rf_core::format::group_mark();
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

thread_local! {
    /// Extensions whose broken preview handler has already been reported to the Status Center this session (issue 2280).
    static REPORTED_BROKEN_HANDLERS: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Builds the Status Center `(title, body)` for a clearly broken preview-handler lookup,
/// recording the extension in `reported` so each broken file type is reported at most once
/// per session (issue 2280). Returns `None` for working/absent handlers or already-reported types.
fn broken_handler_notice(
    lookup: &rf_win::preview_host::HandlerLookup,
    reported: &mut std::collections::HashSet<String>,
) -> Option<(String, String)> {
    use rf_win::preview_host::HandlerLookup;
    let (ext, body_tmpl) = match lookup {
        HandlerLookup::EmptyKey { ext } => (
            ext,
            t!("Windows'ta {ext} dosyaları için bir önizleme işleyicisi kaydı var ama içi boş. Bu dosyaları önizleyen programı onarmak veya yeniden yüklemek genellikle sorunu çözer."),
        ),
        HandlerLookup::Unregistered { ext, .. } => (
            ext,
            t!("Windows'ta {ext} dosyaları için bir önizleme işleyicisi kaydı var ama yüklü olmayan bir işleyiciyi gösteriyor. Bu dosyaları önizleyen programı onarmak veya yeniden yüklemek genellikle sorunu çözer."),
        ),
        HandlerLookup::Found(_) | HandlerLookup::None => return None,
    };
    let lower = ext.trim_start_matches('.').to_ascii_lowercase();
    if lower.is_empty() || !reported.insert(lower.clone()) {
        return None;
    }
    let upper = lower.to_ascii_uppercase();
    let dotted = format!(".{lower}");
    let title = t!("{ext} önizlemesi kullanılamıyor").replace("{ext}", &upper);
    let body = body_tmpl.replace("{ext}", &dotted);
    Some((title, body))
}

// ------------------------------------------------------------------ tooltips over the hosted preview

#[cfg(windows)]
static NEXT_TIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(windows)]
thread_local! {
    /// The tooltips on the screen that keep clear of the hosted preview (UI thread).
    static CLEAR_TIPS: std::cell::RefCell<ClearTips> = std::cell::RefCell::new(ClearTips::default());
}

/// `tip` (a built tooltip) shown over the hosted preview too: while it is on the screen, the preview handler's window has a hole
/// where its box is (`rf_win::preview_host::set_holes`).
///
/// WHY: a tooltip is drawn inside our window, and a PDF, an Office document or a video is drawn by Windows' preview handler in a
/// window of its own that lies above ours: the toolbar's "Preview pane (Alt+P)" tooltip, which opens just above the pane, was half
/// covered by the PDF in it (issue 1164; issue 293 is the same for the file list's hover card).
#[cfg(windows)]
pub fn clear_of_preview(tip: AnyView, cx: &mut App) -> AnyView {
    let id = NEXT_TIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    cx.new(|_| ClearTip { tip, id }).into()
}

#[cfg(not(windows))]
pub fn clear_of_preview(tip: AnyView, _cx: &mut App) -> AnyView {
    tip
}

#[cfg(windows)]
struct ClearTip {
    tip: AnyView,
    id: u64,
}

#[cfg(windows)]
impl Render for ClearTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use rf_ui::tokens::tooltip::INSET;
        let id = self.id;
        div().relative().child(self.tip.clone()).child(
            // Keep the preview visible under the shadow around the card (issue 1164).
            canvas(|_, _, _| (), move |bounds, _, window, _| {
                let (win, at) = (window.window_handle().window_id().as_u64(), screen_rect(bounds, window));
                with_tips(|t| t.painted(id, win, at));
            })
            .absolute()
            .top(INSET)
            .left(INSET)
            .right(INSET)
            .bottom(INSET),
        )
    }
}

#[cfg(windows)]
impl Drop for ClearTip {
    fn drop(&mut self) {
        let id = self.id;
        with_tips(|t| t.gone(id));
    }
}

/// A frame of `window` begins (the preview pane is drawn in every frame of its window, before the tooltips): once the frame is
/// drawn, the holes of its tooltips that were not drawn in it close.
///
/// WHY: gpui keeps the view of the last tooltip after hiding it (until the next one is built), so the view's going away comes too
/// late to close the hole: a strip of the pane's own background stayed over the PDF where the tooltip had been (issue 1164).
#[cfg(windows)]
pub(crate) fn tips_frame(window: &Window, cx: &mut App) {
    let win = window.window_handle().window_id().as_u64();
    let Some(frame) = CLEAR_TIPS.with(|t| t.borrow_mut().frame(win)) else { return };
    cx.defer(move |_| with_tips(|t| t.sweep(win, frame)));
}

#[cfg(not(windows))]
pub(crate) fn tips_frame(_window: &Window, _cx: &mut App) {}

/// `bounds` (window coordinates) in screen pixels, the way [`Preview::place_host`] places the host.
#[cfg(windows)]
fn screen_rect(bounds: Bounds<Pixels>, window: &Window) -> windows::Win32::Foundation::RECT {
    let scale = window.scale_factor();
    let origin = window.bounds().origin;
    let x = |v: Pixels| ((f32::from(origin.x) + f32::from(v)) * scale).round() as i32;
    let y = |v: Pixels| ((f32::from(origin.y) + f32::from(v)) * scale).round() as i32;
    windows::Win32::Foundation::RECT { left: x(bounds.origin.x), top: y(bounds.origin.y), right: x(bounds.right()), bottom: y(bounds.bottom()) }
}

/// Changes the tooltips with `f`; the preview thread gets the holes when they changed.
#[cfg(windows)]
fn with_tips(f: impl FnOnce(&mut ClearTips)) {
    let Some(holes) = CLEAR_TIPS.with(|t| {
        let mut t = t.borrow_mut();
        f(&mut t);
        t.changed()
    }) else {
        return;
    };
    // (no preview was ever hosted: the preview thread is not started for a tooltip)
    let videos = crate::look::viewers::rd_video::open_windows();
    if rf_win::preview_host::host_exists() || !videos.is_empty() {
        rf_win::sta::run_preview(move |_| {
            videos.iter().for_each(|w| rf_win::preview_host::set_holes_of(*w, &holes));
            rf_win::preview_host::set_holes(holes);
        });
    }
}

/// The tooltips that keep clear of the hosted preview, and the frames of the windows they are in.
#[cfg(windows)]
#[derive(Default)]
struct ClearTips {
    /// (tooltip, window, the window's frame it was last drawn in, its box in screen pixels)
    tips: Vec<(u64, u64, u64, windows::Win32::Foundation::RECT)>,
    /// The frame each window with a preview pane is drawing.
    frames: Vec<(u64, u64)>,
    /// The holes the preview thread was given last.
    sent: Vec<windows::Win32::Foundation::RECT>,
}

#[cfg(windows)]
impl ClearTips {
    fn painted(&mut self, id: u64, win: u64, at: windows::Win32::Foundation::RECT) {
        let frame = self.frames.iter().find(|(w, _)| *w == win).map_or(0, |(_, f)| *f);
        self.tips.retain(|t| t.0 != id);
        self.tips.push((id, win, frame, at));
    }

    fn gone(&mut self, id: u64) {
        self.tips.retain(|t| t.0 != id);
    }

    /// The next frame of `win`; `None` while it has no tooltip to look after (nothing to do after the frame).
    fn frame(&mut self, win: u64) -> Option<u64> {
        let i = match self.frames.iter().position(|(w, _)| *w == win) {
            Some(i) => i,
            None => {
                self.frames.push((win, 0));
                self.frames.len() - 1
            }
        };
        self.frames[i].1 += 1;
        self.tips.iter().any(|t| t.1 == win).then_some(self.frames[i].1)
    }

    /// Frame `frame` of `win` is drawn: its tooltips not drawn in it are gone.
    fn sweep(&mut self, win: u64, frame: u64) {
        self.tips.retain(|t| t.1 != win || t.2 == frame);
    }

    /// The holes, when they are not the ones last given to the preview thread.
    fn changed(&mut self) -> Option<Vec<windows::Win32::Foundation::RECT>> {
        let holes: Vec<_> = self.tips.iter().map(|t| t.3).collect();
        (holes != self.sent).then(|| {
            self.sent = holes.clone();
            holes
        })
    }
}

#[cfg(all(test, windows))]
mod clear_tip_tests {
    use super::ClearTips;
    use windows::Win32::Foundation::RECT;

    /// A tooltip's hole lasts while the tooltip is drawn in its window's frames, and closes after the first frame without it; a
    /// frame of another window leaves it alone.
    #[test]
    fn a_hole_closes_after_the_first_frame_without_its_tooltip() {
        let r = RECT { left: 10, top: 20, right: 110, bottom: 50 };
        let mut t = ClearTips::default();
        assert_eq!(t.frame(1), None, "no tooltip: nothing to look after");
        t.painted(7, 1, r);
        assert_eq!(t.changed(), Some(vec![r]));
        // a frame that draws it again: it stays, and the preview thread is not asked again
        let f = t.frame(1).unwrap();
        t.painted(7, 1, r);
        t.sweep(1, f);
        assert_eq!(t.changed(), None);
        // another window's frame
        let g = t.frame(2);
        assert_eq!(g, None);
        // a frame of its window without it
        let f = t.frame(1).unwrap();
        t.sweep(1, f);
        assert_eq!(t.changed(), Some(vec![]));
        // a tooltip whose view goes away is gone at once
        t.painted(8, 1, r);
        t.gone(8);
        assert_eq!(t.changed(), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_first_rows_are_the_stable_sorts_first_rows_ties_included() {
        // names that tie under the comparison keep listing order, at the cut too
        let all: Vec<(i32, usize)> = (0..1000).map(|i| ((i % 7) as i32, i)).collect();
        let mut sorted = all.clone();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(super::first_sorted(all.clone(), 200, |a, b| a.0.cmp(&b.0)), sorted[..200]);
        assert_eq!(super::first_sorted(all.clone(), 2000, |a, b| a.0.cmp(&b.0)), sorted);
        assert!(super::first_sorted(Vec::<i32>::new(), 200, |a, b| a.cmp(b)).is_empty());
    }

    #[test]
    fn common_extensionless_text_files_are_text_like() {
        let entry = |name: &str| rf_core::Entry::new(name, rf_core::EntryKind::File, 256, 0, 0, 0);
        for name in ["Makefile", "go.mod", "Dockerfile", "LICENSE", "README", ".bashrc", ".gitconfig", "hosts"] {
            assert!(super::is_text_like(&entry(name)), "expected {name} to preview as text");
        }
        assert!(!super::is_text_like(&entry("archive.zip")));
        assert!(!super::is_text_like(&entry("photo.png")));
    }

    /// A G-code file without a picture keeps the preview it had; a CorelDRAW drawing its saved picture.
    #[test]
    fn a_handler_goes_before_the_saved_picture_only_for_some_types() {
        assert!(["ai", "eps", "gcode", "gco", "bgcode"].into_iter().all(super::handler_before_saved_picture));
        assert!(!["cdr", "kra", "pdn", "sketch"].into_iter().any(super::handler_before_saved_picture));
    }

    /// Issue 5047: only a PDF, only with the setting, and never one whose contents are still in the cloud (it would be fetched).
    #[test]
    fn a_pdf_is_drawn_here_only_with_the_setting() {
        let entry = |name: &str| rf_core::Entry::new(name, rf_core::EntryKind::File, 4096, 0, 0, 0);
        assert!(super::own_pdf_for(true, &entry("a.pdf")) && super::own_pdf_for(true, &entry("A.PDF")));
        assert!(!super::own_pdf_for(false, &entry("a.pdf")));
        assert!(!super::own_pdf_for(true, &entry("a.docx")));
        let cloud = rf_core::Entry { attrs: 0x0040_0000, ..entry("a.pdf") };
        assert!(cloud.is_cloud_placeholder() && !super::own_pdf_for(true, &cloud));
    }

    #[test]
    fn an_html_file_is_a_page_only_with_the_setting() {
        let entry = |name: &str| rf_core::Entry::new(name, rf_core::EntryKind::File, 4096, 0, 0, 0);
        assert!(super::html_page_for(true, &entry("a.html")) && super::html_page_for(true, &entry("A.HTM")));
        assert!(!super::html_page_for(false, &entry("a.html")));
        assert!(!super::html_page_for(true, &entry("a.md")));
    }

    /// Issue 4163: the pane lists what the file list would show of the folder, folders first.
    #[test]
    fn a_folders_contents_are_listed_as_the_file_list_shows_them() {
        use rf_core::entry::Filter;
        use rf_core::{Entry, EntryKind};
        let file = |name: &str, attrs: u32| Entry { attrs, ..Entry::new(name, EntryKind::File, 7, 0, 0, 0) };
        let all = vec![file("file10.txt", 0), file("file9.txt", 0), file("secret.txt", 0x2), Entry::new("Work", EntryKind::Dir, 0, 0, 0, 0x10), Entry::new("archive", EntryKind::Dir, 0, 0, 0, 0x10)];
        let names = |f: &Filter| super::folder_rows(all.clone(), f).0.into_iter().map(|r| r.0).collect::<Vec<_>>();
        assert_eq!(names(&Filter::default()), ["archive", "Work", "file9.txt", "file10.txt"]);
        assert_eq!(names(&Filter { show_hidden: true, ..Filter::default() }), ["archive", "Work", "file9.txt", "file10.txt", "secret.txt"]);
        let (rows, total) = super::folder_rows((0..500).map(|i| file(&format!("{i}"), 0)).collect(), &Filter::default());
        assert_eq!((rows.len(), total), (super::LISTED, 500), "the count is of all of them");
        assert_eq!(super::folder_rows(Vec::new(), &Filter::default()).1, 0);
        assert!(!crate::settings::Settings::default().preview_folder_contents, "off by default");
    }

    #[test]
    fn an_open_folder_shows_its_children_and_a_collapsed_one_hides_them() {
        use super::{FolderTree, flatten_folder_rows};
        let base = Path::new(r"C:\Work\Photos");
        let list = vec![("Sub".to_string(), true, 0), ("a.txt".to_string(), false, 3)];
        let open = base.join("Sub");
        let tree = FolderTree {
            open: [open.clone()].into_iter().collect(),
            children: [(open.clone(), Some((vec![("b.txt".to_string(), false, 5)], 1)))].into_iter().collect(),
            ..Default::default()
        };
        let mut rows = Vec::new();
        flatten_folder_rows(&list, base, &tree, 0, &mut rows);
        let seen: Vec<(&str, usize, bool)> = rows.iter().map(|r| (r.name.as_str(), r.depth, r.open)).collect();
        assert_eq!(seen, [("Sub", 0, true), ("b.txt", 1, false), ("a.txt", 0, false)]);
        assert!(rows.iter().all(|r| !r.note));

        // more items than the list holds, and a folder that cannot be read: a line under the folder says so
        for (read, lines) in [(Some((vec![("b.txt".to_string(), false, 5)], 9)), 4), (None, 3)] {
            let tree = FolderTree { open: tree.open.clone(), children: [(open.clone(), read)].into_iter().collect(), ..Default::default() };
            let mut rows = Vec::new();
            flatten_folder_rows(&list, base, &tree, 0, &mut rows);
            assert_eq!(rows.len(), lines);
            assert!(rows[lines - 2].note && rows[lines - 2].depth == 1);
        }

        let closed = FolderTree { children: tree.children.clone(), ..Default::default() };
        let mut rows = Vec::new();
        flatten_folder_rows(&list, base, &closed, 0, &mut rows);
        assert_eq!(rows.len(), 2, "a closed folder's children are not listed");
    }

    /// A size under one unit is said once (the hover card showed "14 bytes (14 bytes)").
    #[test]
    fn a_small_size_is_not_said_twice() {
        let small = super::size_and_bytes(14);
        assert!(!small.contains('('), "{small}");
        let big = super::size_and_bytes(2_516_582);
        assert!(big.contains('(') && big.contains(&super::group(2_516_582)), "{big}");
    }

    /// An Office file's Markdown comes apart into its prose and its tables, with the cells as they were written (a bar or a star
    /// in a cell is escaped by `docs::cell`, and comes back without the backslash).
    #[test]
    fn an_office_text_comes_apart_into_prose_and_tables() {
        use super::{OfficeBlock, office_blocks};
        let md = "## Blad1\n\n| Product | Q1 \\| Q2 | Note |\n| --- | --- | --- |\n| Pens | 12 | \\*new\\* |\n| Paper |  | |\n\nAfter the table.\n";
        assert_eq!(
            office_blocks(md),
            vec![
                OfficeBlock::Text("## Blad1\n\n".into()),
                OfficeBlock::Table(vec![
                    vec!["Product".into(), "Q1 | Q2".into(), "Note".into()],
                    vec!["Pens".into(), "12".into(), "*new*".into()],
                    vec!["Paper".into(), "".into(), "".into()],
                ]),
                OfficeBlock::Text("\nAfter the table.\n".into()),
            ]
        );
        // a workbook comes apart into its sheets, each with its name (unescaped) and whether it was cut short
        let book = "## Sales \\#1\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n*…*\n\n## Empty\n\n## Notes\n\n| X |\n| --- |\n| y |\n";
        assert_eq!(
            super::office_sheets(book),
            vec![
                super::OfficeSheet { name: "Sales #1".into(), rows: vec![vec!["A".into(), "B".into()], vec!["1".into(), "2".into()]], cut: true },
                super::OfficeSheet { name: "Empty".into(), rows: vec![], cut: false },
                super::OfficeSheet { name: "Notes".into(), rows: vec![vec!["X".into()], vec!["y".into()]], cut: false },
            ]
        );
        // a line that starts with a bar but has no rule under it stays prose
        assert_eq!(office_blocks("| not a table\nnext"), vec![OfficeBlock::Text("| not a table\nnext\n".into())]);
    }

    use super::{item_property_rows, left_at};
    use rf_core::{Entry, EntryKind};
    use std::path::Path;

    #[test]
    fn a_file_stopped_part_way_goes_on_from_there_and_one_at_either_end_starts_over() {
        assert_eq!(left_at(95.5, 240.0), Some(95.5));
        // a sound of our own player goes on from its place, and starts over at its end
        assert_eq!(super::sound_from(60.0, 240.0), Some(0.25));
        assert_eq!(super::sound_from(240.0, 240.0), None);
        assert_eq!(super::sound_from(0.0, 240.0), None);
        assert_eq!(super::sound_from(0.0, 0.0), None);
        assert!(super::own_sound(std::path::Path::new("a.OGG")) && super::own_sound(std::path::Path::new("a.opus")));
        assert!(!super::own_sound(std::path::Path::new("a.mp3")) && !super::own_sound(std::path::Path::new("ogg")));
        assert_eq!(left_at(1.0, 240.0), None, "it had hardly begun");
        assert_eq!(left_at(239.0, 240.0), None, "it was at its end");
        assert_eq!(left_at(240.0, 240.0), None);
        assert_eq!(left_at(30.0, 0.0), None, "a length that is not known yet");
    }

    #[test]
    fn the_pane_shows_every_type_directlook_shows_as_text() {
        let entry = |ext: &str| Entry::new(format!("a.{ext}").as_str(), EntryKind::File, 10, 0, 0, 0);
        for ext in crate::look::viewers::text::EXTENSIONS {
            assert!(super::is_text_like(&entry(ext)), "{ext}");
        }
        for ext in ["exe", "docx", "png", "zip", "mp4"] {
            assert!(!super::is_text_like(&entry(ext)), "{ext}");
        }
    }

    #[test]
    fn folder_properties_include_size_only_when_already_known() {
        let entry = Entry::new("folder", EntryKind::Dir, 0, 0, 0, 0);
        let path = Path::new(r"C:\parent\folder");
        let rows = item_property_rows(path, &entry, None, &[]);
        assert_eq!(rows.len(), 4);

        let rows = item_property_rows(path, &entry, Some("measured size".into()), &[]);
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().any(|(_, value)| value == "measured size"));
    }

    #[test]
    fn file_properties_include_size_and_media_facts() {
        let entry = Entry::new("photo.jpg", EntryKind::File, 1024, 0, 0, 0);
        let media = [("Dimensions", "1920 x 1080".to_string())];
        let rows = item_property_rows(Path::new(r"C:\parent\photo.jpg"), &entry, None, &media);
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().any(|(_, value)| value == "1920 x 1080"));
    }

    #[test]
    fn machine_graph_metadata_stays_out_of_the_preview_pane() {
        let entry = Entry::new("picture.png", EntryKind::File, 1024, 0, 0, 0);
        let long_graph = format!("{{\"node\":\"{}\"}}", "x".repeat(220));
        let media = [
            ("Title", "Workflow: {\"1\":{}}".to_string()),
            ("Comment", "Prompt: {\"2\":{}}".to_string()),
            ("Title", long_graph),
            ("Title", "A quiet evening".to_string()),
        ];
        let rows = item_property_rows(Path::new(r"C:\parent\picture.png"), &entry, None, &media);
        assert!(rows.iter().any(|(_, value)| value == "A quiet evening"));
        assert!(!rows.iter().any(|(_, value)| value.starts_with("Workflow:")));
        assert!(!rows.iter().any(|(_, value)| value.starts_with("Prompt:")));
        assert!(!rows.iter().any(|(_, value)| value.chars().count() > 200));
    }

    #[test]
    fn broken_handler_notice_reports_each_broken_extension_once() {
        use rf_win::preview_host::HandlerLookup;
        use std::collections::HashSet;

        let mut reported = HashSet::new();
        assert_eq!(super::broken_handler_notice(&HandlerLookup::None, &mut reported), None);
        assert!(reported.is_empty());

        let empty_pdf = HandlerLookup::EmptyKey { ext: "pdf".into() };
        let first = super::broken_handler_notice(&empty_pdf, &mut reported);
        assert!(first.is_some());
        let (title, body) = first.unwrap();
        assert!(title.contains("PDF"), "{title}");
        assert!(body.contains(".pdf"), "{body}");

        // Selecting another file of the same extension (even in a different case or reason) posts nothing
        assert_eq!(super::broken_handler_notice(&HandlerLookup::EmptyKey { ext: "PDF".into() }, &mut reported), None);
        assert_eq!(
            super::broken_handler_notice(
                &HandlerLookup::Unregistered { ext: "pdf".into(), clsid: "{00000000-0000-0000-0000-000000000000}".into() },
                &mut reported,
            ),
            None
        );

        // A different broken extension still posts once
        let unreg_docx = HandlerLookup::Unregistered { ext: "docx".into(), clsid: "{00000000-0000-0000-0000-000000000000}".into() };
        let second = super::broken_handler_notice(&unreg_docx, &mut reported);
        assert!(second.is_some());
        let (title, body) = second.unwrap();
        assert!(title.contains("DOCX"), "{title}");
        assert!(body.contains(".docx"), "{body}");
        assert_eq!(super::broken_handler_notice(&unreg_docx, &mut reported), None);
    }

    #[test]
    fn a_picture_stands_in_only_for_the_next_file_of_its_kind() {
        use std::path::PathBuf;
        let file = |name: &str| Some((PathBuf::from(name), Entry::new(name, EntryKind::File, 64, 0, 0, 0)));
        let video = file("clip.mp4");
        let photo = file("one.jpg");
        let pdf = file("page.pdf");
        assert!(!super::hold_between_same_kind(&video, &pdf));
        assert!(!super::hold_between_same_kind(&video, &photo));
        assert!(!super::hold_between_same_kind(&photo, &video));
        assert!(!super::hold_between_same_kind(&photo, &pdf));
        assert!(!super::hold_between_same_kind(&photo, &None));
        assert!(super::hold_between_same_kind(&photo, &file("two.png")));
        assert!(super::hold_between_same_kind(&photo, &file("two.jpg")));
        assert!(super::hold_between_same_kind(&photo, &file("other/one.jpg")));
        assert!(super::hold_between_same_kind(&photo, &photo));
        let changed = |size, time| Some((PathBuf::from("one.jpg"), Entry::new("one.jpg", EntryKind::File, size, time, 0, 0)));
        assert!(!super::hold_between_same_kind(&photo, &changed(65, 0)));
        assert!(!super::hold_between_same_kind(&photo, &changed(64, 1)));
        // Re-exporting can preserve the size and modification time (#4192).
        let mut replaced = photo.clone();
        replaced.as_mut().unwrap().1.created_ms = 1;
        assert!(!super::hold_between_same_kind(&photo, &replaced));
        assert_eq!(super::target_decision(&photo, &replaced), super::TargetDecision::New);
        assert!(super::hold_between_same_kind(&video, &file("other.mkv")));
    }

    #[test]
    fn refreshing_a_photo_expires_its_hold() {
        let dir = std::path::PathBuf::from("preview-hold-refresh");
        let file = |name: &str| Some((dir.join(name), Entry::new(name, EntryKind::File, 64, 0, 0, 0)));
        let photo = file("one.jpg");
        let video = file("clip.mp4");
        let generation = |item: &Option<(std::path::PathBuf, Entry)>| super::hold_generation(&dir, &item.as_ref().unwrap().1);
        #[cfg(windows)]
        {
            let other = file("two.jpg");
            let previous = generation(&other);
            rf_win::thumbs::refresh_named_pictures(&dir, &["one.jpg".into()]);
            assert_ne!(generation(&photo), previous);
            assert_eq!(generation(&other), previous);
            assert!(super::hold_between_same_kind(&photo, &other));
        }
        let before = generation(&photo);
        rf_win::thumbs::refresh_pictures_of(&dir);
        assert_ne!(before, generation(&photo));
        assert_eq!(generation(&video), 0);
    }

    #[test]
    fn ts_preview_distinguishes_typescript_from_mpeg_stream() {
        let code = Entry::new("app.ts", EntryKind::File, 64, 0, 0, 0);
        let code_path = Path::new(r"C:\src\app.ts");
        assert_eq!(super::category_for_ts(code_path, &code, None), super::Category::Code);
        assert!(!super::is_playable_entry(code_path, &code, None));
        let ts_code = (code_path.to_path_buf(), false);
        assert_eq!(super::category_for_ts(code_path, &code, Some(&ts_code)), super::Category::Code);
        assert!(!super::is_playable_entry(code_path, &code, Some(&ts_code)));

        let stream = Entry::new("clip.ts", EntryKind::File, 188 * 3, 0, 0, 0);
        let stream_path = Path::new(r"C:\video\clip.ts");
        let ts_vid = (stream_path.to_path_buf(), true);
        assert_eq!(super::category_for_ts(stream_path, &stream, Some(&ts_vid)), super::Category::Video);
        assert!(super::is_playable_entry(stream_path, &stream, Some(&ts_vid)));
    }

    /// Issue 3290: a program's, a shortcut's or a `.url`'s icon is its own picture, so the pane asks for it as it asks for a photo's —
    /// at 256 px at most, Windows' largest icon — while a type whose icon is only its type's keeps the glyph.
    #[test]
    fn the_pane_asks_for_a_programs_and_shortcuts_own_icon_at_256_px() {
        use super::{has_picture_to_ask, pane_ask_px};
        let file = |name: &str| Entry::new(name, EntryKind::File, 0, 0, 0, 0);
        // Installers also have a per-file icon in the list and the preview pane (issue 6436).
        for name in ["setup.exe", "tool.scr", "Game.lnk", "docs.url", "data.msi", "setup.appinstaller"] {
            let e = file(name);
            assert!(has_picture_to_ask(&e), "{name}: its icon is its own picture");
            assert_eq!(pane_ask_px(&e, 1280), 256, "{name}: asked at Windows' largest icon, not at the box");
        }
        // a content thumbnail is still asked at the pane's own size
        let photo = file("photo.jpg");
        assert!(has_picture_to_ask(&photo));
        assert_eq!(pane_ask_px(&photo, 384), 384);
        // a type icon is no picture to ask for, and neither is a folder named like a program
        for e in [file("lib.dll"), file("notes.txt"), Entry::new("setup.exe", EntryKind::Dir, 0, 0, 0, 0x10)] {
            assert!(!has_picture_to_ask(&e), "{}", e.name);
            assert_eq!(pane_ask_px(&e, 384), 384, "{}", e.name);
        }
    }

    #[test]
    fn online_only_changes_reload_the_selected_photo() {
        use rf_core::{Entry, EntryKind, attrs};
        let photo = |flags| Some((std::path::PathBuf::from("a.jpg"), Entry::new("a.jpg", EntryKind::File, 4096, 0, 0, flags)));
        let local = photo(0);
        let cloud = photo(attrs::RECALL_ON_DATA_ACCESS);
        for (old, new) in [(&local, &cloud), (&cloud, &local)] {
            assert_eq!(super::target_decision(old, new), super::TargetDecision::New);
            assert!(!super::hold_between_same_kind(old, new));
        }
        assert_eq!(super::target_decision(&cloud, &photo(attrs::OFFLINE)), super::TargetDecision::Same);
    }

    /// Issue 3526: after a rename the listing arrives under the new name at the same path, size and time.
    /// The pane must refresh its stored entry there instead of dropping it, or its name line stays one
    /// rename behind (the old comparison ignored the name); the picture and text stay, so no reload.
    #[test]
    fn a_renamed_entry_at_the_same_path_refreshes_instead_of_reloading() {
        use super::{TargetDecision, target_decision};
        use std::path::PathBuf;
        let path = PathBuf::from(r"C:\media\name1.mp4");
        let shown = Some((path.clone(), Entry::new("name0.mp4", EntryKind::File, 4096, 100, 0, 0)));
        let renamed = Some((path.clone(), Entry::new("name1.mp4", EntryKind::File, 4096, 100, 0, 0)));
        assert_eq!(target_decision(&shown, &renamed), TargetDecision::Renamed);
        // and the refresh `set_target` runs on that decision stores the new name
        let mut stored = shown.clone();
        if let (Some((_, eb)), Some((_, slot))) = (&renamed, &mut stored) {
            *slot = eb.clone();
        }
        assert_eq!(stored.unwrap().1.name.as_ref(), "name1.mp4");
        // a second rename brings the next name, never the previous one back
        let again = Some((path.clone(), Entry::new("name2.mp4", EntryKind::File, 4096, 100, 0, 0)));
        let mut stored = Some((path.clone(), Entry::new("name1.mp4", EntryKind::File, 4096, 100, 0, 0)));
        assert_eq!(target_decision(&stored, &again), TargetDecision::Renamed);
        if let (Some((_, eb)), Some((_, slot))) = (&again, &mut stored) {
            *slot = eb.clone();
        }
        assert_eq!(stored.unwrap().1.name.as_ref(), "name2.mp4");
        // the same entry again is no change, and new contents still reload
        let same = Some((path.clone(), Entry::new("name1.mp4", EntryKind::File, 4096, 100, 0, 0)));
        assert_eq!(target_decision(&same, &same), TargetDecision::Same);
        let grown = Some((path.clone(), Entry::new("name1.mp4", EntryKind::File, 8192, 100, 0, 0)));
        assert_eq!(target_decision(&same, &grown), TargetDecision::New);
        let other = Some((PathBuf::from(r"C:\media\other.mp4"), Entry::new("other.mp4", EntryKind::File, 4096, 100, 0, 0)));
        assert_eq!(target_decision(&same, &other), TargetDecision::New);
        assert_eq!(target_decision(&None, &None), TargetDecision::Same);
    }

    #[test]
    fn a_refresh_measures_the_shown_folder_again_though_the_item_is_the_same() {
        use super::{TargetDecision, measured_again};
        use rf_win::foldersize::FolderSize;
        use std::path::PathBuf;
        let dir = PathBuf::from(r"C:\work\data");
        let measured = Some((dir.clone(), Some(FolderSize { bytes: 1000, files: 1, dirs: 1, allocated: None })));
        assert_eq!(measured_again(true, TargetDecision::Same, &measured), Some(dir.clone()));
        assert_eq!(measured_again(true, TargetDecision::Renamed, &measured), Some(dir.clone()));
        // a walk on its way began before the refresh: it starts over too
        assert_eq!(measured_again(true, TargetDecision::Same, &Some((dir.clone(), None))), Some(dir));
        // the pane is fed on every frame: without a refresh nothing is walked again
        assert_eq!(measured_again(false, TargetDecision::Same, &measured), None);
        // a new item measures its folder itself
        assert_eq!(measured_again(true, TargetDecision::New, &measured), None);
        // a file, or a folder still waiting for its "Calculate size" button
        assert_eq!(measured_again(true, TargetDecision::Same, &None), None);
    }

    #[test]
    fn host_stays_hidden_while_window_is_minimized_even_when_pane_is_uncovered() {
        assert!(!super::host_hidden(false, false));
        assert!(super::host_hidden(true, false));
        assert!(super::host_hidden(false, true));
        assert!(super::host_hidden(true, true));
    }

    #[test]
    fn clipped_bounds_hides_scrolled_off_previews_and_clips_partial_overflow() {
        use gpui::{Bounds, point, px, size};
        let pane = Bounds::new(point(px(688.), px(142.)), size(px(243.), px(474.)));

        // Fully inside the preview pane
        let inside = Bounds::new(point(px(700.), px(154.)), size(px(219.), px(420.)));
        assert_eq!(super::clipped_bounds(inside, pane), Some(inside));

        // Scrolled partly above the pane top (issue 4758): clipped to pane top
        let scrolled_up = Bounds::new(point(px(700.), px(20.)), size(px(219.), px(420.)));
        assert_eq!(
            super::clipped_bounds(scrolled_up, pane),
            Some(Bounds::new(point(px(700.), px(142.)), size(px(219.), px(298.)))),
        );

        // Extending past the pane bottom (issue 4536): clipped to pane bottom
        let past_bottom = Bounds::new(point(px(700.), px(500.)), size(px(219.), px(232.)));
        assert_eq!(
            super::clipped_bounds(past_bottom, pane),
            Some(Bounds::new(point(px(700.), px(500.)), size(px(219.), px(116.)))),
        );

        // Scrolled completely above the pane top: hidden instead of placed off-pane
        let above_pane = Bounds::new(point(px(700.), px(-300.)), size(px(219.), px(420.)));
        assert_eq!(super::clipped_bounds(above_pane, pane), None);

        // Touching the edge with zero overlap or completely below the pane: hidden
        let touching_top = Bounds::new(point(px(700.), px(-278.)), size(px(219.), px(420.)));
        assert_eq!(super::clipped_bounds(touching_top, pane), None);
        let below_pane = Bounds::new(point(px(700.), px(620.)), size(px(219.), px(232.)));
        assert_eq!(super::clipped_bounds(below_pane, pane), None);
        let empty = Bounds::new(point(px(700.), px(200.)), size(px(0.), px(100.)));
        assert_eq!(super::clipped_bounds(empty, pane), None);
    }

    #[test]
    fn switching_to_another_file_resets_preview_scroll_while_refreshing_the_same_path_keeps_it() {
        use std::path::PathBuf;
        let a = Some((PathBuf::from(r"C:\docs\a.pdf"), Entry::new("a.pdf", EntryKind::File, 100, 1, 0, 0)));
        let a_grown = Some((PathBuf::from(r"C:\docs\a.pdf"), Entry::new("a.pdf", EntryKind::File, 200, 2, 0, 0)));
        let b = Some((PathBuf::from(r"C:\docs\b.pdf"), Entry::new("b.pdf", EntryKind::File, 100, 1, 0, 0)));
        assert!(super::should_reset_scroll(&a, &b));
        assert!(super::should_reset_scroll(&a, &None));
        assert!(super::should_reset_scroll(&None, &b));
        assert!(!super::should_reset_scroll(&a, &a_grown));
        assert!(!super::should_reset_scroll(&None, &None));
    }

    #[test]
    fn read_text_head_decodes_utf16_le_and_caps_lines() {
        let dir = std::env::temp_dir().join(format!("rf-preview-utf16-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let mut bytes = vec![0xFFu8, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let path = dir.join("sample.txt");
        std::fs::write(&path, &bytes).unwrap();
        let out = super::read_text_head(&path).expect("UTF-16 LE text should not be treated as binary");
        assert_eq!(out.lines().count(), 400);
        assert!(out.starts_with("line 0\n"));

        let bin = dir.join("sample.bin");
        std::fs::write(&bin, [0u8, 1, 0, 2, 0, 3, 4]).unwrap();
        let be = dir.join("be.txt");
        std::fs::write(&be, "\u{feff}Merhaba dünya\nikinci".encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>()).unwrap();
        assert_eq!(super::read_text_head(&be).as_deref(), Some("Merhaba dünya\nikinci"));
        assert_eq!(super::read_text_head(&bin), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autoplay_follows_video_and_audio_switches() {
        use super::Category;
        assert_eq!(super::should_autoplay(Category::Video, false, false), None);
        assert_eq!(super::should_autoplay(Category::Video, true, false), Some(true));
        assert_eq!(super::should_autoplay(Category::Audio, false, false), None);
        assert_eq!(super::should_autoplay(Category::Audio, true, false), None);
        assert_eq!(super::should_autoplay(Category::Audio, false, true), Some(false));
        assert_eq!(super::should_autoplay(Category::Image, true, true), None);
    }
}

/// Whether `cat` should autoplay in the preview pane: `Some(true)` for video, `Some(false)` for audio, or `None` (issue 6383).
fn should_autoplay(cat: Category, video: bool, audio: bool) -> Option<bool> {
    match cat {
        Category::Video if video => Some(true),
        Category::Audio if audio => Some(false),
        _ => None,
    }
}

/// Whether the native preview host must stay hidden: either the pane is covered/closed or the
/// hosting window itself is minimized/hidden (issue 4315).
fn host_hidden(occluded: bool, window_hidden: bool) -> bool {
    occluded || window_hidden
}

/// Whether switching the pane from `shown` to `next` should scroll back to the top.
/// Selecting a different item starts at the top of its preview instead of inheriting a
/// previous item's scroll position (issue 4758); refreshing the same path keeps it.
fn should_reset_scroll(shown: &Option<(PathBuf, Entry)>, next: &Option<(PathBuf, Entry)>) -> bool {
    shown.as_ref().map(|(p, _)| p) != next.as_ref().map(|(p, _)| p)
}

/// The part of `bounds` that lies inside `mask`, or `None` when clipped completely away.
fn clipped_bounds(bounds: Bounds<Pixels>, mask: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let shown = bounds.intersect(&mask);
    (shown.size.width > px(0.) && shown.size.height > px(0.)).then_some(shown)
}

/// The part of a box that is shown: what the panes around it clip away is left out. A preview handler or the video draws in a
/// window of its own, which no clipping of ours reaches, so it is placed over this part only, and hidden when scrolled or
/// clipped completely out of view. WHY (issues 4536, 4758): in a short window or a scrolled preview pane the host window
/// otherwise ran past its pane's edges or stayed visible off-pane at 1x1.
fn visible_part(bounds: Bounds<Pixels>, window: &Window) -> Option<Bounds<Pixels>> {
    clipped_bounds(bounds, window.content_mask().bounds)
}

/// Bar count, pitch, and bar width for the preview pane's audio waveform (#6383).
/// Returns `None` when there is no room or no peaks to draw.
fn waveform_layout(width: f32, peak_count: usize) -> Option<(usize, f32, f32)> {
    const BAR: f32 = 2.0;
    const GAP: f32 = 2.0;
    if width <= 0.0 || peak_count == 0 {
        return None;
    }
    let bars = ((width / (BAR + GAP)) as usize).clamp(1, peak_count);
    let pitch = width / bars as f32;
    let bar_w = (pitch - GAP).max(1.0);
    Some((bars, pitch, bar_w))
}

#[cfg(test)]
mod waveform_layout_tests {
    use super::waveform_layout;

    #[test]
    fn empty_width_or_peaks_draws_nothing() {
        assert_eq!(waveform_layout(0.0, 150), None);
        assert_eq!(waveform_layout(-10.0, 150), None);
        assert_eq!(waveform_layout(120.0, 0), None);
    }

    #[test]
    fn bars_fit_width_and_never_exceed_peaks() {
        let (bars, pitch, bar_w) = waveform_layout(200.0, 150).unwrap();
        assert_eq!(bars, 50);
        assert!((pitch - 4.0).abs() < 1e-4);
        assert!((bar_w - 2.0).abs() < 1e-4);

        let (bars, _, _) = waveform_layout(1000.0, 150).unwrap();
        assert_eq!(bars, 150);

        let (bars, _, bar_w) = waveform_layout(2.0, 150).unwrap();
        assert_eq!(bars, 1);
        assert!(bar_w >= 1.0);
    }
}
