//! Video ve ses görüntüleyici (rf-player: FilmCraft çözücüleri, WASAPI ses).
//! Video: kareler pencere boyutuna ölçeklenip arka planda BGRA'ya çevrilir; başlık çubuğu ve
//! kontroller içeriğin üstünde durur, fare durunca gizlenir. Tıklama oynat/duraklat, çift tık
//! tam ekran, tekerlek ses düzeyi (0,04). Ses: 500×300 kart (kapak, başlık/sanatçı/albüm,
//! süre, eşzamanlı şarkı sözü). FilmCraft'ın açamadığı dosyalar Media Foundation ile oynatılır.
//! İşlemciye ağır gelen AV1, isteğe bağlı olarak da (RUSTYFILES_RUSTDECODER=1) hepsi kendi motorumuzla (rd_video.rs) oynatılır;
//! açılamayan dosyalar yukarıdaki yollara düşer.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_player::{AudioSink, Player, PlayerState};

use super::rd_video;
use crate::look::viewer::{Prepared, Probe, Viewer};
use crate::look::config::LookSettings;
use crate::t;

/// Kontroller fare durunca bu kadar sonra gizlenir.
const HIDE_AFTER: Duration = Duration::from_millis(1500);
/// Oynatma döngüsünün yoklama aralığı.
const TICK: Duration = Duration::from_millis(8);
/// While the timeline is dragged the player is sent a new position at most this often (every
/// jump makes it decode from a key frame; the bar itself follows the pointer at once).
const SCRUB_EVERY: Duration = Duration::from_millis(80);
/// After a jump the bar stays on its target this long at most, until the player reports it (the
/// Media Foundation and rustdecoder routes report their position with a delay).
const SEEK_HOLD: Duration = Duration::from_millis(800);
/// A video that shows no picture for this long after it was opened starts without one (a very slow disk, a window that is
/// not drawn): silence for longer looks like a video that does not work.
const PICTURE_WAIT: Duration = Duration::from_secs(3);

/// The music view's window (cover, tags, the waveform timeline and the transport row).
const MUSIC_WINDOW: (f32, f32) = (580.0, 356.0);
/// The waveform's bars.
const WAVE_BARS: usize = 150;

/// How loud the track is along its length: `n` values 0..1 (the loudest 1), from short reads spread over the file at a low sample
/// rate. `None` for a file that cannot be read (a stream, no audio). Blocking: off the UI thread.
fn waveform(path: &std::path::Path, n: usize) -> Option<Vec<f32>> {
    const RATE: u32 = 4000;
    let media = rf_player::open(path).ok()?;
    let dur = media.duration();
    if !(dur > 0.5) {
        return None;
    }
    let total = (dur * f64::from(RATE)) as i64;
    let step = (total / n as i64).max(1);
    let take = (step as usize).clamp(64, RATE as usize / 2);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let v = media.audio(i as i64 * step, take, RATE).ok()?;
        // (the loudness of the stretch: its RMS, which follows what is heard better than the peak)
        let rms = if v.is_empty() { 0.0 } else { (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt() };
        out.push(rms);
    }
    let max = out.iter().copied().fold(0.0f32, f32::max);
    if max <= 0.0 {
        return None;
    }
    Some(out.into_iter().map(|x| (x / max).powf(0.8)).collect())
}

/// The timeline being dragged (GPUI's drag: its moves arrive wherever the pointer goes).
struct SeekDrag;

/// Nothing follows the pointer while the timeline is dragged.
struct SeekGhost;

impl Render for SeekGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Default)]
pub struct VideoViewer {
    view: Option<Entity<MediaView>>,
    /// The file opened off the UI thread (a network drive), see `Viewer::loader`.
    opened: Option<Opened>,
}

/// The window a video asks for: its picture (pixel aspect applied) with the title bar above and
/// the controls below, which the video's own window must not cover.
fn video_window(width: u32, height: u32, par: (u32, u32)) -> (f32, f32) {
    let par = if par.1 > 0 { par.0 as f32 / par.1 as f32 } else { 1.0 };
    ((width as f32 * par).max(320.0), (height as f32).max(180.0) + f32::from(crate::theme::TITLEBAR_H) + 48.0)
}

/// The route a file plays by and the window it asks for.
struct Opened(Kind, Prepared);

/// Opens `path`: reads the container's index (on a network drive this is the slow part) and
/// picks the route it plays by.
fn open_media(path: &std::path::Path) -> Opened {
    // a file being downloaded: its local stream, through FilmCraft (the hardware routes read files only)
    if let Some((url, name)) = crate::look::stream::parse(path) {
        let opened = rf_player::open_stream(&url, &name);
        let (kind, prepared) = match opened {
            Ok(media) => match media.info().video.clone() {
                Some(v) => {
                    let par = if v.par.1 > 0 { v.par.0 as f32 / v.par.1 as f32 } else { 1.0 };
                    let mut p = Prepared::new(((v.width as f32 * par).max(160.0), (v.height as f32).max(90.0)), name);
                    p.overlay_titlebar = true;
                    p.drag_by_body = false;
                    (Kind::Video(media), p)
                }
                None => {
                    let mut p = Prepared::new(MUSIC_WINDOW, name);
                    p.resizable = false;
                    (Kind::Audio(media), p)
                }
            },
            Err(e) => (Kind::Failed(format!("{e:#}")), Prepared::new((520.0, 220.0), name)),
        };
        return Opened(kind, prepared);
    }
    let name = super::file_name(path);
    // (stopped when the window lets the file go, see `LoadAbort`)
    let opened = rf_player::open_abortable(path, crate::look::window::load_abort(path));
    let (kind, prepared) = match opened {
        Ok(media) => match media.info().video.clone() {
            // FilmCraft decodes on the CPU: 4K, or anything past 1080p60, doesn't keep up (4K60
            // HEVC 10-bit: 42 frames/s on a 9800X3D with nothing else running). Windows'
            // decoder uses the graphics card's video engine instead.
            Some(v) if too_heavy(v.width, v.height, v.frame_rate.as_f64()) && rf_win::preview_host::is_playable(path) && rf_win::preview_host::mf_decodes(&v.codec) => {
                log::info!("look: {}x{} {} at {:.2} fps is past software decoding, Media Foundation (hardware)", v.width, v.height, v.codec, v.frame_rate.as_f64());
                // the window as for any video: the picture's own size, up to 80 % of the screen
                // (a fixed 960 × 540 was a quarter of a 4K laptop's screen)
                // and its shape, for the rectangle Windows draws in (it was always 16:9: a vertical
                // video was drawn a third as wide inside a 16:9 box in the middle of a tall window)
                let par = if v.par.1 > 0 { v.par.0 as f32 / v.par.1 as f32 } else { 1.0 };
                let dims = ((v.width as f32 * par).max(1.0), (v.height as f32).max(1.0));
                (Kind::Mf(Some(dims)), Prepared::new(video_window(v.width, v.height, v.par), name))
            }
            Some(v) => {
                let par = if v.par.1 > 0 { v.par.0 as f32 / v.par.1 as f32 } else { 1.0 };
                let size = ((v.width as f32 * par).max(160.0), (v.height as f32).max(90.0));
                let mut p = Prepared::new(size, name);
                p.overlay_titlebar = true;
                p.drag_by_body = false;
                (Kind::Video(media), p)
            }
            None => {
                let mut p = Prepared::new(MUSIC_WINDOW, name);
                p.resizable = false;
                (Kind::Audio(media), p)
            }
        },
        Err(e) if rf_win::preview_host::is_playable(path) => {
            log::info!("look: rf-player cannot open {}, Media Foundation: {e:#}", path.display());
            // the picture's size and rotation from rustdecoder's container parser, which reads what FilmCraft's does not (a
            // Sony camera's MP4 whose 'fl32' audio entry is longer than its table): without them the window and the video's
            // rectangle were 16:9, and a vertical 4K clip was drawn a third as wide with black around it
            match rd_video::probe(path) {
                Some(p) => (Kind::Mf(Some((p.width as f32, p.height as f32))), Prepared::new(video_window(p.width, p.height, (1, 1)), name)),
                None => (Kind::Mf(None), Prepared::new((960.0, 540.0), name)),
            }
        }
        Err(e) => (Kind::Failed(format!("{e:#}")), Prepared::new((520.0, 220.0), name)),
    };
    // rustdecoder, which decodes on the graphics card: for AV1 the CPU may not keep up with, which Windows' player cannot take over
    // (`mf_decodes`), for 1080p on a small processor, and opt-in for the rest. What it cannot open falls back to `kind` (decided when its decoder opens, see
    // MediaView::rd_opened)
    let on_card = cfg!(windows) && matches!(&kind, Kind::Video(media) if media.info().video.as_ref().is_some_and(|v| {
        let fps = v.frame_rate.as_f64();
        av1_is_heavy(&v.codec, v.width, v.height, fps) || heavy_for_a_small_cpu(std::thread::available_parallelism().map_or(usize::MAX, |n| n.get()), &v.codec, v.width, v.height, fps)
    }));
    match kind {
        Kind::Video(_) | Kind::Mf(_) if on_card || rd_video::enabled() => match rd_video::probe(path) {
            Some(p) => {
                log::info!("look: rustdecoder route for {}: {} {}x{}", path.display(), p.codec, p.width, p.height);
                let size = video_window(p.width, p.height, (1, 1));
                Opened(Kind::Rd(Box::new(kind), p), Prepared::new(size, super::file_name(path)))
            }
            None => {
                log::info!("look: rustdecoder does not take {}, current route", path.display());
                Opened(kind, prepared)
            }
        },
        kind => Opened(kind, prepared),
    }
}

impl Viewer for VideoViewer {
    fn name(&self) -> &'static str {
        "video"
    }
    fn priority(&self) -> i32 {
        -3
    }
    fn can_handle(&self, f: &Probe) -> bool {
        // `.ts` çoğunlukla TypeScript: yalnız MPEG-TS paket eşitlemesi varsa video
        if f.ext == "ts" && !is_transport_stream(&f.head) {
            return false;
        }
        // Windows calls every `.mod` a video, as old camcorders wrote MPEG-2 under that name: Go's `go.mod` is text (#8351)
        if f.ext == "mod" && !f.head.starts_with(&[0, 0, 1]) {
            return false;
        }
        f.is_file() && (rf_player::can_open(&f.path) || rf_win::preview_host::is_playable(&f.path))
    }
    fn loader(&self) -> Option<fn(&Probe) -> crate::look::viewer::Loaded> {
        Some(|f| Box::new(open_media(&f.path)))
    }
    fn take_loaded(&mut self, loaded: crate::look::viewer::Loaded) {
        self.opened = loaded.downcast::<Opened>().ok().map(|o| *o);
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        // yalnız dizin okunur (hızlı); ilk karenin çözülebildiği arka planda denenir (MediaView::new)
        let Opened(kind, prepared) = self.opened.take().unwrap_or_else(|| open_media(&f.path));
        let path = f.path.clone();
        self.view = Some(cx.new(|cx| MediaView::new(path, kind, cx)));
        prepared
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn menu_reaches(&mut self, bottom: Pixels, cx: &mut App) {
        if let Some(v) = &self.view {
            v.update(cx, |v, _| v.menu_bottom = bottom);
        }
    }
    fn keys(&self, cx: &App) -> Vec<&'static str> {
        // (the letters of video editors and web players; the arrows stay the list's)
        if self.view.as_ref().is_some_and(|v| v.read(cx).failed.is_none()) { vec!["k", "p", "j", "l"] } else { Vec::new() }
    }
    fn on_key(&mut self, key: &str, mods: &Modifiers, _window: &mut Window, cx: &mut App) -> bool {
        if mods.modified() {
            return false;
        }
        let Some(view) = &self.view else { return false };
        view.update(cx, |v, cx| {
            match key {
                "k" | "p" => v.toggle_play(cx),
                "j" => v.jump_by(-10.0, cx),
                "l" => v.jump_by(10.0, cx),
                _ => return false,
            }
            // the controls come up, as with the pointer: they say what the key did
            v.show_controls(cx);
            true
        })
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

/// The rectangle of the video's own window while a menu reaches down to `menu` (all in screen pixels): it starts below the menu,
/// which it would cover otherwise. The picture gets smaller for that long and plays on.
fn below_menu(mut rect: [i32; 4], menu: i32) -> [i32; 4] {
    rect[1] = rect[1].max(menu).min(rect[3] - 1);
    rect
}

#[cfg(test)]
mod menu_tests {
    use super::below_menu;

    #[test]
    fn the_videos_own_window_makes_room_for_the_menu() {
        let rect = [100, 40, 500, 300];
        assert_eq!(below_menu(rect, 150), [100, 150, 500, 300]);
        assert_eq!(below_menu(rect, 30), rect, "the menu ends above the picture");
        assert_eq!(below_menu(rect, 400), [100, 299, 500, 300], "a window lower than its menu");
    }
}

/// Pixels per second past which the CPU decoder can't be trusted to play in real time
/// (1080p at 60 fps; 4K at any rate is past it).
const SOFTWARE_PIXEL_RATE: f64 = 1920.0 * 1080.0 * 60.0 * 1.05;

fn too_heavy(width: u32, height: u32, fps: f64) -> bool {
    let fps = if fps > 0.0 { fps } else { 30.0 };
    width as f64 * height as f64 * fps > SOFTWARE_PIXEL_RATE
}

/// AV1 costs the CPU about six times what H.264 does (1080p60 measured on a 9800X3D: 121 frames a second against 717), so what
/// plays there with room to spare stutters on an ordinary processor (a downloaded 1080p60 video, Discord 2026-12-27).
fn av1_is_heavy(codec: &str, width: u32, height: u32, fps: f64) -> bool {
    codec.contains("AV1") && too_heavy(width, height, if fps > 0.0 { fps } else { 30.0 } * 6.0)
}

/// The most threads a processor has that counts as a small one here.
const SMALL_CPU_THREADS: usize = 4;

/// What a small processor is not trusted to play: anything past 720p30. A 1080p H.264 video lagged on a laptop's i3-4030U (two cores,
/// four threads) that plays it well on its graphics chip (Discord, 2026-12-31).
fn heavy_for_a_small_cpu(threads: usize, codec: &str, width: u32, height: u32, fps: f64) -> bool {
    let fps = if fps > 0.0 { fps } else { 30.0 };
    let codec = codec.to_ascii_lowercase();
    threads <= SMALL_CPU_THREADS && ["264", "avc", "265", "hevc"].iter().any(|c| codec.contains(c)) && width as f64 * height as f64 * fps > 1280.0 * 720.0 * 30.0 * 1.05
}

#[cfg(test)]
mod heavy_tests {
    #[test]
    fn a_small_processor_leaves_1080p_to_the_graphics_card() {
        assert!(super::heavy_for_a_small_cpu(4, "H.264 (High)", 1920, 1080, 24.0));
        assert!(super::heavy_for_a_small_cpu(2, "HEVC (Main)", 1920, 1080, 0.0));
        assert!(!super::heavy_for_a_small_cpu(4, "H.264 (High)", 1280, 720, 30.0));
        assert!(!super::heavy_for_a_small_cpu(8, "H.264 (High)", 1920, 1080, 60.0));
        assert!(!super::heavy_for_a_small_cpu(4, "MPEG-4", 1920, 1080, 30.0));
    }

    #[test]
    fn av1_goes_to_the_graphics_card_much_earlier() {
        assert!(super::av1_is_heavy("AV1 (Main Profile)", 1920, 1080, 60.0));
        assert!(super::av1_is_heavy("AV1", 1920, 1080, 24.0));
        assert!(super::av1_is_heavy("AV1", 1280, 720, 0.0));
        assert!(!super::av1_is_heavy("AV1", 640, 360, 30.0));
        assert!(!super::av1_is_heavy("H.264 (High)", 1920, 1080, 60.0));
    }

    #[test]
    fn past_1080p60_goes_to_hardware() {
        assert!(!super::too_heavy(1920, 1080, 60000.0 / 1001.0));
        assert!(!super::too_heavy(1920, 1080, 60.0));
        assert!(super::too_heavy(3840, 2160, 24.0));
        assert!(super::too_heavy(2160, 3840, 60000.0 / 1001.0));
        assert!(super::too_heavy(2560, 1440, 60.0));
        assert!(!super::too_heavy(1280, 720, 0.0));
    }
}

/// Whether Media Foundation is worth trying for a video FilmCraft could not decode. Windows has no
/// decoder for 4:4:4 H.264 (High 4:4:4 Predictive, what graphics and grading programs export): its
/// own decoder takes 4:2:0 only and DXVA has no 4:4:4 H.264 profile. Handed over, such a file
/// showed a black window until `poll_mf` gave up waiting for it to open.
///
/// `codec` and `pixel_format` as FilmCraft names them ("H.264 (High 4:4:4)", "YUV 4:4:4 8-bit").
fn windows_may_decode(codec: &str, pixel_format: &str) -> bool {
    !(codec.starts_with("H.264") && pixel_format.contains("4:4:4"))
}

#[cfg(test)]
mod windows_decode_tests {
    #[test]
    fn h264_444_is_not_handed_to_windows() {
        assert!(!super::windows_may_decode("H.264 (High 4:4:4)", "YUV 4:4:4 8-bit"));
        assert!(super::windows_may_decode("H.264 (High)", "YUV 4:2:0 8-bit"));
        assert!(super::windows_may_decode("H.264 (High 4:2:2)", "YUV 4:2:2 10-bit"));
        assert!(super::windows_may_decode("HEVC", "YUV 4:4:4 8-bit"));
        assert!(super::windows_may_decode("unknown", ""));
    }
}

/// MPEG-TS: 188 baytlık (ya da 4 bayt zaman damgalı 192 baytlık) paketlerin başında 0x47.
pub(crate) fn is_transport_stream(head: &[u8]) -> bool {
    let synced = |start: usize, step: usize| (0..3).all(|k| head.get(start + k * step) == Some(&0x47));
    synced(0, 188) || synced(4, 192)
}

enum Kind {
    Video(rf_player::Media),
    Audio(rf_player::Media),
    /// Windows plays it; the picture's size (pixel aspect applied) when the container told it.
    Mf(Option<(f32, f32)>),
    /// rustdecoder first; the boxed kind is the fallback.
    Rd(Box<Kind>, rd_video::Probe),
    Failed(String),
}

fn sink() -> Box<dyn AudioSink> {
    if std::env::var_os("RUSTYFILES_MUTE").is_some() {
        return Box::new(rf_player::NullSink::new(48000, 2));
    }
    rf_player::wasapi_sink().unwrap_or_else(|e| {
        log::warn!("look audio: {e:#}");
        Box::new(rf_player::NullSink::new(48000, 2))
    })
}

/// Whether a video just opened starts to play now: with its first picture on the screen, so that the sound is never ahead of it.
/// `first` is the time of the first picture the decoder has ready: one that comes later than the video's start (`pos`) is not waited for.
fn may_start(picture: bool, first: Option<f64>, pos: f64, frame: f64, waited: Duration) -> bool {
    picture || first.is_some_and(|t| t > pos + frame) || waited >= PICTURE_WAIT
}

#[cfg(test)]
mod start_tests {
    use super::{Duration, PICTURE_WAIT, may_start};

    #[test]
    fn the_sound_waits_for_the_first_picture() {
        let (f, soon) = (0.04, Duration::from_millis(400));
        assert!(!may_start(false, None, 0.0, f, soon), "nothing decoded yet");
        assert!(!may_start(false, Some(0.0), 0.0, f, soon), "decoded, not on the screen yet");
        assert!(may_start(true, Some(0.04), 0.0, f, soon));
        assert!(may_start(false, Some(2.0), 0.0, f, soon), "the picture begins two seconds into the file");
        assert!(!may_start(false, Some(30.0), 30.0, f, soon), "jumped before it started: the picture of that place");
        assert!(may_start(false, None, 0.0, f, PICTURE_WAIT), "it never comes");
    }
}

/// Where the next jump starts: at the last one's target while the player has not told of it yet (`pos` is up to 250 ms old, and two
/// quick presses went forward by one).
fn jump_from(last: Option<(f64, Duration)>, pos: f64) -> f64 {
    last.filter(|(_, ago)| *ago < SEEK_HOLD).map_or(pos, |(target, _)| target)
}

#[cfg(test)]
mod jump_tests {
    use super::{Duration, jump_from};

    #[test]
    fn quick_jumps_add_up() {
        assert_eq!(jump_from(Some((14.0, Duration::from_millis(100))), 4.0), 14.0, "the player still says 4 s");
        assert_eq!(jump_from(Some((14.0, Duration::from_secs(3))), 17.0), 17.0, "long ago: from where it is now");
        assert_eq!(jump_from(None, 4.0), 4.0);
    }
}

fn clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

fn bgra_image(w: u32, h: u32, data: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(w, h, data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub struct MediaView {
    path: PathBuf,
    video: bool,
    mf: bool,
    failed: Option<String>,
    player: Option<Player>,
    state: PlayerState,
    image: Option<Arc<RenderImage>>,
    /// Bir önceki kare: GPU dokusu bir kare sonra bırakılır (o an çizimde olabilir).
    previous: Option<Arc<RenderImage>>,
    shown_pts: f64,
    converting: bool,
    /// Kare çevrilecek boyut (aygıt pikseli).
    target: (u32, u32),
    volume: f32,
    muted: bool,
    looping: bool,
    controls: bool,
    hovered_controls: bool,
    /// The pointer is on the timeline (its handle shows).
    over_bar: bool,
    bar: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where this view is in the window (below the title bar when that is not an overlay): the
    /// video's own window goes inside it, never over the title bar.
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// How far down the window its open "More" menu reaches, 0 when it is closed ([`Viewer::menu_reaches`]).
    menu_bottom: Pixels,
    meta: Vec<(&'static str, String)>,
    cover: Option<Arc<RenderImage>>,
    /// The track's loudness along its length (0..1, [`WAVE_BARS`] of them): the music view's timeline. Empty until read (or for a
    /// stream).
    wave: Arc<Vec<f32>>,
    lyrics: Vec<(f64, String)>,
    opened_at: Instant,
    /// Opened to play, but its first picture is not on the screen yet: when the wait began ([`may_start`]).
    starting: Option<Instant>,
    first_frame_logged: bool,
    mf_rect: Option<[i32; 4]>,
    mf_owner: isize,
    /// Görüntü boyutu (piksel en-boyu uygulanmış).
    dims: (f32, f32),
    mf_state: Option<rf_win::preview_host::MediaState>,
    /// rustdecoder route chosen (its window may still be opening).
    rd_mode: bool,
    rd: Option<rd_video::RdVideo>,
    /// What to play when rustdecoder cannot open the file.
    rd_fallback: Option<Kind>,
    rd_opening: bool,
    rd_rect: Option<[i32; 4]>,
    rd_state: Option<rd_video::WindowState>,
    /// The video's own window reported a double click: the next render toggles fullscreen (it
    /// has the window).
    want_fullscreen: bool,
    /// The timeline is being dragged: the fraction under the pointer, which the bar shows
    /// instead of the player's position.
    scrub: Option<f64>,
    /// The fraction last sent to the player during the drag, and when.
    scrub_sent: Option<(f64, Instant)>,
    /// Playback was paused for the drag and goes on when it ends.
    scrub_resume: bool,
    /// The last jump's target and time: the bar stays there until the player reports it.
    seek_hold: Option<(f64, Instant)>,
    /// How long Media Foundation gets to open the file before it counts as unsupported.
    mf_wait: Duration,
    _hide: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

impl MediaView {
    fn new(path: PathBuf, kind: Kind, cx: &mut Context<Self>) -> Self {
        let s = cx.global::<LookSettings>();
        let (volume, looping, muted) = (s.look_volume.clamp(0.0, 1.0), s.look_loop, s.look_muted);
        let mut v = Self {
            path: path.clone(),
            video: false,
            mf: false,
            failed: None,
            player: None,
            state: PlayerState::default(),
            image: None,
            previous: None,
            shown_pts: f64::NAN,
            converting: false,
            target: (0, 0),
            volume,
            muted,
            looping,
            controls: true,
            hovered_controls: false,
            over_bar: false,
            bar: Default::default(),
            area: Default::default(),
            meta: Vec::new(),
            cover: None,
            wave: Arc::new(Vec::new()),
            lyrics: Vec::new(),
            opened_at: Instant::now(),
            starting: None,
            first_frame_logged: false,
            mf_rect: None,
            mf_owner: 0,
            dims: (16.0, 9.0),
            mf_state: None,
            rd_mode: false,
            rd: None,
            rd_fallback: None,
            rd_opening: false,
            rd_rect: None,
            menu_bottom: px(0.),
            rd_state: None,
            want_fullscreen: false,
            scrub: None,
            scrub_sent: None,
            scrub_resume: false,
            seek_hold: None,
            // a network drive needs longer than a local disk to hand over the file's header
            mf_wait: if rf_win::drives::slow_to_read(&path) { Duration::from_secs(20) } else { Duration::from_secs(2) },
            _hide: None,
            _tasks: Vec::new(),
        };
        v.start_kind(kind, cx);
        if !v.video && v.failed.is_none() {
            v.load_audio_info(cx);
        }
        // pencere kapanınca: ses durur, GPU dokuları bırakılır
        cx.on_release(|v: &mut Self, cx| {
            v.player = None;
            v.rd = None;
            if v.mf {
                rf_win::preview_host::detach_for_hide();
                rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
            }
            for img in [v.image.take(), v.previous.take(), v.cover.take()].into_iter().flatten() {
                cx.drop_image(img, None);
            }
        })
        .detach();
        v.arm_hide(cx);
        v
    }

    /// Starts what `kind` says: the rf-player route, Media Foundation, the audio card, or waits
    /// for rustdecoder's window (opened by the first `render`, which knows where it goes).
    fn start_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        match kind {
            Kind::Video(media) | Kind::Audio(media) => {
                self.video = media.info().has_video();
                if let Some(i) = media.info().video.as_ref() {
                    let par = if i.par.1 > 0 { i.par.0 as f32 / i.par.1 as f32 } else { 1.0 };
                    self.dims = ((i.width as f32 * par).max(1.0), (i.height as f32).max(1.0));
                }
                if self.video {
                    self.probe_first_frame(media.clone(), cx);
                }
                let (volume, looping) = (self.volume, self.looping);
                let mut p = Player::new(media, sink());
                p.set_volume(volume);
                p.set_mute(self.muted);
                p.set_loop(looping);
                // (a video plays from its first picture on, see `tick`: the window is not even there yet, and the sound
                // was ahead of the picture by all that takes)
                if self.video {
                    self.starting = Some(Instant::now());
                } else {
                    p.play();
                }
                self.player = Some(p);
                self.tick(cx);
            }
            Kind::Mf(dims) => {
                if let Some(dims) = dims {
                    self.dims = dims;
                }
                self.video = true;
                self.start_mf(cx);
            }
            Kind::Rd(fallback, probe) => {
                self.rd_mode = true;
                self.video = true;
                self.controls = true;
                self.dims = (probe.width.max(1) as f32, probe.height.max(1) as f32);
                self.rd_fallback = Some(*fallback);
            }
            Kind::Failed(e) => self.failed = Some(e),
        }
    }

    /// Opens rustdecoder's popup over `rect` on a background thread.
    fn rd_open(&mut self, owner: isize, rect: [i32; 4], cx: &mut Context<Self>) {
        self.rd_opening = true;
        let path = self.path.clone();
        let s = rd_video::Settings { volume: self.volume, muted: self.muted, looping: self.looping };
        let job = cx.background_spawn(async move { rd_video::RdVideo::open(&path, owner, rect, &s) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let r = job.await;
            // the viewer may be gone by now: the window then goes down with `r`
            let _ = this.update(cx, |v, cx| {
                #[cfg(windows)]
                if let Ok(rd) = &r {
                    rd.stay_above(owner);
                }
                v.rd_opened(r, cx);
            });
        }));
    }

    fn rd_opened(&mut self, r: Result<rd_video::RdVideo, String>, cx: &mut Context<Self>) {
        self.rd_opening = false;
        match r {
            Ok(rd) => {
                log::info!("look: rustdecoder opened {}", self.path.display());
                if let Some(rect) = self.rd_rect {
                    rd.reposition(rect);
                }
                self.rd = Some(rd);
                self.poll_rd(cx);
            }
            Err(e) => {
                log::info!("look: rustdecoder cannot play {}: {e}; falling back", self.path.display());
                self.rd_mode = false;
                self.rd_rect = None;
                if let Some(kind) = self.rd_fallback.take() {
                    self.opened_at = Instant::now();
                    self.start_kind(kind, cx);
                }
            }
        }
        cx.notify();
    }

    /// Takes the window's state and events (clicks, the wheel) into the controls.
    fn poll_rd(&mut self, cx: &mut Context<Self>) {
        self._tasks.push(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(80)).await;
            let alive = this.update(cx, |v, cx| {
                let Some(rd) = v.rd.as_ref() else { return false };
                let st = rd.state();
                let events = rd.take_events();
                let coarse = |s: &rd_video::WindowState| ((s.position * 10.0) as i64, s.playing, s.ended, (s.duration * 10.0) as i64);
                if v.rd_state.as_ref().is_none_or(|o| coarse(o) != coarse(&st)) {
                    cx.notify();
                }
                // the size on show (pixel aspect ratio and rotation applied) replaces what the
                // container index said, so the popup's rectangle has the picture's shape
                if st.video_size.0 > 0 && st.video_size.1 > 0 {
                    let shown = (st.video_size.0 as f32, st.video_size.1 as f32);
                    if shown != v.dims {
                        v.dims = shown;
                        cx.notify();
                    }
                }
                v.rd_state = Some(st);
                for e in events {
                    // (a press on the picture, which is in the video's own window)
                    if matches!(e, rd_video::WindowEvent::Click | rd_video::WindowEvent::DoubleClick) {
                        crate::look::app::pointer_used();
                    }
                    match e {
                        // the popup swallows the pointer, so what the viewer's own root does for the
                        // other routes (click plays, double click is fullscreen, the wheel is the
                        // volume, moving shows the controls) is done here from the popup's events
                        rd_video::WindowEvent::Click => v.toggle_play(cx),
                        // the second half of a double click: its first click's toggle is taken back
                        rd_video::WindowEvent::DoubleClick => {
                            v.toggle_play(cx);
                            v.want_fullscreen = true;
                            cx.notify();
                        }
                        rd_video::WindowEvent::Wheel(d) => {
                            v.set_volume(v.volume + 0.04 * d as f32 / 120.0, cx);
                            v.show_controls(cx);
                        }
                        rd_video::WindowEvent::MouseMove => v.show_controls(cx),
                        rd_video::WindowEvent::Leave => v.arm_hide(cx),
                        rd_video::WindowEvent::Closed => {}
                    }
                }
                true
            });
            if !alive.unwrap_or(false) {
                break;
            }
        }));
    }

    /// FilmCraft bazı biçimleri (ör. 4:2:2 HEVC) açar ama karesini çözemez: ilk kare arka planda
    /// denenir, olmazsa Media Foundation'a (o da yoksa açıklamaya) geçilir.
    fn probe_first_frame(&mut self, media: rf_player::Media, cx: &mut Context<Self>) {
        let windows_may = media.info().video.as_ref().is_none_or(|i| windows_may_decode(&i.codec, &i.pixel_format));
        let probe = cx.background_spawn(async move { media.frame_at(0.0).err().map(|e| format!("{e:#}")) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let Some(err) = probe.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.player = None;
                v.starting = None;
                if !windows_may {
                    log::info!("look: neither FilmCraft nor Windows decodes {}: {err}", v.path.display());
                    v.failed = Some(t!("Bu biçim desteklenmiyor (ne FilmCraft ne de Windows çözebildi)").to_string());
                } else if rf_win::preview_host::is_playable(&v.path) {
                    log::info!("look: rf-player cannot decode {}, Media Foundation: {err}", v.path.display());
                    v.opened_at = Instant::now();
                    v.start_mf(cx);
                } else {
                    v.failed = Some(err);
                }
                cx.notify();
            });
        }));
    }

    fn load_audio_info(&mut self, cx: &mut Context<Self>) {
        let p = self.path.clone();
        let work = cx.background_spawn(async move {
            let meta = rf_win::props::media_props(&p);
            let lyrics = crate::look::lyrics::sidecar(&p).unwrap_or_default();
            (meta, lyrics)
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (meta, lyrics) = work.await;
            if std::env::var_os("RUSTYFILES_LOOK_TRACE").is_some() {
                eprintln!("look: ses bilgisi {meta:?}, {} söz satırı", lyrics.len());
            }
            let _ = this.update(cx, |v, cx| {
                v.meta = meta;
                v.lyrics = lyrics;
                cx.notify();
            });
        }));
        // the cover: the file's own picture only (a song without one gets the view's own art, never its type's icon); and the
        // waveform the timeline is drawn as
        let p = self.path.clone();
        let art = cx.background_spawn(async move {
            let cover = rf_win::thumbs::picture_only(&p, 400);
            let wave = waveform(&p, WAVE_BARS);
            (cover, wave)
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (cover, wave) = art.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(c) = cover.as_ref().and_then(crate::image_cache::to_render_image) {
                    v.cover = Some(c);
                }
                if let Some(w) = wave {
                    v.wave = Arc::new(w);
                }
                cx.notify();
            });
        }));
    }

    /// Oynatma döngüsü: yeni kare varsa arka planda çevrilir; durum güncellenir.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self._tasks.push(cx.spawn(async move |this, cx| {
            // paused or ended: a slower look (a click or a seek still shows within a few frames)
            let mut wait = TICK;
            loop {
                cx.background_executor().timer(wait).await;
                let job = this.update(cx, |v, cx| {
                    let (picture, laid_out) = (v.image.is_some(), v.target.0 != 0);
                    let p = v.player.as_mut()?;
                    if let Some(since) = v.starting
                        && may_start(picture, p.next_frame_at().filter(|_| laid_out), p.state().position, p.frame_duration(), since.elapsed())
                    {
                        v.starting = None;
                        p.play();
                    }
                    let st = p.state();
                    wait = if st.playing || v.starting.is_some() { TICK } else { std::time::Duration::from_millis(33) };
                    let coarse = |s: &PlayerState| ((s.position * 10.0) as i64, s.playing, s.ended, (s.duration * 10.0) as i64);
                    if coarse(&st) != coarse(&v.state) {
                        cx.notify();
                    }
                    v.state = st;
                    if !v.video || v.converting || v.target.0 == 0 {
                        return None;
                    }
                    let f = p.current_frame()?;
                    if f.pts == v.shown_pts {
                        return None;
                    }
                    v.converting = true;
                    Some((f, v.target))
                });
                let Ok(job) = job else { break };
                let Some((frame, (w, h))) = job else { continue };
                let pts = frame.pts;
                let data = cx.background_spawn(async move { rf_player::to_bgra(&frame, w, h) }).await;
                let img = bgra_image(w, h, data);
                if this
                    .update(cx, |v, cx| {
                        v.converting = false;
                        v.shown_pts = pts;
                        if let Some(old) = v.previous.take() {
                            cx.drop_image(old, None);
                        }
                        v.previous = std::mem::replace(&mut v.image, img);
                        if !v.first_frame_logged {
                            v.first_frame_logged = true;
                            crate::look::trace::mark("ilk video karesi");
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// The Media Foundation route: Windows draws the video in a window of its own over ours.
    /// Clicks on the picture land there, so that window tells us what they did.
    fn start_mf(&mut self, cx: &mut Context<Self>) {
        self.mf = true;
        self.controls = true;
        // the volume and mute the window was opened with (the heavy clips of a game recorder take this route and had
        // no volume control at all)
        self.push_mf_sound();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        rf_win::preview_host::set_media_events(move |e| {
            let _ = tx.unbounded_send(e);
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            use rf_win::preview_host::MediaEvent;
            while let Some(e) = rx.next().await {
                // (a press on the picture, which is in the video's own window)
                if matches!(e, MediaEvent::Playing(_) | MediaEvent::DoubleClick) {
                    crate::look::app::pointer_used();
                }
                let alive = this.update(cx, |v, cx| {
                    match e {
                        // the button follows at once (the state is otherwise polled)
                        MediaEvent::Playing(playing) => {
                            if let Some(s) = &mut v.mf_state {
                                s.playing = playing;
                            }
                        }
                        MediaEvent::DoubleClick => v.want_fullscreen = true,
                        // (not of the file shown before this one)
                        MediaEvent::Failed(path) if path == v.path => v.mf_failed(),
                        MediaEvent::Failed(_) => {}
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        self.poll_mf(cx);
    }

    fn poll_mf(&mut self, cx: &mut Context<Self>) {
        self._tasks.push(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let (tx, rx) = futures::channel::oneshot::channel();
            rf_win::sta::run_preview(move |_| {
                let _ = tx.send(rf_win::preview_host::media_state());
            });
            let st = rx.await.ok().flatten();
            let gone = this.update(cx, |v, cx| {
                v.mf_state = st;
                // Media Foundation de açamadıysa (süre gelmedi): oynatıcı kapanır, açıklama gösterilir
                if v.failed.is_none() && v.opened_at.elapsed() > v.mf_wait && st.is_none_or(|s| s.duration <= 0.0) {
                    v.mf_failed();
                }
                cx.notify();
                v.failed.is_some()
            });
            if gone.unwrap_or(true) {
                break;
            }
        }));
    }

    /// Windows does not play the file either: its player goes and the window says so.
    fn mf_failed(&mut self) {
        if self.failed.is_some() {
            return;
        }
        self.failed = Some(t!("Bu biçim desteklenmiyor (ne FilmCraft ne de Windows çözebildi)").to_string());
        self.mf = false;
        self.video = false;
        rf_win::preview_host::detach_for_hide();
        rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
    }

    fn arm_hide(&mut self, cx: &mut Context<Self>) {
        self._hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HIDE_AFTER).await;
            let _ = this.update(cx, |v, cx| {
                // (hover is not reported while the timeline is dragged: the drag keeps them up)
                if !v.hovered_controls && v.scrub.is_none() && v.video && !v.mf {
                    v.controls = false;
                    cx.notify();
                }
            });
        }));
    }

    fn show_controls(&mut self, cx: &mut Context<Self>) {
        if !self.controls {
            self.controls = true;
            cx.notify();
        }
        self.arm_hide(cx);
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.rd_mode {
            if let Some(rd) = &self.rd {
                rd.toggle();
            }
            return;
        }
        if self.mf {
            // decided by the player's own thread from its real state (our copy is polled, up to
            // 250 ms old: a second press decided from it repeated the first command); the button
            // follows its event (see `start_mf`)
            rf_win::sta::run_preview(|_| {
                rf_win::preview_host::media_toggle();
            });
            return;
        }
        if let Some(p) = &mut self.player {
            if self.starting.take().is_some() {
                // (pressed before the first picture: it stays paused on it)
            } else if p.state().playing {
                p.pause();
            } else {
                p.play();
            }
        }
        cx.notify();
    }

    /// The timeline is pressed or dragged to `f` (0..1): the bar goes there at once, the player
    /// follows (at most every `SCRUB_EVERY`, and once more when the drag ends).
    fn scrub_to(&mut self, f: f64, cx: &mut Context<Self>) {
        let f = f.clamp(0.0, 1.0);
        if self.scrub.is_none() {
            self.scrub_sent = None;
            self.scrub_resume = false;
            // our own player would play a scrap of sound after every jump: it waits for the
            // drag to end (its picture follows a jump while paused too)
            let starting = self.starting.take().is_some();
            if let Some(p) = self.player.as_mut().filter(|p| starting || p.state().playing) {
                p.pause();
                self.scrub_resume = true;
            }
        }
        self.scrub = Some(f);
        if self.scrub_sent.is_none_or(|(_, at)| at.elapsed() >= SCRUB_EVERY) {
            self.scrub_sent = Some((f, Instant::now()));
            self.seek_fraction(f);
        }
        self.show_controls(cx);
        cx.notify();
    }

    /// The button is up: the player goes to where the drag ended and plays on if it was playing.
    fn end_scrub(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(f) = self.scrub.take() else { return };
        // (hover is not reported during the drag, only after the next picture: the handle would go out for it)
        self.over_bar = self.bar.get().is_some_and(|b| b.contains(&pointer));
        if self.scrub_sent.take().is_none_or(|(sent, _)| sent != f) {
            self.seek_fraction(f);
        }
        if std::mem::take(&mut self.scrub_resume) {
            if let Some(p) = &mut self.player {
                p.play();
            }
        }
        self.arm_hide(cx);
        cx.notify();
    }

    fn seek_fraction(&mut self, f: f64) {
        let f = f.clamp(0.0, 1.0);
        self.seek_hold = Some((f, Instant::now()));
        if self.rd_mode {
            if let Some(rd) = &self.rd {
                rd.seek_fraction(f);
            }
        } else if self.mf {
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_seek(f));
        } else if let Some(p) = &mut self.player {
            let d = p.state().duration;
            p.seek(f * d);
        }
    }

    /// Gives the volume and mute to the video Windows plays (the Media Foundation route has no sink of ours to set them on).
    fn push_mf_sound(&self) {
        if self.mf {
            let (v, m) = (self.volume, self.muted);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_set_sound(v, m));
        }
    }

    fn set_volume(&mut self, v: f32, cx: &mut Context<Self>) {
        self.volume = v.clamp(0.0, 1.0);
        if let Some(p) = &mut self.player {
            p.set_volume(self.volume);
        }
        if let Some(rd) = &self.rd {
            rd.set_volume(self.volume);
        }
        self.push_mf_sound();
        crate::look::config::set_volume(cx, self.volume);
        cx.notify();
    }

    fn render_controls(&self, light_text: bool, cx: &mut Context<Self>) -> AnyElement {
        let (playing, pos, dur) = if self.rd_mode {
            self.rd_state.as_ref().map_or((false, 0.0, 0.0), |s| (s.playing, s.position, s.duration))
        } else if self.mf {
            self.mf_state.map_or((false, 0.0, 0.0), |s| (s.playing, s.position, s.duration))
        } else {
            (self.state.playing, self.state.position, self.state.duration)
        };
        let reported = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
        // the pointer's place while dragging; after a jump its target, until the player is there
        let held = self.seek_hold.filter(|(f, at)| at.elapsed() < SEEK_HOLD && (reported - f).abs() > 0.01).map(|(f, _)| f);
        let shown = self.scrub.or(held).unwrap_or(reported);
        let pos = if self.scrub.is_some() || held.is_some() { shown * dur } else { pos };
        let frac = shown as f32;
        let scrubbing = self.scrub.is_some();
        // (paused only for the drag, or until the first picture: the button keeps saying what happens next)
        let playing = playing || self.scrub_resume || self.starting.is_some();
        let fg: Hsla = if light_text { white().into() } else { rgb(0x1a1a1a).into() };
        let track: Hsla = if light_text { hsla(0., 0., 1., 0.3) } else { hsla(0., 0., 0., 0.2) };
        let accent = cx.global::<rf_ui::Theme>().accent;
        let bar = self.bar.clone();
        let btn = |id: &'static str, icon: L, active: bool, label: Option<&'static str>| {
            let el = div().id(id);
            let el = match label {
                Some(label) => rf_ui::a11y::toggle_button(el, label, active),
                None => el,
            };
            el
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .when(active, |d| d.bg(hsla(0., 0., 1., 0.18)))
                .hover(|s| s.bg(hsla(0., 0., 1., 0.12)))
                .child(Icon::new(icon).size(icon::MD).text_color(fg))
        };
        h_flex()
            .id("look-media-controls")
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .items_center()
            .text_color(fg)
            .text_xs()
            // (whatever was used last: GPUI's plain hover is off after every key press, and a held Space
            // sends them all the time)
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|v, h: &bool, _, _| v.hovered_controls = *h))
            // A press on the controls stops here. The picture behind them toggles play on every
            // press: reaching it, a click on the pause button paused on the press and played
            // again on the release, and the loop and mute buttons paused the video too.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(btn("media-play", if playing { L::Pause } else { L::Play }, false, Some(if playing { t!("Duraklat") } else { t!("Oynat") })).on_click(cx.listener(|v, _, _, cx| v.toggle_play(cx))))
            .child(div().w(px(84.)).flex_shrink_0().child(format!("{} / {}", clock(pos), clock(dur))))
            .child(
                rf_ui::a11y::slider(div().id("media-seek"), format!("{} / {}", clock(pos), clock(dur)), shown, 0.0, 1.0)
                    .flex_1()
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child({
                        let bar = bar.clone();
                        canvas(move |b, _, _| bar.set(Some(b)), |_, _, _, _| {}).absolute().size_full()
                    })
                    // (not `group_hover`: with Space held the handle went out at every key repeat and came
                    // back at every move of the mouse)
                    .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                    .on_hover(cx.listener(|v, h: &bool, _, cx| {
                        v.over_bar = *h;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(track)
                            .child(crate::rtl::from_the_left(div()).h_full().w(relative(frac)).rounded(px(2.)).bg(accent))
                            // the handle: there while the pointer is on the timeline or drags it
                            .child(
                                div()
                                    .absolute()
                                    .top(px(-4.))
                                    .left(relative(frac))
                                    .ml(px(-6.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(fg)
                                    .when(!scrubbing && !self.over_bar, |d| d.opacity(0.)),
                            ),
                    )
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        if let Some(b) = bar.get() {
                            v.scrub_to((f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                        }
                        cx.stop_propagation();
                    }))
                    // dragging: the moves keep coming when the pointer leaves the thin bar (and
                    // the window); the button going up anywhere ends it
                    .on_drag(SeekDrag, |_, _, _, cx| cx.new(|_| SeekGhost))
                    .on_drag_move(cx.listener(|v, ev: &DragMoveEvent<SeekDrag>, _, cx| {
                        if v.scrub.is_none() {
                            return;
                        }
                        if ev.event.pressed_button != Some(MouseButton::Left) {
                            v.end_scrub(ev.event.position, cx);
                            return;
                        }
                        let b = ev.bounds;
                        v.scrub_to((f32::from(ev.event.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|v, ev: &MouseUpEvent, _, cx| v.end_scrub(ev.position, cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|v, ev: &MouseUpEvent, _, cx| v.end_scrub(ev.position, cx))),
            )
            .when(!self.mf, |d| {
                d.child(btn("media-loop", L::RotateCw, self.looping, None).on_click(cx.listener(|v, _, _, cx| {
                    v.looping = !v.looping;
                    if let Some(p) = &mut v.player {
                        p.set_loop(v.looping);
                    }
                    if let Some(rd) = &v.rd {
                        rd.set_looping(v.looping);
                    }
                    let on = v.looping;
                    crate::look::config::update(cx, |s| s.look_loop = on);
                    cx.notify();
                })))
            })
            // (also on the Media Foundation route: a 1440p120 recording from a game recorder takes it, and had no volume at all)
            .child(btn("media-mute", if self.muted { L::Minus } else { L::Music }, self.muted, Some(if self.muted { t!("Sesi aç") } else { t!("Sessize al") })).on_click(cx.listener(|v, _, _, cx| {
                v.muted = !v.muted;
                let m = v.muted;
                if let Some(p) = &mut v.player {
                    p.set_mute(m);
                }
                if let Some(rd) = &v.rd {
                    rd.set_muted(m);
                }
                v.push_mf_sound();
                cx.notify();
            })))
            // (wide enough for "100 %", which has a space in French and German)
            .child(div().w(px(38.)).whitespace_nowrap().text_right().child(crate::i18n::pct(self.volume * 100.0)))
            .into_any_element()
    }
}

impl Render for MediaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        if let Some(e) = &self.failed {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .child(div().text_color(p.text).child(t!("Bu dosya oynatılamıyor")))
                .child(div().text_xs().text_color(p.text_secondary).child(e.clone()))
                // (not for a file still being downloaded: what is shown is HyperDownload's stream, no file another program could open)
                .children(crate::look::stream::parse(&self.path).is_none().then(|| {
                    rf_ui::a11y::button(div().id("media-open-outside"), t!("Varsayılan programla aç"))
                        .mt_2()
                        .px_3()
                        .py_1p5()
                        .rounded(crate::theme::RADIUS_SM)
                        .border_1()
                        .border_color(p.border)
                        .text_sm()
                        .text_color(p.text)
                        .hover(|s| s.bg(p.hover))
                        .active(|s| s.bg(p.pressed))
                        // (a press here is not the start of dragging the file out of the preview)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(t!("Varsayılan programla aç"))
                        .on_click(cx.listener(|v, _, window, _| {
                            crate::look::window::open_as_usual(v.path.clone());
                            window.remove_window();
                        }))
                }))
                .into_any_element();
        }
        if !self.video {
            return self.render_audio(window, cx);
        }
        // video: alana sığan dikdörtgen (this view's own area as last laid out; the whole
        // window until then)
        let (ox, oy, aw, ah) = match self.area.get() {
            Some(b) => (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)),
            None => {
                let v = window.viewport_size();
                (0.0, 0.0, f32::from(v.width), f32::from(v.height))
            }
        };
        let (vw, vh) = self.dims;
        let s = (aw / vw).min(ah / vh);
        let (dw, dh) = ((vw * s).floor(), (vh * s).floor());
        let scale = window.scale_factor();
        // converted on the CPU at most at the video's own size: a larger window is filled by the
        // GPU stretching the picture (a 1080p clip full screen on 4K was scaled to 33 MB a frame)
        let k = ((vw / (dw * scale)).min(vh / (dh * scale))).min(1.0);
        self.target = (((dw * scale * k) as u32).max(2), ((dh * scale * k) as u32).max(2));
        let controls = self.controls || self.mf;
        if std::mem::take(&mut self.want_fullscreen) {
            window.toggle_fullscreen();
        }
        let mut root = div()
            .id("look-media")
            .relative()
            .size_full()
            .bg(black())
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                // a drag of the timeline whose button-up never arrived
                if v.scrub.is_some() && ev.pressed_button != Some(MouseButton::Left) {
                    v.end_scrub(ev.position, cx);
                }
                v.show_controls(cx);
            }))
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                // (the wheel held and moved is no turn of it: the volume stays)
                if rf_ui::wheel_pan::sending() {
                    return;
                }
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 100.0,
                    ScrollDelta::Lines(l) => l.y / 3.0,
                    // (a wheel set to one screen at a time: a page is one notch of volume)
                };
                v.set_volume(v.volume + 0.04 * dy, cx);
                v.show_controls(cx);
            }))
            // A click on the picture plays / pauses at once. A double click is fullscreen: its
            // second press takes the first one's toggle back, so playback is as it was. (The
            // click count keeps growing while clicks come quickly: every even one is a second.)
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, window, cx| {
                v.toggle_play(cx);
                if ev.click_count % 2 == 0 {
                    window.toggle_fullscreen();
                }
            }));
        // the video's own window (Media Foundation, rustdecoder) goes over this rectangle (screen
        // pixels); the controls stay at the bottom
        // (inside this view: the title bar above it stays visible and draggable; the video's
        // window covered it when placed over the whole window)
        let (wx, wy) = (f32::from(window.bounds().origin.x) + ox, f32::from(window.bounds().origin.y) + oy);
        let rect = [
            ((wx + (aw - dw) / 2.0) * scale) as i32,
            ((wy + (ah - 48.0 - dh.min(ah - 48.0)) / 2.0) * scale) as i32,
            ((wx + (aw + dw) / 2.0) * scale) as i32,
            ((wy + (ah - 48.0 + dh.min(ah - 48.0)) / 2.0) * scale) as i32,
        ];
        let rect = if self.menu_bottom > px(0.) {
            // (and a little more, for the menu's shadow)
            below_menu(rect, ((f32::from(window.bounds().origin.y) + f32::from(self.menu_bottom) + 6.0) * scale) as i32)
        } else {
            rect
        };
        let area = self.area.clone();
        root = root.child(
            canvas(
                move |b, window, _| {
                    if area.get() != Some(b) {
                        area.set(Some(b));
                        window.refresh();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        );
        if self.rd_mode {
            if self.rd_rect != Some(rect) {
                self.rd_rect = Some(rect);
                if let Some(rd) = &self.rd {
                    rd.reposition(rect);
                } else if !self.rd_opening && self.rd_fallback.is_some() {
                    let owner = crate::look::window::hwnd_of(window);
                    self.rd_open(owner, rect, cx);
                }
            }
        } else if self.mf {
            if self.mf_rect != Some(rect) {
                let first = self.mf_rect.is_none();
                self.mf_rect = Some(rect);
                let owner = crate::look::window::hwnd_of(window);
                self.mf_owner = owner;
                let path = self.path.clone();
                #[cfg(windows)]
                let r = windows::Win32::Foundation::RECT { left: rect[0], top: rect[1], right: rect[2], bottom: rect[3] };
                #[cfg(not(windows))]
                let r = rect;
                if first {
                    rf_win::preview_host::begin_show(owner);
                }
                rf_win::sta::run_preview(move |_| {
                    if first {
                        rf_win::preview_host::media_play(owner, &path, Some(r));
                    } else {
                        rf_win::preview_host::media_reposition(r);
                    }
                });
            }
        } else if let Some(img) = self.image.clone() {
            root = root.child(
                gpui::img(img)
                    .absolute()
                    .left(px(((aw - dw) / 2.0).floor()))
                    .top(px(((ah - dh) / 2.0).floor()))
                    .w(px(dw))
                    .h(px(dh))
                    .object_fit(ObjectFit::Fill),
            );
        }
        if controls {
            root = root.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .bg(linear_gradient(0., linear_color_stop(hsla(0., 0., 0., 0.7), 0.), linear_color_stop(hsla(0., 0., 0., 0.0), 1.)))
                    .pt_6()
                    .child(self.render_controls(true, cx)),
            );
        }
        root.into_any_element()
    }
}

impl MediaView {
    fn render_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let lyric = crate::look::lyrics::line_at(&self.lyrics, self.state.position).map(str::to_string);
        let cover = self.cover.clone();
        self.render_audio_inner(cover, window, cx, lyric)
    }

    /// The music view: the cover (or the view's own art), the title, artist and album from the tags, the line of the lyrics being
    /// sung, then the waveform as the timeline and the transport row under it.
    fn render_audio_inner(&mut self, cover: Option<Arc<RenderImage>>, window: &mut Window, cx: &mut Context<Self>, lyric: Option<String>) -> AnyElement {
        let p = crate::theme::Palette::for_window(window);
        let accent = p.accent;
        let field = |k: &str| self.meta.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone()).filter(|v| !v.trim().is_empty());
        let title = field("Başlık").unwrap_or_else(|| {
            // (no title tag: the file's name without its extension)
            let n = super::file_name(&self.path);
            std::path::Path::new(&n).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(n)
        });
        let artist = field("Sanatçı");
        let album = field("Albüm");
        let art = div()
            .size(px(132.))
            .flex_shrink_0()
            .rounded(px(10.))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .map(|d| match cover {
                Some(c) => d.child(gpui::img(c).size_full().object_fit(ObjectFit::Cover)).into_any_element(),
                // the view's own art: the accent's tint with a note, quiet enough to sit beside any title
                None => d
                    .bg(accent.opacity(0.16))
                    .border_1()
                    .border_color(accent.opacity(0.28))
                    .child(Icon::new(L::Music).size(px(48.)).text_color(accent))
                    .into_any_element(),
            });
        let head = h_flex()
            .gap_4()
            .items_center()
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    // (a title of one long word, a file's name with no spaces, cannot wrap: it is cut with "…" on one line)
                    .map(|d| {
                        let t = div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(p.text).overflow_hidden();
                        if title.contains(char::is_whitespace) { d.child(t.line_clamp(2).child(title)) } else { d.child(t.truncate().child(title)) }
                    })
                    .when_some(artist, |d, a| d.child(div().text_sm().text_color(p.text_secondary).truncate().child(a)))
                    .when_some(album, |d, a| d.child(div().text_xs().text_color(p.text_tertiary).truncate().child(a)))
                    .when_some(lyric, |d, l| d.child(div().pt_2().text_sm().text_color(accent).child(l))),
            );
        v_flex().size_full().px_5().pt_4().pb_3().gap_3().child(head).child(div().flex_1()).child(self.render_music_transport(&p, accent, cx)).into_any_element()
    }

    /// Where the playback is: (playing, position, duration) from whichever route plays.
    fn play_state(&self) -> (bool, f64, f64) {
        if self.rd_mode {
            self.rd_state.as_ref().map_or((false, 0.0, 0.0), |s| (s.playing, s.position, s.duration))
        } else if self.mf {
            self.mf_state.map_or((false, 0.0, 0.0), |s| (s.playing, s.position, s.duration))
        } else {
            (self.state.playing, self.state.position, self.state.duration)
        }
    }

    /// The music view's timeline (the waveform: the played part in the accent) and its transport row: the times at the ends,
    /// loop, back 10 s, the round play button, forward 10 s, the volume.
    fn render_music_transport(&self, p: &crate::theme::Palette, accent: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let (playing, pos, dur) = self.play_state();
        let reported = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
        let held = self.seek_hold.filter(|(f, at)| at.elapsed() < SEEK_HOLD && (reported - f).abs() > 0.01).map(|(f, _)| f);
        let shown = self.scrub.or(held).unwrap_or(reported);
        let pos = if self.scrub.is_some() || held.is_some() { shown * dur } else { pos };
        let playing = playing || self.scrub_resume;
        let bar = self.bar.clone();
        let rest = p.text.opacity(0.22);
        // the waveform (or, until it is read, a thin line) with the played part in the accent
        let line: AnyElement = if self.wave.is_empty() {
            div().w_full().h(px(4.)).rounded_full().bg(rest).child(crate::rtl::from_the_left(div()).h_full().w(relative(shown as f32)).rounded_full().bg(accent)).into_any_element()
        } else {
            let n = self.wave.len();
            let mut row = h_flex().size_full().items_center().gap(px(2.));
            for i in (0..n).map(|i| crate::rtl::place_from_the_left(i, n, gpui::layout_rtl())) {
                let a = self.wave[i];
                let played = (i as f64 + 0.5) / n as f64 <= shown;
                row = row.child(div().flex_1().h(relative(0.12 + 0.88 * a)).rounded_full().bg(if played { accent } else { rest }));
            }
            row.into_any_element()
        };
        let timeline = rf_ui::a11y::slider(div().id("music-seek"), format!("{} / {}", clock(pos), clock(dur)), shown, 0.0, 1.0)
            .w_full()
            .h(px(44.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child({
                let bar = bar.clone();
                canvas(move |b, _, _| bar.set(Some(b)), |_, _, _, _| {}).absolute().size_full()
            })
            .child(line)
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                if let Some(b) = bar.get() {
                    v.scrub_to((f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                }
                cx.stop_propagation();
            }))
            .on_drag(SeekDrag, |_, _, _, cx| cx.new(|_| SeekGhost))
            .on_drag_move(cx.listener(|v, ev: &DragMoveEvent<SeekDrag>, _, cx| {
                if v.scrub.is_none() {
                    return;
                }
                if ev.event.pressed_button != Some(MouseButton::Left) {
                    v.end_scrub(ev.event.position, cx);
                    return;
                }
                let b = ev.bounds;
                v.scrub_to((f32::from(ev.event.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, ev: &MouseUpEvent, _, cx| v.end_scrub(ev.position, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, ev: &MouseUpEvent, _, cx| v.end_scrub(ev.position, cx)));
        let hover = p.hover;
        let quiet = p.text_secondary;
        let small = move |id: &'static str, icon: L, on: bool, label: Option<&'static str>| {
            let el = div().id(id);
            let el = match label {
                Some(label) => rf_ui::a11y::toggle_button(el, label, on),
                None => el,
            };
            el
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .when(on, |d| d.bg(accent.opacity(0.16)))
                .hover(move |s| s.bg(hover))
                .child(Icon::new(icon).size(icon::MD).text_color(if on { accent } else { quiet }))
        };
        let play = rf_ui::a11y::button(div().id("music-play"), if playing { t!("Duraklat") } else { t!("Oynat") })
            .size(px(46.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .bg(accent)
            .hover(|s| s.opacity(0.9))
            .child(Icon::new(if playing { L::Pause } else { L::Play }).size(icon::XL).text_color(white()))
            .on_click(cx.listener(|v, _, _, cx| v.toggle_play(cx)));
        let volume = self.volume;
        let vol_bar: Rc<Cell<Option<Bounds<Pixels>>>> = Default::default();
        let vb = vol_bar.clone();
        let volume_row = h_flex()
            .gap_2()
            .items_center()
            .child(small("music-mute", if self.muted || volume == 0.0 { L::VolumeX } else { L::Volume2 }, self.muted, Some(if self.muted { t!("Sesi aç") } else { t!("Sessize al") })).on_click(cx.listener(|v, _, _, cx| {
                v.muted = !v.muted;
                let m = v.muted;
                if let Some(p) = &mut v.player {
                    p.set_mute(m);
                }
                if let Some(rd) = &v.rd {
                    rd.set_muted(m);
                }
                cx.notify();
            })))
            .child(
                rf_ui::a11y::slider(div().id("music-volume"), crate::i18n::pct(volume * 100.0), volume as f64, 0.0, 1.0)
                    .relative()
                    .w(px(84.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(canvas(move |b, _, _| vb.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
                    .child(div().w_full().h(px(4.)).rounded_full().bg(rest).child(crate::rtl::from_the_left(div()).h_full().w(relative(volume)).rounded_full().bg(if self.muted { p.text_tertiary } else { quiet })))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        if let Some(b) = vol_bar.get() {
                            v.set_volume(f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0), cx);
                        }
                        cx.stop_propagation();
                    })),
            );
        v_flex()
            .id("look-music-transport")
            .w_full()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(timeline)
            .child(h_flex().text_xs().text_color(p.text_tertiary).child(clock(pos)).child(div().flex_1()).child(clock(dur)))
            .child(
                h_flex()
                    .pt_1()
                    .items_center()
                    .child(h_flex().flex_1().child(small("music-loop", L::Repeat, self.looping, None).on_click(cx.listener(|v, _, _, cx| {
                        v.looping = !v.looping;
                        if let Some(p) = &mut v.player {
                            p.set_loop(v.looping);
                        }
                        if let Some(rd) = &v.rd {
                            rd.set_looping(v.looping);
                        }
                        let on = v.looping;
                        crate::look::config::update(cx, |s| s.look_loop = on);
                        cx.notify();
                    }))))
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(small("music-back", L::RotateCcw, false, None).on_click(cx.listener(|v, _, _, cx| v.jump_by(-10.0, cx))))
                            .child(play)
                            .child(small("music-fwd", L::RotateCw, false, None).on_click(cx.listener(|v, _, _, cx| v.jump_by(10.0, cx)))),
                    )
                    .child(h_flex().flex_1().justify_end().child(volume_row)),
            )
            .into_any_element()
    }

    /// Back or forward by `by` seconds (the music view's buttons, J and L).
    fn jump_by(&mut self, by: f64, cx: &mut Context<Self>) {
        let (_, pos, dur) = self.play_state();
        if dur > 0.0 {
            let from = jump_from(self.seek_hold.map(|(f, at)| (f * dur, at.elapsed())), pos);
            self.seek_fraction(((from + by) / dur).clamp(0.0, 1.0));
            cx.notify();
        }
    }
}

