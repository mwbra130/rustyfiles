//! Hızlı Bakış penceresi: dinamik başlık çubuğu (görsel içerikte içeriğin üstünde durur, fare
//! durunca gizlenir), eylem düğmeleri, tam ekran, sabitleme.

use std::path::PathBuf;
use std::time::Duration;

use rf_ui::{Icon, IconName as L, tokens::icon};
use rf_ui::tokens::{space, typography};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use super::geometry::{self, Rect};
use super::viewer::{Prepared, Probe, Viewer, pick};
use crate::look::config::LookSettings;
use crate::t;
use crate::theme::{self, Palette};

/// The bar that lies over the content (a picture, a video) is shown only while the pointer is in the window's top strip, where the
/// bar is. While it is shown, the pointer's place is looked at this often ...
const BAR_WATCH: Duration = Duration::from_millis(120);
/// ... and the bar goes when this many looks in a row found the pointer away: about a third of a second, so a pointer that slips
/// under the bar and comes back does not make it blink.
const BAR_AWAY_LOOKS: u8 = 3;

/// How many looks in a row found the pointer away from the bar's strip.
#[derive(Default)]
struct BarAway(u8);

impl BarAway {
    /// One look. True when the bar is to go now. The bar's own menu keeps it: the pointer is in the menu then, under the strip.
    fn hide_now(&mut self, over: bool, menu_open: bool) -> bool {
        if over || menu_open {
            self.0 = 0;
            return false;
        }
        self.0 = self.0.saturating_add(1);
        self.0 >= BAR_AWAY_LOOKS
    }
}

pub(crate) fn hwnd_of(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

pub struct LookWindow {
    pub(crate) path: PathBuf,
    /// The second file when two are compared (`path` is then the left one).
    pub(crate) other: Option<PathBuf>,
    pub(crate) title: SharedString,
    pub(crate) pinned: bool,
    pub(crate) topmost: bool,
    /// True once this preview has been the active foreground window (the activation observer handles
    /// deactivation from then on; see `opener_watch_step`, issue 4445).
    was_active: bool,
    /// Başlık çubuğu içeriğin üstünde durur ve kendiliğinden gizlenir (resim, video).
    pub(crate) overlay_titlebar: bool,
    /// The bar over the content is on the screen (only for `overlay_titlebar`; the other bar is always there).
    chrome_shown: bool,
    more_open: bool,
    pub(crate) busy: bool,
    /// Gövdeden sürükleme dosyayı dışarı sürükler (kendi sürüklemesi olmayan içerikte).
    pub(crate) drag_by_body: bool,
    drag_from: Option<Point<Pixels>>,
    pub(crate) hwnd: isize,
    /// Her yüklemede artar: içerik geçiş animasyonu yeniden başlar.
    load_gen: u64,
    /// The fade's own count: it moves only for a file shown after a pause, not while the arrows step through a folder (issue 1949:
    /// each picture started from invisible again, and stepping fast blinked).
    fade_gen: u64,
    last_load: Option<std::time::Instant>,
    /// Otomatik yeniden yükleme: dosyanın klasörü izlenir.
    _watch: Option<rf_win::watch::DirWatch>,
    _watch_task: Option<Task<()>>,
    focus: FocusHandle,
    _hide: Option<Task<()>>,
    /// The file being opened off the UI thread (a slow place, see `load_in_background`).
    _loading: Option<Task<()>>,
    /// Stops the reads of the file opened off the UI thread when it goes: another file, or the window closed (issue 2301).
    _load_abort: Option<LoadAbort>,
    _subs: Vec<Subscription>,
    viewer: Box<dyn Viewer>,
    /// Pencerenin bizim verdiğimiz son boyutu (pencerenin bildirdiği haliyle).
    programmatic: (f32, f32),
    /// Kullanıcı pencereyi elle boyutladıysa o boyut (bu pencere açık kaldıkça korunur).
    user_size: Option<(f32, f32)>,
    /// Az önce biz boyutladık: bu süre içindeki boyut değişikliği bizimdir, kullanıcının değil.
    resizing_until: Option<std::time::Instant>,
}

/// Decision for the fallback foreground watcher that runs while a preview has not yet been active
/// (either "focus on open" is off, issue 235, or Windows refused activation, issue 4445).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenerWatch {
    KeepWatching,
    HandOff,
    Close,
}

fn opener_watch_step(front: isize, hwnd: isize, opener: isize, was_active: bool, pinned: bool, close_on_lost_focus: bool) -> OpenerWatch {
    if was_active || front == hwnd {
        return OpenerWatch::HandOff;
    }
    if front != 0 && front != opener && !pinned && close_on_lost_focus {
        return OpenerWatch::Close;
    }
    OpenerWatch::KeepWatching
}

/// Whether fitting the next file changes the window size enough to see. A frame or two of
/// difference is the window settling on the size it was asked for, not a new size.
fn size_changes(cur: (f32, f32), size: (f32, f32)) -> bool {
    (cur.0 - size.0).abs() > 2.0 || (cur.1 - size.1).abs() > 2.0
}

/// Dosyanın klasöründe değişiklik oldu: yeniden yüklensin mi? Silinme ya da geri gelme her zaman
/// (Bilgi kartına "dosya yok" ile geçilir); içerik değişikliği yalnız otomatik yeniden yükleme açıksa.
fn should_reload(auto_reload: bool, existed: bool, exists: bool, changed: bool) -> bool {
    existed != exists || (auto_reload && exists && changed)
}

/// The switches that stop the reads of files being opened off the UI thread, by path (a viewer's loader is only given the
/// file, see `crate::look::viewer::Viewer::loader`).
static LOAD_ABORTS: std::sync::Mutex<Vec<(PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>)>> = std::sync::Mutex::new(Vec::new());

/// The switch that stops the reads of `path` once its window lets it go; a fresh one that nothing sets when no window opens it.
pub(crate) fn load_abort(path: &std::path::Path) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let list = LOAD_ABORTS.lock().unwrap_or_else(|e| e.into_inner());
    list.iter().find(|(p, _)| p == path).map(|(_, a)| a.clone()).unwrap_or_default()
}

/// Held by the window while the file it opened off the UI thread is its own: let go (another file, the window closed), the
/// file's reads stop (issue 2301: a 75 GB video on a NAS was read for minutes after its preview was closed).
pub(crate) struct LoadAbort {
    path: PathBuf,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl LoadAbort {
    fn new(path: PathBuf) -> LoadAbort {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut list = LOAD_ABORTS.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(p, _)| *p != path);
        list.push((path.clone(), flag.clone()));
        LoadAbort { path, flag }
    }
}

impl Drop for LoadAbort {
    fn drop(&mut self) {
        self.flag.store(true, std::sync::atomic::Ordering::Relaxed);
        LOAD_ABORTS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, f)| !(*p == self.path && std::sync::Arc::ptr_eq(f, &self.flag)));
    }
}

/// The same off the UI thread, for a file on a network drive or another slow place: the file is
/// looked at and opened by the background executor (seconds there for a big video's index or a
/// PDF), the viewer picked here and prepared by the caller.
pub(crate) async fn load_viewer(path: PathBuf, cx: &mut AsyncApp) -> (Box<dyn Viewer>, Probe) {
    let probe = cx.background_executor().spawn(async move { Probe::read(&path) }).await;
    let mut viewer = pick(&probe);
    log::debug!("look: {} → {} (opened off the UI thread)", probe.path.display(), viewer.name());
    if let Some(load) = viewer.loader() {
        let p = probe.clone();
        let loaded = cx.background_executor().spawn(async move { load(&p) }).await;
        viewer.take_loaded(loaded);
    }
    (viewer, probe)
}

/// What the window shows while a file in a slow place opens.
pub(crate) struct Opening;

impl Opening {
    pub(crate) fn prepared(path: &std::path::Path) -> Prepared {
        let mut p = Prepared::new((520.0, 220.0), file_title(path).to_string());
        p.drag_by_body = false;
        p
    }
}

impl Viewer for Opening {
    fn name(&self) -> &'static str {
        "opening"
    }
    fn priority(&self) -> i32 {
        i32::MIN
    }
    fn can_handle(&self, _f: &Probe) -> bool {
        false
    }
    fn prepare(&mut self, f: &Probe, _cx: &mut App) -> Prepared {
        Opening::prepared(&f.path)
    }
    fn render(&mut self, window: &mut Window, _cx: &mut App) -> AnyElement {
        let p = Palette::for_window(window);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Icon::new(L::LoaderCircle).size(icon::XL).text_color(p.text_secondary))
            .child(div().text_sm().text_color(p.text_secondary).child(t!("Açılıyor…")))
            .into_any_element()
    }
}

/// Dosyaya bakar, görüntüleyiciyi seçer ve hazırlar.
pub(crate) fn prepare_viewer(path: &std::path::Path, cx: &mut App) -> (Box<dyn Viewer>, Prepared) {
    let probe = Probe::read(path);
    let mut viewer = pick(&probe);
    log::debug!("look: {} → {}", path.display(), viewer.name());
    let prepared = viewer.prepare(&probe, cx);
    (viewer, prepared)
}

impl LookWindow {
    pub(crate) fn new(
        path: PathBuf,
        topmost: bool,
        viewer: Box<dyn Viewer>,
        prepared: Prepared,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subs = vec![cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
                // tıklanınca ya da öne gelince tuşlar (Esc, Boşluk, F11…) bu pencereye gelsin
                window.focus(&this.focus, cx);
                return;
            }
            if this.pinned {
                return;
            }
            if cx.global::<LookSettings>().look_close_on_lost_focus {
                window.remove_window();
            }
        })];
        // Windows' light / dark switch: the tooltips and the other toolkit widgets follow it (issue 954)
        subs.push(cx.observe_window_appearance(window, |_: &mut Self, _, cx| {
            crate::settings::follow_system_appearance(cx);
            cx.notify();
        }));
        // Who changed the size? Right after our own resize it is us (the window may settle on a
        // size a pixel or a frame off the one asked for); any other change is the user's, and
        // that size is then kept for the next files.
        subs.push(cx.observe_window_bounds(window, |this: &mut Self, window, _| {
            let b = window.bounds();
            let now = (f32::from(b.size.width), f32::from(b.size.height));
            let ours = this.resizing_until.is_some_and(|t| std::time::Instant::now() < t);
            if ours {
                this.programmatic = now;
            } else if !window.is_fullscreen()
                && !window.is_maximized()
                && ((now.0 - this.programmatic.0).abs() > 2.0 || (now.1 - this.programmatic.1).abs() > 2.0)
            {
                this.user_size = Some(now);
                this.programmatic = now;
            }
        }));
        let focus = cx.focus_handle();
        if cx.global::<LookSettings>().look_focus_on_open {
            window.focus(&focus, cx);
        }
        let hwnd = hwnd_of(window);
        let was_active = window.is_window_active();
        // Opened without the keyboard ("focus on open" off, issue 235), or if Windows refused to
        // activate the preview even with "focus on open" on (issue 4445), the window is never
        // active so observe_window_activation never fires deactivation. Until it has been in front
        // once, watch the window that was in front when it opened (the file manager) so another
        // window coming forward still closes it.
        let opener = rf_win::window::foreground();
        if !was_active && opener != 0 && opener != hwnd {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                    let front = rf_win::window::foreground();
                    let step = this.update(cx, |this, cx| {
                        opener_watch_step(
                            front,
                            hwnd,
                            opener,
                            this.was_active,
                            this.pinned,
                            cx.global::<LookSettings>().look_close_on_lost_focus,
                        )
                    });
                    match step {
                        Ok(OpenerWatch::Close) => {
                            let _ = cx.update(|window, _| window.remove_window());
                            return;
                        }
                        Ok(OpenerWatch::HandOff) | Err(_) => return,
                        Ok(OpenerWatch::KeepWatching) => {}
                    }
                }
            })
            .detach();
        }
        let title = file_title(&path);
        let mut v = Self {
            path,
            other: None,
            title,
            pinned: false,
            topmost,
            was_active,
            overlay_titlebar: false,
            chrome_shown: false,
            more_open: false,
            busy: false,
            drag_by_body: true,
            drag_from: None,
            hwnd,
            load_gen: 0,
            fade_gen: 0,
            last_load: None,
            _watch: None,
            _watch_task: None,
            focus,
            _hide: None,
            _loading: None,
            _load_abort: None,
            _subs: subs,
            viewer,
            programmatic: (0.0, 0.0),
            user_size: None,
            resizing_until: None,
        };
        let b = window.bounds();
        v.programmatic = (f32::from(b.size.width), f32::from(b.size.height));
        v.apply(prepared, false, window, cx);
        v
    }

    /// Dosyayı yeniden okur ve gösterir. `resize`: yeni dosya, pencere içeriğe göre boyutlanır.
    fn reload_viewer(&mut self, resize: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer.cleanup();
        self._loading = None;
        self._load_abort = None;
        self.busy = false;
        // two files: the comparison reads them off the UI thread itself, wherever they are
        if let Some(other) = &self.other {
            let (viewer, prepared) = super::viewers::compare::open(&self.path, other, cx);
            self.viewer = viewer;
            self.apply(prepared, resize, window, cx);
            return;
        }
        if rf_win::drives::slow_to_read(&self.path) {
            self.load_in_background(resize, window, cx);
            return;
        }
        let (viewer, prepared) = prepare_viewer(&self.path, cx);
        self.viewer = viewer;
        self.apply(prepared, resize, window, cx);
    }

    /// A file on a network drive (or a USB disk, a cloud file not on this PC) is opened off the UI
    /// thread: reading a video's index or a PDF there can take seconds, and the window has to
    /// keep answering meanwhile. It says it is opening until the viewer is ready.
    pub(crate) fn load_in_background(&mut self, resize: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer.cleanup();
        self.viewer = Box::new(Opening);
        self.busy = true;
        self.title = file_title(&self.path);
        window.set_window_title(&self.title);
        cx.notify();
        let path = self.path.clone();
        // (the one before, if any, is let go: its reads stop)
        self._load_abort = Some(LoadAbort::new(path.clone()));
        self._loading = Some(cx.spawn_in(window, async move |this, cx| {
            let (mut viewer, probe) = load_viewer(path, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.path != probe.path {
                    return;
                }
                this.busy = false;
                let prepared = viewer.prepare(&probe, cx);
                this.viewer = viewer;
                this.apply(prepared, resize, window, cx);
            });
        }));
    }

    fn apply(&mut self, prepared: Prepared, resize: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay_titlebar = prepared.overlay_titlebar;
        self.drag_by_body = prepared.drag_by_body;
        // a size the user chose stays exactly as it is (re-applying it would lose the few pixels
        // between the window's reported size and its frame)
        let keep_user_size = self.user_size.is_some() && prepared.resizable;
        let mut draw_after_resize = false;
        // Fitting the next file would resize the maximized window itself (issue 2002).
        if resize && !window.is_fullscreen() && !window.is_maximized() && !keep_user_size {
            let b = window.bounds();
            let cur = (f32::from(b.size.width), f32::from(b.size.height));
            // (a size the user dragged to is recorded by the bounds observer, see `new`)
            let w = rf_win::look::win::work_area_of(self.hwnd);
            let work = Rect { x: w[0], y: w[1], w: w[2], h: w[3] };
            let size = geometry::fit(prepared.preferred, work, prepared.fit_ratio);
            // The window as `set_rect` places it: its OUTER rectangle. GPUI's bounds are the client area (WM_MOVE / WM_SIZE), which
            // lacks the invisible resize border at the bottom, so its middle lay a few pixels above the window's: every picture moved
            // the window up by that much, until it reached the top edge and snapped to it (a Discord report, 1.0.5: "it glues to the
            // top and sticks", issue 178 again).
            let scale = window.scale_factor();
            let old = match rf_win::window::rect(self.hwnd) {
                Some((r, _)) => Rect { x: r[0] as f32 / scale, y: r[1] as f32 / scale, w: (r[2] - r[0]) as f32 / scale, h: (r[3] - r[1]) as f32 / scale },
                None => Rect { x: f32::from(b.origin.x), y: f32::from(b.origin.y), w: cur.0, h: cur.1 },
            };
            // (the size is the client area's: the window's own frame is added, see `outer_for_client`)
            let r = geometry::relocate(old, geometry::outer_for_client(size, old, cur), work);
            self.resizing_until = Some(std::time::Instant::now() + Duration::from_millis(400));
            // Not from inside this update: SetWindowPos delivers the new size at once, while the
            // app is still borrowed, and GPUI drops it ("handling resize: RefCell already
            // borrowed"); the window then grows but the content stays at the old size. A task runs
            // after the update, when the size change reaches GPUI normally.
            let (hwnd, rect, scale) = (self.hwnd, [r.x, r.y, r.w, r.h], window.scale_factor());
            // The next file is drawn only once the window has its size (issue 1949: the picture
            // was drawn at the old size and the window took the new size a frame later, so
            // stepping through pictures of different sizes made each one jump). The frame on
            // the screen stays until the task below has placed the window and asks for the
            // draw. A size that does not change draws at once, as before.
            draw_after_resize = size_changes(cur, size);
            let next_gen = self.load_gen + 1;
            cx.spawn_in(window, async move |this, cx| {
                rf_win::look::win::set_rect(hwnd, rect, scale);
                if draw_after_resize {
                    // (a newer file stepped to meanwhile draws after its own resize, not this one)
                    let _ = this.update(cx, |this, cx| {
                        if this.load_gen == next_gen {
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
            self.programmatic = size;
        }
        self.title = prepared.title.into();
        self.load(window, cx, !draw_after_resize);
    }

    /// Yeni dosyayı gösterir (aynı pencerede).
    /// `draw_now` is false while the window is being fitted to this file: the draw is asked
    /// for by the resize task in `apply`, once the window has the new size (issue 1949).
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>, draw_now: bool) {
        window.set_window_title(&self.title);
        self.more_open = false;
        self.load_gen += 1;
        let now = std::time::Instant::now();
        if !self.last_load.is_some_and(|t| now.duration_since(t) < STEPPING) {
            self.fade_gen += 1;
        }
        self.last_load = Some(now);
        self.watch(window, cx);
        if draw_now {
            cx.notify();
        }
    }

    /// Ayar açıksa dosya değişince yeniden yükler (klasör izlenir, dosyanın zamanı ve boyutu karşılaştırılır).
    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._watch = None;
        self._watch_task = None;
        let Some(dir) = self.path.parent().map(|d| d.to_path_buf()) else { return };
        let stamp = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len()));
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let Ok(w) = rf_win::watch::watch_dir(&dir, Duration::from_millis(300), move || {
            let _ = tx.unbounded_send(());
        }) else {
            return;
        };
        self._watch = Some(w);
        let path = self.path.clone();
        let mut last = stamp(&path);
        self._watch_task = Some(cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while rx.next().await.is_some() {
                let now = stamp(&path);
                let auto = this.update(cx, |_, cx| cx.global::<LookSettings>().look_auto_reload).unwrap_or(false);
                let reload = should_reload(auto, last.is_some(), now.is_some(), now != last);
                last = now;
                if reload {
                    let _ = this.update_in(cx, |v, window, cx| {
                        if v.path == path {
                            v.reload_viewer(false, window, cx);
                        }
                    });
                }
            }
        }));
    }

    pub(crate) fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.path = path;
        self.other = None;
        // Another picture in the same window keeps the window as it is: stepping through a folder resized (and re-centred) it on every
        // file, so the full screen the user had shrank to the size of the next picture.
        self.reload_viewer(false, window, cx);
    }

    /// Shows two files side by side; the next `set_path` goes back to one.
    pub(crate) fn set_pair(&mut self, left: PathBuf, right: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.path = left;
        self.other = Some(right);
        self.reload_viewer(true, window, cx);
    }

    /// F5 / Yeniden yükle: aynı dosya, aynı boyut.
    pub(crate) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_viewer(false, window, cx);
    }

    pub(crate) fn set_topmost(&mut self, on: bool, cx: &mut Context<Self>) {
        self.topmost = on;
        rf_win::look::win::set_topmost(self.hwnd, on);
        cx.notify();
    }

    /// The pointer moved over the content. The bar that lies over a picture or a video comes when the pointer enters the window's top
    /// strip, where the bar is; it used to come with every movement anywhere in the window and stay for a second and a half.
    fn pointer_moved(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.overlay_titlebar || self.chrome_shown || at.y < px(0.) || at.y >= theme::TITLEBAR_H {
            return;
        }
        self.chrome_shown = true;
        cx.notify();
        self.watch_bar(window, cx);
    }

    /// While the bar is shown: looks where the pointer is a few times a second and takes the bar away when it has left the strip.
    /// The pointer itself is asked, not the toolkit's events: over the bar the window gets no ordinary mouse messages (it is a
    /// caption to Windows), and a pointer that leaves the window sends none at all.
    fn watch_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = self.hwnd;
        let strip = (f32::from(theme::TITLEBAR_H) * window.scale_factor()).round() as i32;
        self._hide = Some(cx.spawn_in(window, async move |this, cx| {
            let mut away = BarAway::default();
            loop {
                cx.background_executor().timer(BAR_WATCH).await;
                let over = rf_win::look::win::pointer_in_top_strip(hwnd, strip);
                let go_on = this.update(cx, |v, cx| {
                    if !v.chrome_shown {
                        return false;
                    }
                    if away.hide_now(over, v.more_open) {
                        v.chrome_shown = false;
                        cx.notify();
                        return false;
                    }
                    true
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn open_file(&self) {
        let p = self.path.clone();
        rf_win::sta::run(move |_| {
            crate::open_rules_page::follow_file();
            if let Err(e) = rf_win::openrules::open(&p) {
                log::warn!("look open: {e:#}");
            }
        });
    }

    /// Windows' share sheet for the shown file, over DirectLook's window (`rf_win::share`, issue 48).
    fn share(&self, window: &Window, cx: &mut App) {
        crate::share::open(hwnd_of(window), vec![self.path.clone()], cx);
    }

    fn open_with(&self) {
        let p = self.path.clone();
        rf_win::sta::run(move |_| {
            if let Err(e) = rf_win::shell::open_with(&p) {
                log::warn!("look open with: {e:#}");
            }
        });
    }

    fn drag_out(&self) {
        let items = vec![self.path.clone()];
        #[cfg(windows)]
        let ui_thread = unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            tid
        };
        #[cfg(not(windows))]
        let ui_thread = 0u32;
        rf_win::sta::run_drag(move |owner| {
            if let Err(e) = rf_win::dnd::drag_out(owner, ui_thread, &items) {
                log::warn!("look drag: {e:#}");
            }
        });
    }

    fn is_executable(&self) -> bool {
        let ext = self.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        matches!(ext.as_str(), "exe" | "bat" | "cmd" | "msi" | "lnk" | "ps1" | "com")
    }

    fn button(&self, id: &'static str, icon: L, tip: SharedString, active: bool, p: &Palette) -> Stateful<Div> {
        div()
            .id(id)
            .size(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            // a switch that is on is filled with the accent colour and its symbol drawn in the colour made for it: the faint selection
            // tone alone could not be told from off over a dark picture (#2382)
            .when(active, |d| d.bg(p.accent))
            .when(!active, |d| d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)))
            // The button lies on the bar's drag area, which is a caption to Windows. A press there that nobody stops goes to Windows'
            // own caption handling, which waits to see whether the window is being dragged and swallows the release: the click never
            // came (the always-on-top button could not be switched off). Stopped here, the press is the button's alone and the release
            // arrives; the rest of the bar still drags the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(Icon::new(icon).size(icon::MD).when(active, |i| i.text_color(p.accent_text)))
            .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
    }

    fn render_bar(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let show_reload = cx.global::<LookSettings>().look_show_reload;
        let run_tip: SharedString = if self.is_executable() { t!("Çalıştır").into() } else { t!("Aç").into() };
        let buttons = h_flex()
            .gap_0p5()
            .items_center()
            .child(
                self.button(
                    "look-pin",
                    if self.pinned { L::PinOff } else { L::Pin },
                    if self.pinned { t!("Sabitlemeyi kaldır") } else { t!("Sabitle") }.into(),
                    self.pinned,
                    p,
                )
                .on_click(cx.listener(|_, _, window, cx| {
                    let handle = window.window_handle();
                    cx.defer(move |cx| super::LookManager::toggle_pin(handle, cx));
                })),
            )
            .child(self.button("look-top", L::Layers, t!("Üstte tut").into(), self.topmost, p).on_click(cx.listener(|v, _, _, cx| {
                let on = !v.topmost;
                v.set_topmost(on, cx);
                // remembered for the next preview too: the choice is made here, not only in Settings
                if cx.try_global::<super::config::LookSettings>().is_some_and(|s| s.look_topmost != on) {
                    cx.update_global::<super::config::LookSettings, _>(|s, _| {
                        s.look_topmost = on;
                        s.save();
                    });
                }
            })))
            // (Windows' share sheet: Linux has none, and the button did nothing there)
            .children((!cfg!(target_os = "linux")).then(|| {
                self.button("look-share", L::Share, t!("Paylaş").into(), false, p).on_click(cx.listener(|v, _, window, cx| v.share(window, cx)))
            }))
            .child(
                self.button("look-openwith", L::SquareArrowOutUpRight, t!("Birlikte aç").into(), false, p)
                    .on_click(cx.listener(|v, _, _, _| v.open_with())),
            )
            .child(self.button("look-open", L::ExternalLink, run_tip, false, p).on_click(cx.listener(|v, _, window, _| {
                v.open_file();
                window.remove_window();
            })))
            .when(show_reload, |d| {
                d.child(self.button("look-reload", L::RefreshCw, t!("Yeniden yükle").into(), false, p).on_click(cx.listener(|v, _, window, cx| {
                    v.reload(window, cx);
                })))
            })
            .child(self.button("look-more", L::Ellipsis, t!("Diğer").into(), self.more_open, p).on_click(cx.listener(|v, _, _, cx| {
                v.more_open = !v.more_open;
                cx.notify();
            })));
        // The name gives way to both sets of buttons, including a Linux layout
        // with controls at either end of the bar.
        let content = h_flex()
            .id("look-bar")
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(space::SM)
            .pr(space::XS)
            .overflow_hidden()
            .child(typography::CAPTION.apply(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(space::SM)
                    .when(self.busy, |d| d.child(Icon::new(L::LoaderCircle).size(icon::SM)))
                    .child(div().flex_1().min_w_0().truncate().child(self.title.clone())),
            ))
            .child(buttons.flex_shrink_0());
        let mut bar = p.title_bar(theme::TITLEBAR_H, content);
        if self.overlay_titlebar {
            bar.surface = rf_ui::title_bar::Surface::Overlay;
        }
        bar.into_any_element()
    }

    fn render_more(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let show_reload = cx.global::<LookSettings>().look_show_reload;
        let item = |id: &'static str, label: &'static str| {
            div().id(id).px_3().py_1p5().rounded(theme::RADIUS_SM).text_sm().hover(|s| s.bg(p.hover)).child(label)
        };
        v_flex()
            .absolute()
            .top(theme::TITLEBAR_H)
            .right(px(150.))
            .w(px(220.))
            .p_1()
            // a press on the menu is not also a press on the content under it (a video would pause)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .rounded(theme::RADIUS_SM)
            .shadow_lg()
            .text_color(p.text)
            .when(!show_reload, |d| {
                d.child(item("more-reload", t!("Yeniden yükle")).on_click(cx.listener(|v, _, window, cx| {
                    v.more_open = false;
                    v.reload(window, cx);
                })))
            })
            .child(item("more-copy", t!("Yolu kopyala")).on_click(cx.listener(|v, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(v.path.to_string_lossy().into_owned()));
                v.more_open = false;
                cx.notify();
            })))
            // görüntüleyicinin kendi eylemleri
            .children(self.viewer.more_menu().into_iter().enumerate().map(|(i, m)| {
                let action = m.action.clone();
                div()
                    .id(("more-viewer", i))
                    .px_3()
                    .py_1p5()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .hover(|s| s.bg(p.hover))
                    .child(m.label.clone())
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.more_open = false;
                        action(window, cx);
                        cx.notify();
                    }))
            }))
    }

    /// Görüntüleyicinin içeriği; gövdeden sürükleme dosyayı dışarı sürükler.
    fn render_content(&mut self, selection: rf_ui::selection::Selection, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let inner = self.viewer.render(window, cx);
        v_flex()
            .id("look-content")
            .size_full()
            // dosyayı pencereden sürükleyip bırakma (Explorer'a, masaüstüne…)
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, window, _| {
                // a press on text that can be selected (Markdown, an e-mail) selects it: the drag is not the file's
                let on_text = selection.is_selectable_at(ev.position, window);
                v.drag_from = (v.drag_by_body && ev.click_count == 1 && !on_text).then_some(ev.position);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, _| v.drag_from = None))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, _| {
                if let Some(from) = v.drag_from {
                    if ev.pressed_button == Some(MouseButton::Left) && (ev.position - from).magnitude() > 6.0 {
                        v.drag_from = None;
                        v.drag_out();
                    }
                }
            }))
            .child(inner)
            .into_any_element()
    }
}

/// Files shown closer together than this are a walk through the folder: the fade is not started again for each (see `fade_gen`).
const STEPPING: Duration = Duration::from_millis(600);

fn file_title(p: &std::path::Path) -> SharedString {
    let title = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
    crate::rtl::display_text(&title).into()
}

impl Render for LookWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::trace::mark("pencere çizildi");
        let p = Palette::for_window(window);
        let overlay = self.overlay_titlebar;
        let show_bar = !overlay || self.chrome_shown || self.more_open;
        let selection = rf_ui::selection::Selection::for_window(window, cx).viewer();
        let content = self.render_content(selection.clone(), window, cx);
        // geçiş: yeni içerik kısa bir solmayla gelir
        let content = if cx.global::<LookSettings>().look_transition {
            div()
                .size_full()
                .child(content)
                .with_animation(("look-fade", self.fade_gen), Animation::new(Duration::from_millis(140)), |d, t| d.opacity(t))
                .into_any_element()
        } else {
            content
        };
        let bar = show_bar.then(|| self.render_bar(&p, cx));
        let more = self.more_open.then(|| self.render_more(&p, cx).into_any_element());
        div()
            .id("look-root")
            // a press in the preview while Space is held: letting Space go does not close it (issue 404)
            .capture_any_mouse_down(|_, _, _| rf_win::look::hook::pointer_in_preview())
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .text_color(p.text)
            .when(!overlay, |d| d.bg(p.window_bg))
            .when_some(cx.global::<LookSettings>().look_backdrop_color, |d, c| d.bg(rgb(c)))
            .child(selection.clone())
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, window, cx| v.pointer_moved(ev.position, window, cx)))
            .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, window, cx| {
                let k = ev.keystroke.key.as_str();
                let m = &ev.keystroke.modifiers;
                if m.control || m.alt || m.shift || m.platform {
                    let ctrl = m.control && !m.alt && !m.shift && !m.platform;
                    if ctrl && k == "a" && v.viewer.name() == "email" {
                        selection.select_document("dl-email-body".into(), window);
                    } else if ctrl && k == "a" && matches!(v.viewer.name(), "markdown" | "document") {
                        selection.select_document(rf_ui::text::DOCUMENT.into(), window);
                    } else if v.viewer.on_key(k, m, window, cx) {
                        if ctrl && k == "a" { selection.clear(window); }
                        cx.notify();
                    } else if k == "w" && m.control && !m.alt && !m.shift && !m.platform {
                        // Ctrl+W closes what is being looked at, as in a browser or an image viewer (issue 2292)
                        window.remove_window();
                    } else if ctrl && matches!(k, "c" | "insert") {
                        selection.copy(cx);
                    }
                    return;
                }
                match k {
                    "escape" | "space" => window.remove_window(),
                    "enter" => {
                        v.open_file();
                        window.remove_window();
                    }
                    "f11" => window.toggle_fullscreen(),
                    "f5" => v.reload(window, cx),
                    // The previous and the next item of the list the preview was opened from (issue 42: "the left and right arrow keys
                    // do not work for navigating to the previous or next image"). Up and down too, as in the list itself. A viewer
                    // that uses a key of these itself (text scrolls with up and down) has it first.
                    "left" | "right" | "up" | "down" => {
                        if v.viewer.on_key(k, m, window, cx) {
                            cx.notify();
                        } else {
                            crate::look::app::step(matches!(k, "right" | "down"));
                        }
                    }
                    _ => {}
                }
            }))
            .map(|d| {
                if overlay {
                    // içerik tüm pencereyi kaplar, çubuk üstünde
                    // A press on the bar is not also a press on the content under it (the pin button paused the video). The bar takes
                    // the mouse by OCCLUDING the content, not by stopping the press: a press on the bar's drag area reaches Windows as
                    // a press on a caption only when nobody stopped it (the toolkit answers the message itself otherwise), and with
                    // the press stopped the window of a picture or a video could not be moved by its bar.
                    // (When the bar comes and goes is `pointer_moved` and `watch_bar`.)
                    d.child(div().absolute().inset_0().child(content)).when_some(bar, |d, bar| d.child(div().absolute().top_0().left_0().right_0().occlude().child(bar)))
                } else {
                    d.child(
                        v_flex()
                            .size_full()
                            .when_some(bar, |d, bar| d.child(bar))
                            .child(div().flex_1().min_h_0().child(content)),
                    )
                }
            })
            .when_some(more, |d, m| d.child(m))
            // (a question asked over this window, such as whether a document's link to a program should open)
            .children(crate::prompt::current(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{BAR_AWAY_LOOKS, BarAway, OpenerWatch, opener_watch_step, should_reload, size_changes};

    #[test]
    fn the_bar_goes_after_the_pointer_was_away_a_few_looks_in_a_row() {
        let mut a = BarAway::default();
        assert!(!a.hide_now(true, false), "over the bar: it stays");
        for _ in 1..BAR_AWAY_LOOKS {
            assert!(!a.hide_now(false, false), "away for a moment: not yet");
        }
        assert!(a.hide_now(false, false), "away long enough");
        // a pointer that slips under the bar and comes back starts the count again
        let mut b = BarAway::default();
        assert!(!b.hide_now(false, false));
        assert!(!b.hide_now(true, false));
        for _ in 1..BAR_AWAY_LOOKS {
            assert!(!b.hide_now(false, false));
        }
        assert!(b.hide_now(false, false));
        // the bar's menu is open: the pointer is in the menu, and the bar stays however long
        let mut c = BarAway::default();
        for _ in 0..20 {
            assert!(!c.hide_now(false, true));
        }
        assert!(!c.hide_now(false, false), "the menu closed just now: the count starts here");
    }

    #[test]
    fn a_new_picture_size_is_seen_and_a_settling_frame_is_not() {
        assert!(size_changes((800.0, 600.0), (600.0, 800.0)), "the next picture is taller than it is wide");
        assert!(size_changes((800.0, 600.0), (800.0, 603.0)));
        assert!(!size_changes((800.0, 600.0), (802.0, 598.0)), "the window settling on the size it was asked for");
        assert!(!size_changes((800.0, 600.0), (800.0, 600.0)));
    }

    #[test]
    fn deleted_or_restored_file_always_reloads() {
        // dosya silindi: ayar kapalı olsa da Bilgi kartına geçilir
        assert!(should_reload(false, true, false, true));
        // geri geldi
        assert!(should_reload(false, false, true, true));
        // içerik değişti: yalnız otomatik yeniden yükleme açıksa
        assert!(!should_reload(false, true, true, true));
        assert!(should_reload(true, true, true, true));
        // klasörde başka bir dosya değişti
        assert!(!should_reload(true, true, true, false));
    }

    #[test]
    fn opener_watcher_hands_off_after_activation_and_closes_if_unactivated_window_loses_opener() {
        // Preview never activated; opener still in front -> keep watching.
        assert_eq!(opener_watch_step(10, 20, 10, false, false, true), OpenerWatch::KeepWatching);
        // Another app came forward while preview never got focus -> close it (issue 4445 / 235).
        assert_eq!(opener_watch_step(30, 20, 10, false, false, true), OpenerWatch::Close);
        // Pinned or close-on-lost-focus off -> never close.
        assert_eq!(opener_watch_step(30, 20, 10, false, true, true), OpenerWatch::KeepWatching);
        assert_eq!(opener_watch_step(30, 20, 10, false, false, false), OpenerWatch::KeepWatching);
        // Preview became foreground (front == hwnd) or was already active once -> hand off to observe_window_activation.
        assert_eq!(opener_watch_step(20, 20, 10, false, false, true), OpenerWatch::HandOff);
        assert_eq!(opener_watch_step(30, 20, 10, true, false, true), OpenerWatch::HandOff);
    }
}
