//! Preview / details pane: large thumbnail, text/code preview and file properties for the
//! focused item. Content is read on background threads; nothing here blocks the UI.

use crate::t;
use std::path::{Path, PathBuf};

use rf_ui::scrollbar::Scrollbar;
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::{Entry, format};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::icons::{self, Category};
use crate::image_cache::ImageCache;
use crate::theme::{self, Palette};

// the same pane laid out for a wide and low box (setting preview_position = bottom)
#[path = "preview_wide.rs"]
mod wide;

const TEXT_LIMIT: usize = 48 * 1024;
const PREVIEW_PX: u32 = 384;

/// The picture size the pane asks for, for a pane `device_px` wide: the next of a few steps up (so a resize by a few pixels asks for
/// no new picture), never under [`PREVIEW_PX`] and never over 2048.
fn pane_picture_px(device_px: f32) -> u32 {
    const STEPS: [u32; 5] = [PREVIEW_PX, 640, 960, 1440, 2048];
    STEPS.into_iter().find(|&s| s as f32 >= device_px).unwrap_or(2048)
}

#[cfg(test)]
mod pane_picture_tests {
    use super::{PREVIEW_PX, pane_picture_px};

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
}

pub struct Preview {
    target: Option<(PathBuf, Entry)>,
    text: Option<(PathBuf, PreviewText)>,
    /// The code colours of the text above, made off the UI thread by the same highlighter the Space preview uses
    /// (issue 3679). None while they are on their way and for a file that is not code.
    spans: Option<(PathBuf, std::sync::Arc<crate::look::viewers::text::Spans>)>,
    folder_size: Option<(PathBuf, Option<rf_win::foldersize::FolderSize>)>,
    /// Media/document properties (duration, resolution, …) for the current target.
    media: Option<(PathBuf, Vec<(&'static str, String)>)>,
    _media_task: Option<Task<()>>,
    size_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    images: Entity<ImageCache>,
    _task: Option<Task<()>>,
    /// Extension → Windows preview-handler lookup result (`None` while looked up off the UI thread).
    handlers: std::collections::HashMap<String, Option<rf_win::preview_host::HandlerLookup>>,
    /// The pane's scrolling, for its scrollbar (issue 401: a long list of details went under the pane's edge with nothing to show
    /// that there was more).
    scroll: ScrollHandle,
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
    _extra_task: Option<Task<()>>,
    /// Our own audio / video player for the current target (Media Foundation, in the host
    /// window): created on the first Play, never by just selecting a file.
    player: Option<PlayerUi>,
    /// The file whose playback was last stopped part way, where (seconds) and its length: Play on it goes on from there (`left_at`).
    resume: Option<(PathBuf, f64, f64)>,
    /// The last picture shown: it stays briefly while the next file of the same kind loads, so arrowing through photos or videos
    /// doesn't flash a type icon.
    last_thumb: Option<std::sync::Arc<RenderImage>>,
    /// An item inside an archive and its extracted copy (thumbnails come from the copy).
    archive_copy: Option<(PathBuf, PathBuf)>,
    _archive_task: Option<Task<()>>,
    /// The target is an item inside an archive: there is no file on disk for it until `archive_copy` has one.
    in_archive: bool,
    /// Set when the target changes: an extraction still running for the previous one stops there.
    archive_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
    /// The video's screen rect last sent to the host.
    rect: Option<[i32; 4]>,
    state: Option<rf_win::preview_host::MediaState>,
    /// The seek bar's bounds (window coordinates), for click-to-seek.
    bar: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Where the first play starts (the place this file was left at), until it has been used.
    resume_at: Option<f64>,
    _poll: Option<Task<()>>,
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

/// A closing window (or tab) must not leave audio playing: the app can stay in the tray.
impl Drop for Preview {
    fn drop(&mut self) {
        if self.host.take().is_some() || self.player.as_ref().is_some_and(|p| p.started) {
            rf_win::preview_host::detach_for_hide();
            rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
        }
    }
}

enum Extra {
    /// (name, is folder, size) of the top-level entries, and how many there are in total.
    Archive(Vec<(String, bool, u64)>, usize),
    Shortcut { target: String, args: String, dir: String },
}

fn is_markdown(e: &Entry) -> bool {
    matches!(&*e.ext, "md" | "markdown" | "mdx")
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

fn is_text_like(e: &Entry) -> bool {
    matches!(icons::category(e), Category::Code | Category::Text)
        || is_table(e)
        || matches!(&*e.ext, "gitignore" | "env" | "editorconfig" | "gitattributes" | "srt")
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

/// Whether the picture of the file shown may stand in, for a moment, for the next file's: between two files of one kind only
/// (photo to photo, video to video), as it always did there. Across kinds a video's picture stood over a document (issue 3667).
fn hold_between_same_kind(shown: &Option<(PathBuf, Entry)>, next: &Option<(PathBuf, Entry)>) -> bool {
    match (shown, next) {
        (Some((_, a)), Some((_, b))) => icons::category(a) == icons::category(b),
        _ => false,
    }
}

/// What [`Preview::set_target`] does with the item the workspace now points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetDecision {
    /// Nothing changed in a way the pane shows: keep the stored entry and its picture.
    Same,
    /// The same path, size and time, but the entry's name or localized label changed (a rename's
    /// listing just landed, issue 3526): keep the picture and text open and refresh the stored
    /// entry only, so the name line follows. A reload here would flash the pane for no reason.
    Renamed,
    /// A different item, or the same path with new contents: the full reload below.
    New,
}

/// Whether the pane keeps, refreshes or reloads for `next` beside the entry it already shows.
fn target_decision(shown: &Option<(PathBuf, Entry)>, next: &Option<(PathBuf, Entry)>) -> TargetDecision {
    match (shown, next) {
        (Some((a, ea)), Some((b, eb))) if a == b && ea.modified_ms == eb.modified_ms && ea.size == eb.size => {
            if ea.shown() == eb.shown() { TargetDecision::Same } else { TargetDecision::Renamed }
        }
        (None, None) => TargetDecision::Same,
        _ => TargetDecision::New,
    }
}

impl Preview {
    pub fn new(images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        Self {
            target: None,
            text: None,
            spans: None,
            folder_size: None,
            media: None,
            _media_task: None,
            size_cancel: Default::default(),
            images,
            _task: None,
            handlers: Default::default(),
            scroll: ScrollHandle::new(),
            host: None,
            occluded: false,
            window_hidden: false,
            _visibility_sub: None,
            large: false,
            ql_box: Default::default(),
            extra: None,
            _extra_task: None,
            player: None,
            resume: None,
            last_thumb: None,
            archive_copy: None,
            _archive_task: None,
            in_archive: false,
            archive_cancel: Default::default(),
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

    /// The thumbnail to draw for `e`, with a short hold between files of one kind.
    fn thumb_or_hold(&mut self, dir: &Path, e: &Entry, size: u32, cx: &mut Context<Self>) -> Option<std::sync::Arc<RenderImage>> {
        // an item inside an archive: its extracted copy, once there
        let copy_dir = self
            .archive_copy
            .as_ref()
            .filter(|(p, _)| p.parent() == Some(dir) && p.file_name().is_some_and(|n| n.to_string_lossy() == *e.name))
            .and_then(|(_, real)| real.parent().map(Path::to_path_buf));
        let dir = copy_dir.as_deref().unwrap_or(dir);
        let wants = has_picture_to_ask(e);
        let want = pane_ask_px(e, size);
        if wants {
            self.trace.asked(want, true, self.last_thumb.is_some());
        }
        // (the pane's picture is what the user waits for: it is not made behind the list's own tiles)
        let thumb = if wants { self.images.update(cx, |c, cx| c.pane_picture(dir, e, want, cx)) } else { None };
        match thumb {
            Some(im) => {
                self.trace.shown();
                self.last_thumb = Some(im.clone());
                Some(im)
            }
            None if wants && self.changed_at.elapsed() < HOLD => self.last_thumb.clone(),
            None => None,
        }
    }

    fn render_large(&mut self, path: PathBuf, e: Entry, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_window(window);
        let cat = self.effective_category(&path, &e);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let real = self.real_of(&path);
        let handler = !self.is_hidden() && real.is_some() && self.wants_handler(&path, &e, cx);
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
                            let _ = me.update(cx, |pv, _| pv.place_video(hp.clone(), bounds, window));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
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
                .p_4()
                .rounded(theme::RADIUS_SM)
                .bg(p.content_bg)
                .text_sm()
                .map(|d| match text {
                    PreviewText::Markdown(doc) => doc.in_pane(d, window),
                    PreviewText::Plain(t) if is_table(&e) => d.child(table_preview("ql-table", &t, &e.ext, &p)),
                    PreviewText::Plain(t) => d.font_family("Cascadia Mono")
                        .child(code_text(&t, self.spans.as_ref().filter(|(sp, _)| *sp == path).map(|(_, s)| s.as_ref()), window, cx)),
                })
                .into_any_element()
        } else {
            self.hide_host();
            let thumb = self.thumb_or_hold(&dir, &e, 1280, cx);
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
                    .child(Icon::new(icons::icon_for(cat)).size(px(160.)).text_color(theme::kind_color(cat, p.dark)))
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
        if !playable
            || !matches!(cat, Category::Video)
            || self.is_hidden()
            || self.player.is_some()
            || self._autoplay_task.is_some()
            || real.is_none()
            || !cx.global::<crate::settings::Settings>().preview_autoplay_video
        {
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
                    pv.player_start(true, owner, cx);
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
        // (remembered for the one file that played last; a file played to its end starts over)
        if let Some(st) = pl.state {
            match left_at(st.position, st.duration) {
                Some(at) => self.resume = Some((pl.path, at, st.duration)),
                None if self.resume.as_ref().is_some_and(|r| r.0 == pl.path) => self.resume = None,
                None => {}
            }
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
            let work = cx.background_spawn(async move { rf_win::props::media_props(&real) });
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
        let pl = self.player.get_or_insert_with(|| PlayerUi { path: path.clone(), started: false, rect: None, state: None, bar: Default::default(), resume_at, _poll: None });
        let playing = pl.state.is_some_and(|s| s.playing);
        if playing {
            rf_win::sta::run_preview(|_| rf_win::preview_host::media_pause());
        } else if !video {
            // audio: no window to show
            pl.started = true;
            let from = pl.resume_at.take();
            rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play_from(owner, &media, None, from));
        } else if pl.started {
            #[cfg(windows)]
            let rect = pl.rect.map(|r| windows::Win32::Foundation::RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] });
            #[cfg(not(windows))]
            let rect = pl.rect;
            rf_win::preview_host::begin_show(owner);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_play(owner, &media, rect));
        } else {
            // the video box takes its place on the next frame and starts playback there
            pl.started = true;
        }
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
        cx.notify();
    }

    /// Keeps the video window over `bounds`; the first call starts playback.
    fn place_video(&mut self, path: PathBuf, bounds: Bounds<Pixels>, window: &Window) {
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
        if pl.rect == Some(r) {
            return;
        }
        let first = pl.rect.is_none();
        pl.rect = Some(r);
        let from = pl.resume_at.take().filter(|_| first);
        #[cfg(windows)]
        let rect = windows::Win32::Foundation::RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] };
        #[cfg(not(windows))]
        let rect = r;
        if first {
            rf_win::preview_host::begin_show(owner);
        }
        rf_win::sta::run_preview(move |_| {
            if first {
                rf_win::preview_host::media_play_from(owner, &media, Some(rect), from);
            } else {
                rf_win::preview_host::media_reposition(rect);
            }
        });
    }

    /// Play / pause, a seek bar and the time, under the visual.
    fn render_player_bar(&self, p: &Palette, video: bool, cx: &mut Context<Self>) -> AnyElement {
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
        h_flex()
            .w_full()
            .h(px(36.))
            .gap_2()
            .items_center()
            .child(
                div()
                    .id("pl-toggle")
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
                    .h(px(16.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(p.pressed)
                            .child(div().h_full().rounded_full().bg(p.accent).w(relative(frac))),
                    )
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
                            if this.player.as_ref().is_some_and(|pl| pl.started) {
                                rf_win::sta::run_preview(move |_| rf_win::preview_host::media_seek(f));
                                if let Some(st) = this.player.as_mut().and_then(|pl| pl.state.as_mut()) {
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
                    .child(format!("{} / {}", clock(pos), if dur > 0.0 { clock(dur) } else { known_len.map_or_else(|| "–".to_string(), clock) })),
            )
            .into_any_element()
    }

    /// Whether `path` should go to a Windows preview handler (Office, PDF, video, fonts…):
    /// everything we don't preview ourselves, when a handler is registered.
    fn wants_handler(&mut self, path: &Path, e: &Entry, cx: &mut Context<Self>) -> bool {
        if e.is_dir() || e.is_cloud_placeholder() || matches!(icons::category(e), Category::Image) || is_text_like(e) {
            return false;
        }
        let ext = e.ext.to_string();
        if ext.is_empty() {
            return false;
        }
        // Design files show the picture saved inside them (their thumbnail): CorelDRAW's preview
        // handler draws only the page, an empty sheet when the design sits beside it. Adobe's
        // handler for Illustrator / EPS draws the artwork itself, so it stays when installed.
        if rf_win::design::is_design_ext(&ext) && !matches!(ext.as_str(), "ai" | "eps" | "epsf") {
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
        let folder_size = if e.is_dir() && !crate::archive_view::is_browsable_path(path) && !waits {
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

    /// Called by the workspace whenever the focused item may have changed.
    pub fn set_target(&mut self, target: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        match target_decision(&self.target, &target) {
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
            TargetDecision::New => {}
        }
        // A video poster must not stand in for a document while its handler is being looked up.
        if !hold_between_same_kind(&self.target, &target) {
            self.last_thumb = None;
        }
        if should_reset_scroll(&self.target, &target) {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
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
        self._autoplay_task = None;
        self._task = None;
        self.ts_video = None;
        self.spans = None;
        self.media = None;
        self._media_task = None;
        self.extra = None;
        self._extra_task = None;
        // (an extraction still running for the previous target stops)
        self.archive_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        self._archive_task = None;
        self.fetching = false;
        self.play_wait = None;
        // by the path alone (no disk access on the UI thread): a parent named like an archive
        let in_archive = self.target.as_ref().is_some_and(|(path, _)| path.ancestors().skip(1).any(|a| a.as_os_str().len() > 3 && crate::archive_view::is_browsable(a)));
        self.in_archive = in_archive;
        if let Some((path, e)) = &self.target {
            let p = path.clone();
            let work: Option<Task<Option<Extra>>> = if e.is_dir() || e.is_cloud_placeholder() {
                None
            } else if crate::archive_view::is_browsable(path) {
                Some(cx.background_spawn(async move {
                    let all = crate::archive_view::list_inside(&p, Path::new("")).ok()?;
                    let total = all.len();
                    let mut v: Vec<(String, bool, u64)> = all.into_iter().map(|e| (e.name.to_string(), e.is_dir(), e.size)).collect();
                    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
                    v.truncate(200);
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
                let work = cx.background_spawn(async move { rf_win::props::media_props(&p2) });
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
            if e.is_dir() && !crate::archive_view::is_browsable_path(path) && !on_request {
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
                            let text = read_text_head(&r);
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
    if e.is_dir() && !crate::archive_view::is_browsable_path(path) {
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
    if buf.iter().take(4096).filter(|&&b| b == 0).count() > 2 {
        return None; // binary
    }
    // UTF-16 LE BOM
    if buf.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = buf[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&u));
    }
    // UTF-8 (with or without BOM), else the locale's legacy ANSI page (Turkish: Windows-1254)
    let s = rf_win::encoding::decode_text(buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf));
    // keep it light: at most 400 lines
    Some(s.lines().take(400).collect::<Vec<_>>().join("\n"))
}

/// Archive contents / shortcut target block of the pane.
fn render_extra(p: &Palette, x: &Extra) -> AnyElement {
    render_extra_sized(p, x, false)
}

/// `tall`: the block fills the height of its box (the pane at the bottom) instead of stopping at 300 px.
fn render_extra_sized(p: &Palette, x: &Extra, tall: bool) -> AnyElement {
    match x {
        Extra::Archive(list, total) => {
            let rows = list.iter().map(|(name, dir, size)| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(Icon::new(if *dir { L::Folder } else { L::File }).size(icon::XS).text_color(p.text_secondary))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(crate::rtl::display_text(&name)))
                    .children((!*dir).then(|| div().text_color(p.text_tertiary).child(format::size(*size))))
            });
            v_flex()
                .id("pv-archive")
                .w_full()
                .when(!tall, |d| d.max_h(px(300.)))
                .when(tall, |d| d.h_full())
                .overflow_y_scroll()
                .p_2()
                .gap_1()
                .rounded(theme::RADIUS_SM)
                .bg(p.tile_bg)
                .border_1()
                .border_color(p.border)
                .child(div().text_xs().text_color(p.text_secondary).child(format!("{} — {}", t!("Arşiv içeriği"), crate::i18n::items(*total))))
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

/// The height of the bar over the pane while two files are selected (issue 1915).
const PAIR_BAR_H: f32 = 36.;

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
                let wide = self.wide;
                self.wide = wide.map(|(w, h)| (w, (h - PAIR_BAR_H).max(0.)));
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
            .h(px(PAIR_BAR_H))
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().text_color(p.text_secondary).child(label))
            .child(
                div()
                    .id("pair-compare")
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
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
                std::thread::spawn(move || snapshot.save());
            });
        }));
        cx.notify();
    }

    /// The pane as it is for one item (what `render` shows under the bar of a pair).
    fn render_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_window(window);
        let mut col = v_flex().id("preview").size_full().p_3().gap_3().overflow_y_scroll().track_scroll(&self.scroll);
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
        let real = self.real_of(&path);
        let handler = !self.is_hidden() && real.is_some() && self.wants_handler(&path, &e, cx);
        let playable = !handler && self.playable(&path, &e);
        let video = matches!(cat, Category::Video);
        self.maybe_autoplay(&path, cat, playable, real.as_ref(), window, cx);
        let video_on = playable && video && !self.is_hidden() && self.player.as_ref().is_some_and(|pl| pl.path == path && pl.started);
        // Without the file details under it the picture takes the pane's whole height, as Explorer's preview pane does (asked on the
        // rustyfiles Discord: "full half of the screen view would make it work like Windows"); a text or an archive's list below
        // keeps the fixed sizes.
        let fill = !cx.global::<crate::settings::Settings>().preview_details
            && !self.text.as_ref().is_some_and(|(tp, _)| *tp == path)
            && !self.extra.as_ref().is_some_and(|(xp, _)| *xp == path);
        // The picture's height at the right: dragged from the line under it (issue 1133); a document page starts taller than a picture.
        let picture_default = if handler { rf_core::previewpane::PICTURE_HANDLER_DEFAULT_H } else { rf_core::previewpane::PICTURE_DEFAULT_H };
        let picture_h = rf_core::previewpane::stored_picture_height(cx.global::<crate::settings::Settings>().preview_picture_height, picture_default);
        let visual_box: AnyElement = if video_on {
            // our player draws the video here (its own window, kept over this box)
            let me = cx.entity().downgrade();
            let hp = path.clone();
            div()
                .w_full()
                .h(px(if fill { 232. } else { picture_h }))
                .flex_shrink_0()
                .rounded(theme::RADIUS)
                .bg(gpui::black())
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let _ = me.update(cx, |pv, _| pv.place_video(hp.clone(), bounds, window));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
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
            let thumb = self.thumb_or_hold(&dir, &e, want, cx);
            // Settings › "Windows' icons while pictures load" › "Preview pane": what has no picture shows Windows' own big icon for its
            // type (a folder's, a program's own), as Explorer's preview pane does, instead of ours
            let preview_win_icons = cx.global::<crate::settings::Settings>().effective_windows_preview_icons().applies(e.is_dir());
            // (a program's, a shortcut's or a `.url`'s own icon is the file's own picture, not a placeholder for one still loading: it comes
            //  from `thumb_or_hold` whatever this setting says, so it is not asked for twice — issue 3290)
            let windows_icon = if thumb.is_none() && preview_win_icons && !icons::has_own_icon(&e) {
                self.images.update(cx, |c, cx| c.windows_icon(&dir, &e, 256, cx))
            } else {
                None
            };
            // The picture keeps a 12 px breathing room inside its box, as it did before the box could be dragged taller.
            let image_h = (picture_h - 12.).max(0.);
            let visual: AnyElement = match (thumb, windows_icon) {
                (Some(im), _) => img(im).w_full().map(|i| if fill { i.h_full() } else { i.h(px(image_h)) }).object_fit(ObjectFit::Contain).into_any_element(),
                (None, Some(icon)) => img(icon).size(px(128.)).object_fit(ObjectFit::Contain).into_any_element(),
                (None, None) if preview_win_icons => div().size(px(96.)).flex_shrink_0().into_any_element(),
                (None, None) => Icon::new(icons::icon_for(cat)).size(px(96.)).text_color(theme::kind_color(cat, p.dark)).into_any_element(),
            };
            div()
                .w_full()
                .map(|d| if fill { d.flex_1().min_h(px(232.)) } else { d.h(px(picture_h)) })
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS)
                .bg(p.hover)
                .child(visual)
                .into_any_element()
        };
        // a text file whose text is shown: no big type icon above it, the text takes the room (issue 800)
        let text_only = !playable && !icons::has_thumbnail(&e) && self.text.as_ref().is_some_and(|(tp, _)| *tp == path);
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
            .when(playable, |c| c.child(self.render_player_bar(&p, video, cx)))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::rtl::display_text(&e.name)),
            );

        if let Some((tp, text)) = &self.text {
            if *tp == path {
                col = col.child(
                    div()
                        .id("preview-text")
                        .w_full()
                        .max_h(px(if text_only { 640. } else { 360. }))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.tile_bg)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .map(|d| match text {
                            PreviewText::Markdown(doc) => doc.in_pane(d, window),
                            PreviewText::Plain(t) if is_table(&e) => d.p_0().child(table_preview("pv-table", t, &e.ext, &p)),
                            PreviewText::Plain(t) => d.font_family("Cascadia Mono").text_color(p.text_secondary)
                                .child(code_text(t, self.spans.as_ref().filter(|(sp, _)| *sp == path).map(|(_, s)| s.as_ref()), window, cx)),
                        }),
                );
            }
        }
        if let Some((xp, x)) = &self.extra {
            if *xp == path {
                col = col.child(render_extra(&p, x));
            }
        }

        let mut props = v_flex().w_full().gap_1p5();
        for (k, v) in self.property_rows(&path, &e, cx) {
            props = props.child(prop_row(&p, k, v));
        }
        let hash_section: Option<AnyElement> = if e.is_dir() {
            // a folder's size on request (discussion 1127): the button until it is asked for
            let asked = self.folder_size.as_ref().is_some_and(|(fp, _)| *fp == path);
            (cx.global::<crate::settings::Settings>().preview_folder_size_on_request && !asked && !crate::archive_view::is_browsable_path(&path)).then(|| {
                let path2 = path.clone();
                div()
                    .id("folder-size-btn")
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
                div()
                    .id("hash-btn")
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
        self.with_scrollbar(col.child(div().w_full().h(px(1.)).bg(p.divider)).child(props).children(hash_section).into_any_element())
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

/// 1234567 → "1.234.567"
pub(crate) fn group(n: u64) -> String {
    let sep = if crate::i18n::is_tr() { '.' } else { ',' };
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
fn tips_frame(window: &Window, cx: &mut App) {
    let win = window.window_handle().window_id().as_u64();
    let Some(frame) = CLEAR_TIPS.with(|t| t.borrow_mut().frame(win)) else { return };
    cx.defer(move |_| with_tips(|t| t.sweep(win, frame)));
}

#[cfg(not(windows))]
fn tips_frame(_window: &Window, _cx: &mut App) {}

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
    if rf_win::preview_host::host_exists() {
        rf_win::sta::run_preview(move |_| rf_win::preview_host::set_holes(holes));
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
    /// A size under one unit is said once (the hover card showed "14 bytes (14 bytes)").
    #[test]
    fn a_small_size_is_not_said_twice() {
        let small = super::size_and_bytes(14);
        assert!(!small.contains('('), "{small}");
        let big = super::size_and_bytes(2_516_582);
        assert!(big.contains('(') && big.contains(&super::group(2_516_582)), "{big}");
    }

    use super::{item_property_rows, left_at};
    use rf_core::{Entry, EntryKind};
    use std::path::Path;

    #[test]
    fn a_file_stopped_part_way_goes_on_from_there_and_one_at_either_end_starts_over() {
        assert_eq!(left_at(95.5, 240.0), Some(95.5));
        assert_eq!(left_at(1.0, 240.0), None, "it had hardly begun");
        assert_eq!(left_at(239.0, 240.0), None, "it was at its end");
        assert_eq!(left_at(240.0, 240.0), None);
        assert_eq!(left_at(30.0, 0.0), None, "a length that is not known yet");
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
        assert!(super::hold_between_same_kind(&video, &file("other.mkv")));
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
        for name in ["setup.exe", "tool.scr", "Game.lnk", "docs.url"] {
            let e = file(name);
            assert!(has_picture_to_ask(&e), "{name}: its icon is its own picture");
            assert_eq!(pane_ask_px(&e, 1280), 256, "{name}: asked at Windows' largest icon, not at the box");
        }
        // a content thumbnail is still asked at the pane's own size
        let photo = file("photo.jpg");
        assert!(has_picture_to_ask(&photo));
        assert_eq!(pane_ask_px(&photo, 384), 384);
        // a type icon is no picture to ask for, and neither is a folder named like a program
        for e in [file("lib.dll"), file("data.msi"), file("notes.txt"), Entry::new("setup.exe", EntryKind::Dir, 0, 0, 0, 0x10)] {
            assert!(!has_picture_to_ask(&e), "{}", e.name);
            assert_eq!(pane_ask_px(&e, 384), 384, "{}", e.name);
        }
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
