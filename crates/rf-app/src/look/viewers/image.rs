//! Resim görüntüleyici: önce kabuk küçük resmi, sonra tam görüntü (arka planda çözülür);
//! tekerlekle %10 yakınlaştırma (sığdır ve %100'de yapışır), sürükle-kaydır, çift tık sığdır,
//! düzey göstergesi, saydamlıkta damalı zemin, animasyon, EXIF katmanı, kopyala, PNG kaydet,
//! renkleri ters çevir, 90° döndür (yalnız görünüm), koyu/açık zemin.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::look::decode::DecodedSource;
use rf_win::thumbs::Bgra;

use super::animation::Player;
use super::zoom;
use crate::look::viewer::{Loaded, MoreItem, Prepared, Probe, ThemeChoice, Viewer};
use crate::look::config::LookSettings;
use crate::settings::LookImageTheme;
use crate::t;

/// QuickLook'un resim görüntüleyicisinin tanıdığı uzantılar.
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "jpe", "png", "apng", "gif", "bmp", "dib", "ico", "cur", "webp", "avif", "heic", "heif", "hif", "tif", "tiff", "svg",
    "svgz", "svghmi", "tga", "psd", "psb", "dds", "exr", "hdr", "jxl", "qoi", "pbm", "pgm", "ppm", "pnm", "wdp", "jxr", "arw", "cr2", "cr3", "crw", "dng",
    "erf", "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "rwl", "sr2", "srf", "srw", "x3f",
];

/// Tam görüntünün en uzun kenarı (GPU doku sınırının altında).
pub(super) const MAX_SIDE: u32 = 8192;
const RAW_PREVIEW_SIDE: u32 = 2560;
/// How long a picture may take before the window says that it is loading. Most are there sooner, and the words only flashed
/// while stepping from one to the next (#9359).
const LOADING_WORDS_AFTER: Duration = Duration::from_millis(250);
/// How often a playing film asks whether its window can be seen, and so how soon it goes on once it can.
const LOOK_EVERY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct ImageViewer {
    view: Option<Entity<ImageView>>,
    active: Option<Rc<Cell<bool>>>,
    loaded: Option<LoadedImage>,
}

struct LoadedImage {
    dims: Option<(u32, u32)>,
}

fn load_image(f: &Probe) -> LoadedImage {
    let dims = if rf_win::look::decode::is_raw(&f.ext) {
        None
    } else {
        rf_win::look::decode::dimensions(&f.path)
    };
    LoadedImage { dims }
}

impl Viewer for ImageViewer {
    fn name(&self) -> &'static str {
        "image"
    }
    fn priority(&self) -> i32 {
        0
    }
    fn can_handle(&self, f: &Probe) -> bool {
        // design files (CorelDRAW, EPS, Krita…): the picture saved inside them
        f.is_file() && (EXTENSIONS.contains(&f.ext.as_str()) || rf_win::design::sniff(&f.ext, &f.head))
    }
    fn loader(&self) -> Option<fn(&Probe) -> Loaded> {
        Some(|f| Box::new(load_image(f)))
    }
    fn take_loaded(&mut self, loaded: Loaded) {
        self.loaded = loaded.downcast::<LoadedImage>().ok().map(|l| *l);
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let name = super::file_name(&f.path);
        let raw = rf_win::look::decode::is_raw(&f.ext);
        let loaded = self.loaded.take();
        let path = f.path.clone();
        self.cleanup();
        let dims = loaded.unwrap_or_else(|| load_image(f)).dims;
        let active = Rc::new(Cell::new(true));
        self.active = Some(active.clone());
        self.view = Some(cx.new(|cx| ImageView::new(path, dims, raw, active, cx)));
        let (w, h) = dims.map_or((800.0, 600.0), |(w, h)| (w as f32, h as f32));
        let title = match dims {
            _ if rf_win::design::only_small_picture(&f.head) => format!("{name} ({})", t!("yalnızca dosyadaki küçük resim")),
            // (a design file's picture is its preview, not the design's size)
            _ if rf_win::design::is_design_ext(&f.ext) => name,
            Some((w, h)) => format!("{w}×{h}: {name}"),
            None => name,
        };
        let mut p = Prepared::new((w.max(240.0), h.max(160.0)), title);
        p.overlay_titlebar = true;
        p.drag_by_body = false;
        p.theme = Some(match cx.global::<LookSettings>().look_image_theme {
            LookImageTheme::Dark => ThemeChoice::Dark,
            LookImageTheme::Light => ThemeChoice::Light,
        });
        p
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn more_menu(&self, cx: &App) -> Vec<MoreItem> {
        let Some(v) = self.view.clone() else { return vec![] };
        let has_exif = !v.read(cx).exif.is_empty();
        let item = |label: &'static str, f: fn(&mut ImageView, &mut Window, &mut Context<ImageView>)| {
            let v = v.clone();
            MoreItem {
                label: label.into(),
                enabled: true,
                action: Rc::new(move |window: &mut Window, cx: &mut App| v.update(cx, |iv, cx| f(iv, window, cx))),
            }
        };
        vec![
            item(t!("Panoya kopyala"), |v, _, cx| v.copy(cx)),
            item(t!("PNG olarak kaydet…"), |v, _, cx| v.save_png(cx)),
            item(t!("Sola döndür"), |v, _, cx| v.turn(3, cx)),
            item(t!("Sağa döndür"), |v, _, cx| v.turn(1, cx)),
            item(t!("Renkleri ters çevir"), |v, _, cx| v.toggle_invert(cx)),
            // Pictures without EXIF data have no overlay to show, so leaving the item enabled made clicks look broken.
            item(t!("EXIF bilgisi"), |v, _, cx| {
                v.show_exif = !v.show_exif;
                cx.notify();
            })
            .enabled(has_exif),
            item(t!("Zemin: koyu/açık"), |_, _, cx| {
                crate::look::config::update(cx, |s| {
                    s.look_image_theme = match s.look_image_theme {
                        LookImageTheme::Dark => LookImageTheme::Light,
                        LookImageTheme::Light => LookImageTheme::Dark,
                    }
                });
                cx.notify();
            }),
        ]
    }
    fn on_key(&mut self, key: &str, mods: &Modifiers, _window: &mut Window, cx: &mut App) -> bool {
        let (Some(v), Some(quarters)) = (&self.view, turn_of_key(key, mods)) else { return false };
        v.update(cx, |v, cx| v.turn(quarters, cx));
        true
    }
    fn cleanup(&mut self) {
        if let Some(active) = self.active.take() {
            active.set(false);
        }
        self.view = None;
        self.loaded = None;
    }
}

impl Drop for ImageViewer {
    fn drop(&mut self) {
        self.cleanup();
    }
}

enum State {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageAction {
    Copy,
    SavePng,
}

#[derive(Default)]
struct PendingActions(Vec<ImageAction>);

impl PendingActions {
    fn push(&mut self, action: ImageAction) {
        if !self.0.contains(&action) {
            self.0.push(action);
        }
    }

    fn take(&mut self) -> Vec<ImageAction> {
        std::mem::take(&mut self.0)
    }
}

fn detail_improves(current: (u32, u32), candidate: (u32, u32)) -> bool {
    let (w, h) = current;
    let (nw, nh) = candidate;
    candidate != current && nw >= w && nh >= h && rf_win::look::decode::same_raw_aspect(current, candidate)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Some(Self { len: metadata.len(), modified: metadata.modified().ok(), created: metadata.created().ok() })
    }
}

struct RawPreview {
    orientation: u8,
    size: (u32, u32),
    stamp: Option<FileStamp>,
}

pub struct ImageView {
    path: PathBuf,
    active: Rc<Cell<bool>>,
    /// The window it is drawn in (0 until it is).
    hwnd: isize,
    /// Asıl boyut (döndürülmüş); yakınlaştırma buna göre.
    dims: Option<(f32, f32)>,
    thumb: Option<Arc<RenderImage>>,
    /// The picture on screen; of an animation, the frame it is at (the others are the player's).
    frame: Option<Arc<RenderImage>>,
    player: Option<Player>,
    /// The turn and the inversion the player makes its frames with.
    player_look: (u8, bool),
    play_task: Option<Task<()>>,
    has_alpha: bool,
    exif: Vec<(String, String)>,
    state: State,
    /// The picture has taken `LOADING_WORDS_AFTER` and is still not here: the window says so.
    loading_words: bool,
    /// None = sığdır.
    zoom: Option<f32>,
    offset: (f32, f32),
    drag: Option<((f32, f32), (f32, f32))>,
    label_until: Option<Instant>,
    label_task: Option<Task<()>>,
    inverted: bool,
    frame_inverted: bool,
    /// Clockwise quarter turns asked for (issue 4305). Only the view turns: the file stays as it is.
    turned: u8,
    /// The turn that `dims`, `thumb` and `frame` have now; it follows `turned` once the turned pixels are ready.
    shown_turned: u8,
    redraw_task: Option<Task<()>>,
    redraw_generation: u64,
    show_exif: bool,
    raw_detail: Option<Task<()>>,
    pending_actions: PendingActions,
    _tasks: Vec<Task<()>>,
}

fn render_image(b: &Bgra) -> Option<Arc<RenderImage>> {
    render_image_owned(Bgra { width: b.width, height: b.height, data: b.data.clone() })
}

/// [`render_image`] taking the pixels over (no copy: a 24 MP photo is a 96 MB buffer).
pub(super) fn render_image_owned(b: Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// A frame's pixels back out of the picture the GPU draws.
fn pixels_of(img: &RenderImage) -> Option<Bgra> {
    let s = img.size(0);
    Some(Bgra { width: s.width.0 as u32, height: s.height.0 as u32, data: img.as_bytes(0)?.to_vec() })
}

/// The decoded image as the view keeps it, made off the UI thread.
struct Ready {
    source: DecodedSource,
    width: u32,
    height: u32,
    exif: Vec<(String, String)>,
    has_alpha: bool,
    frame: Option<Arc<RenderImage>>,
    player: Option<Player>,
    /// The turn its size and frame already have (see `ImageView::turned`).
    turned: u8,
}

impl Ready {
    fn turn(mut self, quarters: u8) -> Self {
        if quarters % 4 != 0 {
            (self.width, self.height) = turned_size((self.width, self.height), quarters);
            self.frame = self.frame.and_then(|f| render_image_owned(turn_pixels(pixels_of(&f)?, quarters)));
            self.turned = (self.turned + quarters) % 4;
        }
        self
    }
}

fn ready(d: rf_win::look::decode::Decoded) -> Ready {
    let frame = d.frames.into_iter().next().map(|(b, _)| b);
    let has_alpha = frame.as_ref().is_some_and(|b| see_through(&b.data));
    Ready { source: d.source, width: d.width, height: d.height, exif: d.exif, has_alpha, frame: frame.and_then(render_image_owned), player: None, turned: 0 }
}

pub(super) fn see_through(data: &[u8]) -> bool {
    data.chunks_exact(4).any(|p| p[3] < 255)
}

/// How long a frame of an animation stays on screen, by the time its file gives it (ms).
///
/// WHY. Many old GIFs give no time, or 10 ms, and were made for browsers, which show such a frame for 100 ms. Taken at its word the
/// film races.
pub(super) fn shown_for(ms: u32) -> u32 {
    if ms <= 10 { 100 } else { ms.max(20) }
}

/// An animation as soon as its first frames are there; `None` when the file is no animation.
fn ready_to_play(path: &Path) -> Option<Ready> {
    let player = Player::start(path, 0, false)?;
    let (image, has_alpha) = player.shown()?;
    let (width, height) = size_of(&image);
    Some(Ready { source: DecodedSource::Image, width, height, exif: Vec::new(), has_alpha, frame: Some(image), player: Some(player), turned: 0 })
}

fn size_of(img: &RenderImage) -> (u32, u32) {
    let s = img.size(0);
    (s.width.0 as u32, s.height.0 as u32)
}

pub(super) fn invert_pixels(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        px[0] = 255 - px[0];
        px[1] = 255 - px[1];
        px[2] = 255 - px[2];
    }
}

/// The picture turned clockwise by this many quarter turns.
pub(super) fn turn_pixels(b: Bgra, quarters: u8) -> Bgra {
    use image::imageops::{rotate90, rotate180, rotate270};
    let turn = match quarters % 4 {
        1 => rotate90,
        2 => rotate180,
        3 => rotate270,
        _ => return b,
    };
    // (the turn moves whole pixels, so the order of their colours does not matter)
    let Some(img) = image::RgbaImage::from_raw(b.width, b.height, b.data) else { return Bgra { width: 0, height: 0, data: Vec::new() } };
    let img = turn(&img);
    Bgra { width: img.width(), height: img.height(), data: img.into_raw() }
}

/// A size after this many quarter turns.
fn turned_size<T>((w, h): (T, T), quarters: u8) -> (T, T) {
    if quarters % 2 == 1 { (h, w) } else { (w, h) }
}

/// The clockwise quarter turns still missing between the turn on screen and the one asked for.
fn turns_left(shown: u8, wanted: u8) -> u8 {
    (wanted + 4 - shown) % 4
}

/// The clockwise quarter turns a key asks for: Ctrl+R to the right, Ctrl+Shift+R to the left.
fn turn_of_key(key: &str, mods: &Modifiers) -> Option<u8> {
    (key == "r" && mods.control && !mods.alt && !mods.platform).then_some(if mods.shift { 3 } else { 1 })
}

fn encode_png(b: Bgra, invert: bool) -> Option<Vec<u8>> {
    let mut rgba = b.data;
    if invert {
        invert_pixels(&mut rgba);
    }
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let img = image::RgbaImage::from_raw(b.width, b.height, rgba)?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// The checker texture's tiles covering a picture shown at `shown` (width, height) px.
fn checker_tiles(shown: (f32, f32), dark: bool) -> Vec<AnyElement> {
    const TILE: f32 = 1024.;
    let cols = (shown.0 / TILE).ceil().clamp(1., 64.) as u32;
    let rows = (shown.1 / TILE).ceil().clamp(1., 64.) as u32;
    let tex = checker(dark);
    (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .map(|(r, c)| gpui::img(tex.clone()).absolute().left(px(c as f32 * TILE)).top(px(r as f32 * TILE)).w(px(TILE)).h(px(TILE)).into_any_element())
        .collect()
}

/// Damalı zemin dokusu (bir kez üretilir; pencere iş parçacığında).
fn checker(dark: bool) -> Arc<RenderImage> {
    thread_local! {
        static C: std::cell::RefCell<[Option<Arc<RenderImage>>; 2]> = const { std::cell::RefCell::new([None, None]) };
    }
    C.with(|c| {
        let mut c = c.borrow_mut();
        let slot = &mut c[dark as usize];
        slot.get_or_insert_with(|| {
            let (n, cell) = (1024u32, 8u32);
            let (a, b) = if dark { (0x2a, 0x36) } else { (0xff, 0xe6) };
            let mut data = Vec::with_capacity((n * n * 4) as usize);
            for y in 0..n {
                for x in 0..n {
                    let v = if ((x / cell) + (y / cell)) % 2 == 0 { a } else { b };
                    data.extend_from_slice(&[v, v, v, 255]);
                }
            }
            render_image(&Bgra { width: n, height: n, data }).expect("checker")
        })
        .clone()
    })
}

/// From this many pixels on, pictures are decoded one at a time (about 160 MB once decoded).
const HEAVY_PIXELS: u64 = 40_000_000;

fn is_heavy((w, h): (u32, u32)) -> bool {
    u64::from(w) * u64::from(h) >= HEAVY_PIXELS
}

/// The right to decode a very large picture, held until it is decoded; nothing for any other picture.
///
/// WHY. A decoder cannot be stopped half way. Stepping through 15000 x 15000 pictures left one running for every picture passed, each
/// with hundreds of MB, until the memory was gone (issue 8952). A picture that is passed while it waits here is never decoded: its
/// view drops the task.
async fn turn_to_decode(path: &Path, dims: Option<(f32, f32)>) -> Option<futures::lock::MutexGuard<'static, ()>> {
    static TURN: futures::lock::Mutex<()> = futures::lock::Mutex::new(());
    let dims = dims.map(|(w, h)| (w as u32, h as u32)).or_else(|| rf_win::look::decode::dimensions(path))?;
    if is_heavy(dims) { Some(TURN.lock().await) } else { None }
}

impl ImageView {
    fn new(path: PathBuf, dims: Option<(u32, u32)>, raw: bool, active: Rc<Cell<bool>>, cx: &mut Context<Self>) -> Self {
        let mut v = Self {
            path: path.clone(),
            active,
            hwnd: 0,
            dims: dims.map(|(w, h)| (w as f32, h as f32)),
            thumb: None,
            frame: None,
            player: None,
            player_look: (0, false),
            play_task: None,
            has_alpha: false,
            exif: Vec::new(),
            state: State::Loading,
            loading_words: false,
            zoom: None,
            offset: (0.0, 0.0),
            drag: None,
            label_until: None,
            label_task: None,
            inverted: false,
            frame_inverted: false,
            turned: 0,
            shown_turned: 0,
            redraw_task: None,
            redraw_generation: 0,
            show_exif: false,
            raw_detail: None,
            pending_actions: PendingActions::default(),
            _tasks: Vec::new(),
        };
        // pencere kapanınca ya da başka dosyaya geçilince GPU dokuları bırakılır
        cx.on_release(|v: &mut Self, cx| {
            let film = v.player.take().map(Player::stop).unwrap_or_default();
            for img in film.into_iter().chain(v.frame.take()).chain(v.thumb.take()) {
                cx.drop_image(img, None);
            }
        })
        .detach();
        v._tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_WORDS_AFTER).await;
            let _ = this.update(cx, |v, cx| {
                if matches!(v.state, State::Loading) {
                    v.loading_words = true;
                    cx.notify();
                }
            });
        }));
        if raw {
            let load = cx.background_spawn(async move {
                let stamp = FileStamp::read(&path);
                let preview = rf_win::look::decode::decode_raw_preview(&path, RAW_PREVIEW_SIDE)?;
                if stamp != FileStamp::read(&path) {
                    return None;
                }
                let raw_preview = RawPreview { orientation: preview.orientation, size: (preview.width, preview.height), stamp };
                Some((ready(preview), raw_preview))
            });
            v._tasks.push(cx.spawn(async move |this, cx| {
                let preview = match load.await {
                    Some((image, preview)) => Some((Self::turn_like_view(&this, image, cx).await, preview)),
                    None => None,
                };
                let _ = this.update(cx, |v, cx| {
                    if !v.active.get() {
                        return;
                    }
                    match preview {
                        Some((image, preview)) => {
                            v.loaded(Ok(image), Some(preview), cx);
                        }
                        None => v.load_with_thumbnail(true, cx),
                    }
                });
            }));
        } else {
            v.load_with_thumbnail(false, cx);
        }
        v
    }

    fn load_with_thumbnail(&mut self, raw: bool, cx: &mut Context<Self>) {
        use rf_win::look::decode::{decode_full, decode_picture};
        use rf_win::thumbs::Kind;

        // önce kabuk küçük resmi (çoğunlukla önbellekte, anında)
        let p = self.path.clone();
        let kind = if raw { Kind::ThumbnailOnly } else { Kind::Thumbnail };
        let thumb = cx.background_spawn(async move { rf_win::thumbs::get_image(&p, 256, kind).ok() });
        self._tasks.push(cx.spawn(async move |this, cx| {
            if let Some(t) = thumb.await {
                let _ = this.update(cx, |v, cx| {
                    if v.active.get() && v.frame.is_none() {
                        let t = turn_pixels(t, v.shown_turned);
                        v.dims.get_or_insert((t.width as f32, t.height as f32));
                        v.thumb = render_image_owned(t);
                        cx.notify();
                    }
                });
            }
        }));
        let path = self.path.clone();
        let decode = if raw { decode_picture } else { decode_full };
        let dims = self.dims;
        let full = cx.background_spawn(async move {
            let _turn = turn_to_decode(&path, dims).await;
            match ready_to_play(&path) {
                Some(film) => Ok(film),
                None => decode(&path, MAX_SIDE).map(ready),
            }
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let r = match full.await {
                Ok(d) => Ok(Self::turn_like_view(&this, d, cx).await),
                e => e,
            };
            let _ = this.update(cx, |v, cx| v.loaded(r, None, cx));
        }));
    }

    /// A picture that finished loading, turned the way the view is by now, so that it does not first appear upright.
    async fn turn_like_view(this: &WeakEntity<Self>, d: Ready, cx: &mut AsyncApp) -> Ready {
        match this.read_with(cx, |v, _| v.turned) {
            Ok(quarters) if quarters != 0 => cx.background_spawn(async move { d.turn(quarters) }).await,
            _ => d,
        }
    }

    fn loaded(&mut self, r: anyhow::Result<Ready>, preview: Option<RawPreview>, cx: &mut Context<Self>) {
        if !self.active.get() {
            return;
        }
        match r {
            Ok(d) => {
                log::debug!("look image {} ready via {:?}", self.path.display(), d.source);
                log::debug!("look image display size: {}x{}", d.width, d.height);
                match d.source {
                    DecodedSource::WindowsCodec => crate::look::trace::mark("windows codec image"),
                    DecodedSource::EmbeddedJpeg => crate::look::trace::mark("embedded JPEG image"),
                    DecodedSource::ShellThumbnail => crate::look::trace::mark("shell photo thumbnail"),
                    _ => {}
                }
                crate::look::trace::mark(if preview.is_some() { "raw embedded preview" } else { "tam resim" });
                // The full picture keeps the framing set on the thumbnail (#8512).
                if self.thumb.is_some() {
                    if let (Some(zoom), Some((width, _))) = (self.zoom, self.dims) {
                        self.zoom = Some(zoom::keep_shown_width(zoom, width, d.width as f32));
                    }
                }
                self.dims = Some((d.width as f32, d.height as f32));
                self.shown_turned = d.turned;
                self.exif = d.exif;
                self.has_alpha = d.has_alpha;
                self.show_frame(d.frame, cx);
                self.frame_inverted = false;
                if let Some(player) = d.player {
                    self.play(player, (0, false), cx);
                }
                self.refresh_frame(cx);
                if let Some(t) = self.thumb.take() {
                    cx.drop_image(t, None);
                }
                self.state = State::Ready;
            }
            Err(e) => {
                log::warn!("look image {}: {e:#}", self.path.display());
                self.state = State::Failed(e.to_string());
            }
        }
        if let Some(preview) = preview {
            self.load_raw_detail(preview, cx);
        } else if self.raw_detail.is_none() {
            self.run_pending_actions(cx);
        }
        cx.notify();
    }

    fn load_raw_detail(&mut self, preview: RawPreview, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.raw_detail = Some(cx.spawn(async move |this, cx| {
            // Let the first image paint and avoid starting a full decode when stepping past this file.
            cx.background_executor().timer(Duration::from_millis(60)).await;
            if !this.read_with(cx, |v, _| v.active.get()).unwrap_or(false) {
                return;
            }
            let result = cx.background_spawn(async move {
                let before = FileStamp::read(&path);
                if preview.stamp.is_some() && preview.stamp != before {
                    anyhow::bail!("RAW file changed after the preview was loaded");
                }
                let decoded = rf_win::look::decode::decode_raw_detail(&path, MAX_SIDE, preview.orientation, preview.size)?;
                if before != FileStamp::read(&path) {
                    anyhow::bail!("RAW file changed while loading detail");
                }
                Ok(ready(decoded))
            }).await;
            let result = match result {
                Ok(d) => Ok(Self::turn_like_view(&this, d, cx).await),
                e => e,
            };
            let _ = this.update(cx, |v, cx| {
                if !v.active.get() {
                    return;
                }
                match result {
                    Ok(mut detail) => {
                        if v.frame.as_ref().zip(detail.frame.as_ref()).is_some_and(|(preview, image)| {
                            detail_improves(turned_size(size_of(preview), v.shown_turned), turned_size(size_of(image), detail.turned))
                        }) {
                            if detail.turned != v.shown_turned {
                                v.zoom = None;
                            } else if let (Some(zoom), Some((width, _))) = (v.zoom, v.dims) {
                                v.zoom = Some(zoom * width / detail.width as f32);
                            }
                            if detail.exif.is_empty() {
                                detail.exif = std::mem::take(&mut v.exif);
                            }
                            v.loaded(Ok(detail), None, cx);
                        }
                    }
                    Err(e) => log::warn!("look RAW detail {}: {e:#}", v.path.display()),
                }
                v.raw_detail = None;
                v.run_pending_actions(cx);
            });
        }));
    }

    fn run_pending_actions(&mut self, cx: &mut Context<Self>) {
        for action in self.pending_actions.take() {
            match action {
                ImageAction::Copy => self.copy(cx),
                ImageAction::SavePng => self.save_png(cx),
            }
        }
    }

    fn wait_for_image(&mut self, action: ImageAction) -> bool {
        if !self.active.get() {
            return true;
        }
        if matches!(self.state, State::Loading) || self.raw_detail.is_some() {
            self.pending_actions.push(action);
            return true;
        }
        false
    }

    /// Puts a picture on screen in the place of the one there.
    fn show_frame(&mut self, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.frame, image);
        // (a frame the player still has stays with the GPU: it comes round again)
        if let Some(old) = old.filter(|f| !self.player.as_ref().is_some_and(|p| p.keeps(f))) {
            cx.drop_image(old, None);
        }
    }

    /// Plays the film from where `player` is; `look` is the turn and the inversion its frames have.
    fn play(&mut self, player: Player, look: (u8, bool), cx: &mut Context<Self>) {
        self.stop_film(cx);
        self.player = Some(player);
        self.player_look = look;
        self.play_task = Some(cx.spawn(async move |this, cx| {
            let mut wait = Duration::ZERO;
            let (mut seen, mut looked) = (true, Instant::now());
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |v, cx| {
                    // Nobody sees a minimized or covered window: the film rests at its frame, and with it the decoder, which waits
                    // for a frame to be shown.
                    if looked.elapsed() >= LOOK_EVERY {
                        looked = Instant::now();
                        seen = v.hwnd == 0 || rf_win::window::in_sight(v.hwnd);
                    }
                    if !seen {
                        return Some(LOOK_EVERY);
                    }
                    let step = v.player.as_ref()?.step(Instant::now());
                    if let Some((image, clear)) = step.shown {
                        // A GIF can open on an opaque canvas and clear it before the next frame.
                        v.has_alpha |= clear;
                        v.show_frame(Some(image), cx);
                        cx.notify();
                    }
                    for img in step.gone {
                        cx.drop_image(img, None);
                    }
                    step.wait
                });
                match next {
                    Ok(Some(next)) => wait = next,
                    _ => break,
                }
            }
        }));
    }

    fn stop_film(&mut self, cx: &mut Context<Self>) {
        self.play_task = None;
        for img in self.player.take().map(Player::stop).unwrap_or_default() {
            cx.drop_image(img, None);
        }
    }

    /// Starts the film again with the turn and the colours asked for: every frame is made anew, so it begins at its first. The frame
    /// on screen stands (`refresh_frame` turns it) until then.
    fn replay(&mut self, cx: &mut Context<Self>) {
        let look = (self.turned, self.inverted);
        self.stop_film(cx);
        self.player_look = look;
        let path = self.path.clone();
        let start = cx.background_spawn(async move { Player::start(&path, look.0, look.1) });
        self.play_task = Some(cx.spawn(async move |this, cx| {
            let Some(player) = start.await else { return };
            // (`play` puts its own task in the place of this one)
            let _ = this.update(cx, |v, cx| {
                let Some((image, _)) = player.shown().filter(|_| v.active.get()) else { return };
                // the turned copy of the old frame may still be on its way: this one takes its place
                v.redraw_generation = v.redraw_generation.wrapping_add(1);
                v.redraw_task = None;
                v.set_shown_turn(turns_left(v.shown_turned, look.0));
                v.frame_inverted = look.1;
                v.show_frame(Some(image), cx);
                v.play(player, look, cx);
                cx.notify();
            });
        }));
    }

    fn toggle_invert(&mut self, cx: &mut Context<Self>) {
        self.inverted = !self.inverted;
        self.refresh_frame(cx);
        cx.notify();
    }

    fn turn(&mut self, quarters: u8, cx: &mut Context<Self>) {
        self.turned = (self.turned + quarters) % 4;
        if self.frame.is_none() {
            // still loading: the small picture turns at once, and the full one comes in turned (`turn_like_view`)
            let quarters = turns_left(self.shown_turned, self.turned);
            if let Some(t) = self.thumb.take() {
                self.thumb = pixels_of(&t).and_then(|b| render_image_owned(turn_pixels(b, quarters)));
                cx.drop_image(t, None);
            }
            self.set_shown_turn(quarters);
        } else {
            self.refresh_frame(cx);
        }
        cx.notify();
    }

    /// What is on screen has been turned by this much: its size follows, and it is fitted to the window again.
    fn set_shown_turn(&mut self, quarters: u8) {
        if quarters != 0 {
            self.shown_turned = (self.shown_turned + quarters) % 4;
            self.dims = self.dims.map(|d| turned_size(d, quarters));
            self.zoom = None;
            self.drag = None;
        }
    }

    /// Brings the picture on screen to the colours and the turn asked for, off the UI thread; a film goes on with them.
    fn refresh_frame(&mut self, cx: &mut Context<Self>) {
        self.redraw_generation = self.redraw_generation.wrapping_add(1);
        self.redraw_task = None;
        // (a film has its task while its player is still being made, too)
        if self.play_task.is_some() && self.player_look != (self.turned, self.inverted) {
            self.replay(cx);
        }
        let quarters = turns_left(self.shown_turned, self.turned);
        let invert = self.inverted != self.frame_inverted;
        if !invert && quarters == 0 {
            return;
        }
        let Some(frame) = self.frame.clone() else { return };
        let generation = self.redraw_generation;
        let inverted = self.inverted;
        let work = cx.background_spawn(async move {
            let mut b = turn_pixels(pixels_of(&frame)?, quarters);
            if invert {
                invert_pixels(&mut b.data);
            }
            render_image_owned(b)
        });
        self.redraw_task = Some(cx.spawn(async move |this, cx| {
            let redrawn = work.await;
            let _ = this.update(cx, |v, cx| {
                if v.active.get() && v.redraw_generation == generation {
                    v.redraw_task = None;
                    if redrawn.is_some() {
                        v.show_frame(redrawn, cx);
                        v.frame_inverted = inverted;
                        v.set_shown_turn(quarters);
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn png_bytes(&self) -> Option<Vec<u8>> {
        let f = self.frame.as_ref()?;
        // (a turn or an inversion that is still being drawn is in the copy already)
        encode_png(turn_pixels(pixels_of(f)?, turns_left(self.shown_turned, self.turned)), self.inverted != self.frame_inverted)
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if self.wait_for_image(ImageAction::Copy) {
            return;
        }
        if let Some(png) = self.png_bytes() {
            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::PNG, png)));
        }
    }

    fn save_png(&mut self, cx: &mut Context<Self>) {
        if self.wait_for_image(ImageAction::SavePng) {
            return;
        }
        let Some(png) = self.png_bytes() else { return };
        let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "resim".into());
        crate::look::app::png_save_started(cx);
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{stem}.png")));
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(target))) = rx.await {
                if let Err(e) = cx.background_spawn(async move { std::fs::write(target, png) }).await {
                    log::warn!("look save png: {e}");
                }
            }
            cx.update(crate::look::app::png_save_finished);
        })
        .detach();
    }

    fn show_label(&mut self, cx: &mut Context<Self>) {
        self.label_until = Some(Instant::now() + Duration::from_millis(900));
        self.label_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(950)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// Şu anki ölçek, sığdırma ölçeği ve gösterilen boyut.
    fn layout(&self, area: (f32, f32)) -> Option<(f32, f32, (f32, f32))> {
        let dims = self.dims?;
        let fit = zoom::fit_zoom(dims, area);
        let z = self.zoom.unwrap_or(fit);
        Some((z, fit, (dims.0 * z, dims.1 * z)))
    }
}

fn area_of(window: &Window) -> (f32, f32) {
    let s = window.viewport_size();
    (f32::from(s.width), f32::from(s.height))
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hwnd = crate::look::window::hwnd_of(window);
        let light = cx.global::<LookSettings>().look_image_theme == LookImageTheme::Light;
        let (bg, fg) = if light { (rgb(0xf3f3f3), rgb(0x1a1a1a)) } else { (rgb(0x1c1c1c), rgb(0xf0f0f0)) };
        let area = area_of(window);
        let layout = self.layout(area);
        if let Some((_, _, shown)) = layout {
            self.offset = zoom::clamp_offset(self.offset, shown, area);
        }
        let (ox, oy) = self.offset;
        let image = self.frame.clone().or_else(|| self.thumb.clone());
        let label = self.label_until.filter(|t| Instant::now() < *t).and(layout).map(|(z, ..)| crate::i18n::pct(z * 100.0));

        let mut root = div()
            .id("look-image")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(bg)
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, window, cx| {
                // the wheel held and moved takes the picture along, as the left button does; it does not zoom
                if rf_ui::wheel_pan::sending() {
                    let by = ev.delta.pixel_delta(window.line_height());
                    v.offset = (v.offset.0 + f32::from(by.x), v.offset.1 + f32::from(by.y));
                    cx.notify();
                    return;
                }
                // çentik: Windows'ta 3 satır (yumuşak kaydırma bunu parçalara bölerek gönderir);
                // dokunmatik yüzeyin piksel kaydırmasında ~100 piksel
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 100.0,
                    ScrollDelta::Lines(l) => l.y / 3.0,
                    // (a wheel set to one screen at a time: a page is one notch of zoom)
                };
                if dy == 0.0 {
                    return;
                }
                let area = area_of(window);
                let Some((z, fit, _)) = v.layout(area) else { return };
                let nz = zoom::step(z, fit, dy);
                let cursor = (f32::from(ev.position.x), f32::from(ev.position.y));
                v.offset = zoom::zoom_offset(v.offset, cursor, z, nz);
                v.zoom = if (nz - fit).abs() < 1e-6 { None } else { Some(nz) };
                v.show_label(cx);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                if ev.click_count == 2 {
                    v.zoom = None;
                    v.show_label(cx);
                    cx.notify();
                    return;
                }
                v.drag = Some(((f32::from(ev.position.x), f32::from(ev.position.y)), v.offset));
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, _| v.drag = None))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                if let Some((start, from)) = v.drag {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        v.drag = None;
                        return;
                    }
                    v.offset = (from.0 + f32::from(ev.position.x) - start.0, from.1 + f32::from(ev.position.y) - start.1);
                    cx.notify();
                }
            }));

        if let (Some(img_src), Some((_, _, shown))) = (image, layout) {
            if self.has_alpha && !self.inverted {
                root = root.child(
                    div()
                        .absolute()
                        .left(px(ox))
                        .top(px(oy))
                        .w(px(shown.0))
                        .h(px(shown.1))
                        .overflow_hidden()
                        // the 1024 px texture laid as tiles over the whole picture: placed once, a picture shown wider or taller than
                        // 1024 px had no checks on its far part (a wide transparent SVG logo, 2026-12-06)
                        .children(checker_tiles(shown, !light)),
                );
            }
            root = root.child(gpui::img(img_src).absolute().left(px(ox)).top(px(oy)).w(px(shown.0)).h(px(shown.1)).object_fit(ObjectFit::Fill));
        } else if let State::Failed(e) = &self.state {
            root = root.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(fg)
                    .child(t!("Bu resim açılamadı"))
                    .child(div().text_xs().opacity(0.7).child(e.clone())),
            );
        }
        if let Some(l) = label {
            root = root.child(
                div().absolute().inset_0().flex().items_center().justify_center().child(
                    div().px_4().py_2().rounded(px(8.)).bg(hsla(0., 0., 0., 0.6)).text_color(white()).text_lg().child(l),
                ),
            );
        }
        if self.show_exif && !self.exif.is_empty() {
            root = root.child(
                v_flex()
                    .id("look-exif")
                    .absolute()
                    .left(px(12.))
                    .bottom(px(12.))
                    .max_h(px((area.1 - 80.0).max(100.0)))
                    .overflow_y_scroll()
                    // Keep wheel scrolling and left clicks on the EXIF card from zooming, panning, or resetting the picture behind it.
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .p_3()
                    .gap_0p5()
                    .rounded(px(8.))
                    .bg(hsla(0., 0., 0., 0.65))
                    .text_color(white())
                    .text_xs()
                    .children(self.exif.iter().map(|(k, v)| h_flex().gap_2().child(div().opacity(0.7).child(k.clone())).child(v.clone()))),
            );
        }
        root.when(self.loading_words && matches!(self.state, State::Loading) && self.thumb.is_none(), |d| {
            d.child(div().absolute().inset_0().flex().items_center().justify_center().text_color(fg).opacity(0.6).child(t!("Yükleniyor…")))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gpui::Modifiers;
    use rf_win::thumbs::Bgra;

    use super::{FileStamp, ImageAction, ImageViewer, PendingActions, Probe, Viewer, detail_improves, encode_png, invert_pixels, turn_of_key, turn_pixels, turned_size, turns_left};

    fn probe(path: std::path::PathBuf) -> Probe {
        Probe { ext: Probe::ext_of(&path), path, head: Vec::new(), is_dir: false, exists: true }
    }

    /// Issue 8952: of two very large pictures the second waits, one that is passed meanwhile gives its place up, and a picture of an
    /// ordinary size never waits.
    #[test]
    fn very_large_pictures_are_decoded_one_at_a_time() {
        use futures::FutureExt;
        let path = std::path::Path::new("no such picture.png");
        let first = super::turn_to_decode(path, Some((15000., 15000.))).now_or_never().flatten();
        assert!(first.is_some());
        let mut passed = Box::pin(super::turn_to_decode(path, Some((15000., 15000.))));
        assert!(passed.as_mut().now_or_never().is_none());
        assert!(super::turn_to_decode(path, Some((6000., 4000.))).now_or_never().is_some_and(|turn| turn.is_none()));
        drop(passed);
        drop(first);
        assert!(super::turn_to_decode(path, Some((15000., 15000.))).now_or_never().flatten().is_some());
    }

    /// The 3×2 picture `1 2 3 / 4 5 6` turned, as its width, its height and the first byte of each pixel.
    fn turned(quarters: u8) -> (u32, u32, Vec<u8>) {
        let data = (1..=6u8).flat_map(|n| [n, n + 10, n + 20, n + 30]).collect();
        let b = turn_pixels(Bgra { width: 3, height: 2, data }, quarters);
        assert!(b.data.chunks_exact(4).all(|p| p[1] == p[0] + 10 && p[2] == p[0] + 20 && p[3] == p[0] + 30), "a pixel's bytes stay together");
        (b.width, b.height, b.data.chunks_exact(4).map(|p| p[0]).collect())
    }

    #[test]
    fn a_turn_to_the_right_brings_the_left_column_to_the_top() {
        assert_eq!(turned(1), (2, 3, vec![4, 1, 5, 2, 6, 3]));
    }

    #[test]
    fn a_turn_to_the_left_brings_the_right_column_to_the_top() {
        assert_eq!(turned(3), (2, 3, vec![3, 6, 2, 5, 1, 4]));
    }

    #[test]
    fn two_turns_stand_the_picture_on_its_head() {
        assert_eq!(turned(2), (3, 2, vec![6, 5, 4, 3, 2, 1]));
    }

    #[test]
    fn only_an_odd_number_of_turns_swaps_width_and_height() {
        assert_eq!([0, 1, 2, 3].map(|q| turned_size((30, 20), q)), [(30, 20), (20, 30), (30, 20), (20, 30)]);
    }

    #[test]
    fn a_turn_asked_for_while_another_is_drawn_adds_only_what_is_missing() {
        assert_eq!(turns_left(0, 1), 1);
        assert_eq!(turns_left(1, 3), 2);
        assert_eq!(turns_left(3, 0), 1, "a fourth turn to the right goes on to upright");
        assert_eq!(turns_left(2, 2), 0);
    }

    #[test]
    fn ctrl_r_turns_right_and_ctrl_shift_r_left() {
        let ctrl = Modifiers { control: true, ..Default::default() };
        assert_eq!(turn_of_key("r", &ctrl), Some(1));
        assert_eq!(turn_of_key("r", &Modifiers { shift: true, ..ctrl }), Some(3));
        assert_eq!(turn_of_key("r", &Modifiers { alt: true, ..ctrl }), None);
        assert_eq!(turn_of_key("r", &Modifiers::default()), None);
        assert_eq!(turn_of_key("c", &ctrl), None);
    }

    #[test]
    fn detail_must_add_pixels_without_changing_the_crop() {
        let preview = (1616, 1080);
        assert!(detail_improves(preview, (4608, 3072)));
        assert!(!detail_improves(preview, preview));
        assert!(!detail_improves(preview, (1024, 768)));
        assert!(!detail_improves(preview, (4000, 3000)));
        assert!(!detail_improves(preview, (1080, 1616)));
        assert!(!detail_improves(preview, (4000, 960)));
    }

    #[test]
    fn repeated_actions_during_decode_are_queued_once_in_order() {
        let mut pending = PendingActions::default();
        pending.push(ImageAction::SavePng);
        pending.push(ImageAction::Copy);
        pending.push(ImageAction::SavePng);
        pending.push(ImageAction::Copy);
        assert_eq!(pending.take(), vec![ImageAction::SavePng, ImageAction::Copy]);
        assert!(pending.take().is_empty());
        pending.push(ImageAction::Copy);
        assert_eq!(pending.take(), vec![ImageAction::Copy]);
    }

    #[test]
    fn inversion_preserves_alpha_and_is_reversible() {
        let original = [0, 64, 255, 118, 255, 1, 42, 254];
        let mut pixels = original;
        invert_pixels(&mut pixels);
        assert_eq!(pixels, [255, 191, 0, 118, 0, 254, 213, 254]);
        invert_pixels(&mut pixels);
        assert_eq!(pixels, original);
    }

    #[test]
    fn png_export_applies_an_inversion_that_has_not_been_rendered_yet() {
        let exported = encode_png(Bgra { width: 1, height: 1, data: vec![11, 37, 199, 127] }, true).unwrap();
        let pixels = image::load_from_memory_with_format(&exported, image::ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(pixels.as_raw(), &[56, 218, 244, 127]);
    }

    #[test]
    fn file_stamp_detects_a_raw_replaced_at_the_same_path() {
        let path = std::env::temp_dir().join(format!("rf-look-file-stamp-{}.arw", std::process::id()));
        fs::write(&path, b"initial").unwrap();
        let initial = FileStamp::read(&path);
        fs::write(&path, b"replacement").unwrap();
        let replacement = FileStamp::read(&path);
        fs::remove_file(&path).unwrap();
        assert!(initial.is_some() && replacement.is_some());
        assert_ne!(initial, replacement);
        assert!(FileStamp::read(&path).is_none());
    }

    #[test]
    fn loader_reads_dimensions_skips_raw_and_cleanup_clears_it() {
        let mut viewer = ImageViewer::default();
        let loader = viewer.loader().expect("image viewer has a loader");

        let png_path = std::env::temp_dir().join(format!("rf-image-load-{}.png", std::process::id()));
        let png = encode_png(Bgra { width: 32, height: 16, data: vec![0; 32 * 16 * 4] }, false).expect("encode png");
        fs::write(&png_path, &png).expect("write temp png");
        viewer.take_loaded(loader(&probe(png_path.clone())));
        let _ = fs::remove_file(&png_path);
        #[cfg(windows)]
        assert_eq!(viewer.loaded.as_ref().and_then(|l| l.dims), Some((32, 16)));
        #[cfg(not(windows))]
        assert!(viewer.loaded.is_some());

        #[cfg(windows)]
        {
            let svg_path = std::env::temp_dir().join(format!("rf-image-load-{}.svg", std::process::id()));
            fs::write(&svg_path, b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"80\"></svg>").expect("write temp svg");
            viewer.take_loaded(loader(&probe(svg_path.clone())));
            let _ = fs::remove_file(&svg_path);
            assert_eq!(viewer.loaded.as_ref().and_then(|l| l.dims), Some((120, 80)));
        }

        let raw_path = std::env::temp_dir().join(format!("rf-image-load-{}.arw", std::process::id()));
        fs::write(&raw_path, &png).expect("write temp raw");
        viewer.take_loaded(loader(&probe(raw_path.clone())));
        let _ = fs::remove_file(&raw_path);
        assert_eq!(viewer.loaded.as_ref().and_then(|l| l.dims), None);

        viewer.cleanup();
        assert!(viewer.loaded.is_none());
    }

    #[test]
    fn loader_returns_none_for_missing_and_invalid_images() {
        let mut viewer = ImageViewer::default();
        let loader = viewer.loader().expect("image viewer has a loader");

        let missing = std::env::temp_dir().join(format!("rf-image-missing-{}.png", std::process::id()));
        viewer.take_loaded(loader(&probe(missing)));
        assert_eq!(viewer.loaded.as_ref().and_then(|l| l.dims), None);

        let bad = std::env::temp_dir().join(format!("rf-image-bad-{}.png", std::process::id()));
        fs::write(&bad, b"not an image").expect("write temp bad image");
        viewer.take_loaded(loader(&probe(bad.clone())));
        let _ = fs::remove_file(&bad);
        assert_eq!(viewer.loaded.as_ref().and_then(|l| l.dims), None);

        viewer.cleanup();
        assert!(viewer.loaded.is_none());
    }
}
