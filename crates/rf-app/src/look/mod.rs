//! Hızlı Bakış (QuickLook): Boşluk ile açılan önizleme penceresi ve pencere yöneticisi.

pub mod app;
pub mod config;
pub mod geometry;
pub mod ipc;
pub mod trace;
pub mod lyrics;
pub mod stream;
pub mod system;
pub mod viewer;
pub mod viewers;
pub mod window;

use std::path::PathBuf;

use gpui::*;

use crate::look::config::LookSettings;
use crate::settings::LookBackdrop;
use geometry::Rect;
use window::LookWindow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShowOpts {
    pub topmost: bool,
    pub pin: bool,
}

/// Önizleme pencereleri: sabitlenmemiş tek bir etkin pencere ve sabitlenmişler.
#[derive(Default)]
pub struct LookManager {
    active: Option<WindowHandle<LookWindow>>,
    pinned: Vec<WindowHandle<LookWindow>>,
    /// Küçük resim/simge önbelleği (önizleme pencereleri paylaşır).
    images: Option<Entity<crate::image_cache::ImageCache>>,
}

impl Global for LookManager {}


fn rect(r: [f32; 4]) -> Rect {
    Rect { x: r[0], y: r[1], w: r[2], h: r[3] }
}

fn backdrop(s: &LookSettings) -> WindowBackgroundAppearance {
    // (opaque with "ClearType text" while rustyfiles' material is Solid)
    crate::theme::cleartype_material(match s.look_backdrop {
        LookBackdrop::Mica => WindowBackgroundAppearance::MicaBackdrop,
        LookBackdrop::Acrylic => WindowBackgroundAppearance::Blurred,
        LookBackdrop::Tabbed => WindowBackgroundAppearance::MicaAltBackdrop,
        LookBackdrop::None => WindowBackgroundAppearance::Opaque,
    })
}

/// The path in the platform's own separators. Windows: the shell's APIs cannot parse `C:/a/b` (properties and thumbnails came
/// back empty), so `/` becomes `\`. Elsewhere `\` is a letter of a name and `/` the separator: turning them made every file
/// "not found" on Linux (issue 2).
fn native(path: PathBuf) -> PathBuf {
    if cfg!(windows) { PathBuf::from(path.to_string_lossy().replace('/', "\\")) } else { path }
}

impl LookManager {
    fn global(cx: &mut App) -> &mut LookManager {
        cx.default_global::<LookManager>()
    }

    pub fn images(cx: &mut App) -> Entity<crate::image_cache::ImageCache> {
        if let Some(i) = &Self::global(cx).images {
            return i.clone();
        }
        let i = cx.new(crate::image_cache::ImageCache::new);
        Self::global(cx).images = Some(i.clone());
        i
    }

    /// Etkin pencere hâlâ açıksa onu günceller; kapanmışsa unutur.
    fn with_active<R>(cx: &mut App, f: impl FnOnce(&mut LookWindow, &mut Window, &mut Context<LookWindow>) -> R) -> Option<R> {
        let h = Self::global(cx).active?;
        match h.update(cx, f) {
            Ok(r) => Some(r),
            Err(_) => {
                Self::global(cx).active = None;
                Self::report_windows(cx);
                None
            }
        }
    }

    /// Kancaya kendi pencerelerimizi bildirir (öndeyken tuşlar geçerli olsun).
    fn report_windows(cx: &mut App) {
        let m = Self::global(cx);
        let handles: Vec<_> = m.active.iter().chain(m.pinned.iter()).copied().collect();
        let mut hwnds = Vec::new();
        let mut alive = Vec::new();
        for h in handles {
            if let Ok(hw) = h.read_with(cx, |v, _| v.hwnd) {
                hwnds.push(hw);
                alive.push(h);
            }
        }
        let m = Self::global(cx);
        m.pinned.retain(|h| alive.contains(h));
        if m.active.is_some_and(|h| !alive.contains(&h)) {
            m.active = None;
        }
        rf_win::look::hook::set_own_windows(hwnds);
    }

    pub fn show(path: PathBuf, opts: ShowOpts, cx: &mut App) {
        trace::start();
        let path = native(path);
        let focus_on_open = cx.global::<LookSettings>().look_focus_on_open;
        if opts.pin {
            Self::pin_current(cx);
        } else if Self::with_active(cx, |v, w, cx| {
            v.set_path(path.clone(), w, cx);
            if focus_on_open {
                w.activate_window();
            }
            if opts.topmost {
                v.set_topmost(true, cx);
            } else if !v.topmost {
                // Space asked for this preview again while it sat behind the main window or minimized (issues 3030, 4764): in front again
                rf_win::look::win::raise_without_focus(v.hwnd);
            } else if rf_win::window::is_minimized(v.hwnd) {
                // A topmost preview that was minimized still needs restoring before keeping its topmost band (issue 4764).
                rf_win::look::win::raise_without_focus(v.hwnd);
                rf_win::look::win::set_topmost(v.hwnd, true);
            }
        })
        .is_some()
        {
            return;
        }
        Self::open(path, opts, None, cx);
        if opts.pin {
            Self::pin_current(cx);
        }
    }

    /// `other`: a second file, compared with `path` (see [`LookManager::compare`]).
    fn open(path: PathBuf, opts: ShowOpts, other: Option<PathBuf>, cx: &mut App) {
        let s = cx.global::<LookSettings>().clone();
        let work = rect(rf_win::look::win::work_area_at_cursor());
        // a file in a slow place (a network drive) opens off the UI thread, in the window (two compared files always do)
        let slow = other.is_none() && rf_win::drives::slow_to_read(&path);
        let (viewer, prepared): (Box<dyn viewer::Viewer>, _) = match &other {
            Some(o) => viewers::compare::open(&path, o, cx),
            None if slow => (Box::new(window::Opening), window::Opening::prepared(&path)),
            None => window::prepare_viewer(&path, cx),
        };
        let size = geometry::fit(prepared.preferred, work, prepared.fit_ratio);
        let r = geometry::first_rect(size, work);
        let topmost = opts.topmost || s.look_topmost;
        // imlecin monitörü: GPUI koordinatları o monitörün ölçeğiyle çevirsin (çok monitörlü, farklı DPI)
        let display_id = cx
            .displays()
            .into_iter()
            .find(|d| {
                let b = d.visible_bounds();
                (f32::from(b.origin.x) - work.x).abs() < 2.0 && (f32::from(b.origin.y) - work.y).abs() < 2.0
            })
            .map(|d| d.id());
        let options = gpui::WindowOptions {
            display_id,
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(r.x), px(r.y)), size: gpui::size(px(r.w), px(r.h)) })),
            window_min_size: Some(gpui::size(px(320.), px(180.))),
            window_background: backdrop(&s),
            focus: s.look_focus_on_open,
            ..rf_ui::title_bar::window_options()
        };
        // (a name of its own on Linux: the compositor's rules can float the preview instead of tiling it beside the list, issue 2)
        #[cfg(target_os = "linux")]
        let options = gpui::WindowOptions { app_id: Some("com.rustyfiles.directlook".into()), ..options };
        let show_in_taskbar = s.look_show_in_taskbar;
        match cx.open_window_sync(options, move |window, cx| {
            let hwnd = window::hwnd_of(window);
            rf_win::look::win::set_show_in_taskbar(hwnd, show_in_taskbar);
            if topmost {
                rf_win::look::win::set_topmost(hwnd, true);
            }
            cx.new(|cx| {
                let mut w = LookWindow::new(path, topmost, viewer, prepared, window, cx);
                w.other = other;
                w
            })
        }) {
            Ok(h) => {
                if s.look_focus_on_open {
                    // ShowWindow(SW_SHOW) alone may not activate a window opened by a background
                    // process; activate_window() presents, shows, and calls SetForegroundWindow
                    // (issue 4445).
                    let _ = h.update(cx, |_, window, _| window.activate_window());
                }
                // Not kept on top: in front of the window it was opened from all the same and without taking the keyboard from
                // the list (issues 1197 and 3030). With focus on open Windows can still refuse the foreground to this process
                // and leave the preview behind the main window. Raised at once and again after the first frame since a covered
                // window may not draw that frame until it is seen.
                if !topmost {
                    let _ = h.update(cx, |v, window, _| {
                        let hwnd = v.hwnd;
                        rf_win::look::win::raise_without_focus(hwnd);
                        window.on_next_frame(move |_, _| rf_win::look::win::raise_without_focus(hwnd));
                    });
                }
                Self::global(cx).active = Some(h);
                Self::report_windows(cx);
                if slow {
                    let _ = h.update(cx, |v, window, cx| v.load_in_background(true, window, cx));
                }
            }
            Err(e) => log::error!("look window: {e:#}"),
        }
    }

    /// Two files side by side (Space on two selected files in rustyfiles): in the open window,
    /// else in a new one.
    pub fn compare(left: PathBuf, right: PathBuf, cx: &mut App) {
        trace::start();
        let (left, right) = (native(left), native(right));
        let focus_on_open = cx.global::<LookSettings>().look_focus_on_open;
        if Self::with_active(cx, |v, w, cx| {
            v.set_pair(left.clone(), right.clone(), w, cx);
            if focus_on_open {
                w.activate_window();
            }
            if !v.topmost {
                rf_win::look::win::raise_without_focus(v.hwnd);
            }
        })
        .is_some()
        {
            return;
        }
        Self::open(left, ShowOpts::default(), Some(right), cx);
    }

    pub fn close(cx: &mut App) {
        Self::with_active(cx, |_, w, _| w.remove_window());
        Self::global(cx).active = None;
        Self::report_windows(cx);
    }

    /// Windows is about to eject drive `letter`: the previews of files on it close (the file, its folder's watch and the decoders
    /// are handles on the drive), the pinned ones too (issue 4225).
    pub fn release_drive(letter: char, cx: &mut App) {
        if Self::current_path(cx).is_some_and(|p| crate::workspace::on_drive(&p, letter)) {
            Self::close(cx);
        }
        let pinned = std::mem::take(&mut Self::global(cx).pinned);
        let mut kept = Vec::new();
        for h in pinned {
            let gone = h.update(cx, |v, w, _| crate::workspace::on_drive(&v.path, letter).then(|| w.remove_window())).ok().flatten().is_some();
            if !gone {
                kept.push(h);
            }
        }
        Self::global(cx).pinned = kept;
        Self::report_windows(cx);
    }

    pub fn reload(cx: &mut App) {
        Self::with_active(cx, |v, w, cx| v.reload(w, cx));
    }

    pub fn fullscreen(cx: &mut App) {
        Self::with_active(cx, |_, w, _| w.toggle_fullscreen());
    }

    /// Seçim değişti: açık pencere yeni dosyayı gösterir.
    pub fn switch(path: PathBuf, cx: &mut App) {
        let path = native(path);
        if Self::current_path(cx).as_ref() == Some(&path) {
            return;
        }
        Self::with_active(cx, |v, w, cx| v.set_path(path, w, cx));
    }

    pub fn run_and_close(cx: &mut App) {
        if let Some(p) = Self::current_path(cx) {
            rf_win::sta::run(move |_| {
                crate::open_rules_page::follow_file();
                if let Err(e) = rf_win::openrules::open(&p) {
                    log::warn!("look run: {e:#}");
                }
            });
        }
        Self::close(cx);
    }

    /// Etkin pencereyi sabitler: açık kalır, bir sonraki önizleme yeni pencere açar.
    pub fn pin_current(cx: &mut App) {
        let Some(h) = Self::global(cx).active.take() else { return };
        if h
            .update(cx, |v, _, cx| {
                v.pinned = true;
                cx.notify();
            })
            .is_ok()
        {
            Self::global(cx).pinned.push(h);
        }
        Self::report_windows(cx);
    }

    /// Toggles one window's pin: the active window becomes pinned (it stays on screen and the
    /// next preview opens a new window); a pinned window becomes the active one again, so the
    /// next preview reuses it instead of opening another (issue 2381: clicking the pin button
    /// on an already-pinned preview did nothing, because pinning only ever took the active
    /// window, and a pinned window is by then no longer the active one).
    pub fn toggle_pin(handle: AnyWindowHandle, cx: &mut App) {
        let Some(h) = handle.downcast::<LookWindow>() else { return };
        // one borrow of the manager for both slots `toggle_membership` moves between
        let m = Self::global(cx);
        if matches!(
            toggle_membership(&mut m.active, &mut m.pinned, h, |h: &WindowHandle<LookWindow>| h.window_id()),
            Toggle::Untracked
        ) {
            return;
        }
        // every tracked window's flag follows its slot: the toggled one, and the one the
        // active slot held a moment ago if unpinning pinned it in the toggled one's place
        let actives: Vec<_> = Self::global(cx).active.iter().copied().collect();
        let pinneds: Vec<_> = Self::global(cx).pinned.iter().copied().collect();
        for h in actives {
            let _ = h.update(cx, |v, _, cx| {
                v.pinned = false;
                cx.notify();
            });
        }
        for h in pinneds {
            let _ = h.update(cx, |v, _, cx| {
                v.pinned = true;
                cx.notify();
            });
        }
        Self::report_windows(cx);
    }

    pub fn is_visible(cx: &mut App) -> bool {
        Self::with_active(cx, |_, _, _| ()).is_some()
    }

    /// Decides whether Space should open, raise (minimized or behind an overlapping foreground
    /// window), or close the active preview (issue 4764: switching away and back left the preview
    /// under the main window, and the first Space closed the unseen preview instead of bringing it
    /// back). A preview behind the foreground window but beside it (non-overlapping) stays visible
    /// and closes as before.
    pub fn toggle_action_for(cx: &mut App) -> ToggleAction {
        let Some(hwnd) = Self::with_active(cx, |v, _, _| v.hwnd) else {
            return ToggleAction::Open;
        };
        let minimized = rf_win::window::is_minimized(hwnd);
        if minimized {
            return toggle_action(true, true, false, None, None, None);
        }
        let front = rf_win::window::foreground();
        let is_foreground = front == 0 || front == hwnd;
        let above_foreground = if is_foreground { None } else { rf_win::window::is_above(hwnd, front) };
        let (preview_rect, front_rect) = if above_foreground == Some(false) {
            (rf_win::window::rect_of(hwnd), rf_win::window::rect_of(front))
        } else {
            (None, None)
        };
        toggle_action(true, false, is_foreground, above_foreground, preview_rect, front_rect)
    }

    pub fn current_path(cx: &mut App) -> Option<PathBuf> {
        Self::with_active(cx, |v, _, _| v.path.clone())
    }
}

/// What a Space toggle does for the active DirectLook preview (issue 4764).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleAction {
    /// No preview is open: open one for the requested file.
    Open,
    /// An open preview is minimized or lies behind an overlapping foreground window: bring it back.
    Raise,
    /// An open preview is visible (in front, or behind but beside the foreground window): close it.
    Close,
}

/// Pure decision for [`LookManager::toggle_action_for`].
fn toggle_action(
    open: bool,
    minimized: bool,
    is_foreground: bool,
    above_foreground: Option<bool>,
    preview_rect: Option<[i32; 4]>,
    front_rect: Option<[i32; 4]>,
) -> ToggleAction {
    if !open {
        return ToggleAction::Open;
    }
    if minimized {
        return ToggleAction::Raise;
    }
    if !is_foreground && above_foreground == Some(false) {
        if let (Some(a), Some(b)) = (preview_rect, front_rect) {
            if rects_overlap(a, b) {
                return ToggleAction::Raise;
            }
        }
    }
    ToggleAction::Close
}

/// What a pin toggle did to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    /// It was the active window; it is pinned now.
    Pinned,
    /// It was pinned; it is the active window now.
    Unpinned,
    /// The manager does not track this window; nothing changed.
    Untracked,
}

/// Whether two screen rectangles `[left, top, right, bottom]` share any area. Touching edges do not count.
fn rects_overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Moves `handle` between the active slot and the pinned list: the active window becomes
/// pinned, a pinned window becomes active again (the window that held the active slot by
/// then is pinned in its place, so no live preview is ever dropped from tracking — issue
/// 2381). `id_of` reads a window's identity off its handle, which keeps this testable with
/// plain values.
fn toggle_membership<H, I>(active: &mut Option<H>, pinned: &mut Vec<H>, handle: H, id_of: impl Fn(&H) -> I) -> Toggle
where
    H: Copy + PartialEq,
    I: PartialEq,
{
    let id = id_of(&handle);
    if let Some(pos) = pinned.iter().position(|h| id_of(h) == id) {
        pinned.remove(pos);
        // the slot's current holder is pinned in its place, unless it is this same window
        if let Some(old) = active.take() {
            if id_of(&old) != id {
                pinned.push(old);
            }
        }
        *active = Some(handle);
        return Toggle::Unpinned;
    }
    if active.is_some_and(|h| id_of(&h) == id) {
        pinned.push(handle);
        *active = None;
        return Toggle::Pinned;
    }
    Toggle::Untracked
}

#[cfg(test)]
mod tests {
    use super::{Toggle, ToggleAction, rects_overlap, toggle_action, toggle_membership};

    fn id(n: &u64) -> u64 {
        *n
    }

    #[test]
    fn pinning_twice_unpins_the_same_window() {
        // issue 2381: pin, then click the pin button again on the pinned preview
        let (mut active, mut pinned) = (Some(1u64), Vec::new());
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Pinned);
        assert_eq!((active, pinned.as_slice()), (None, [1].as_slice()));
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Unpinned);
        assert_eq!((active, pinned.as_slice()), (Some(1), [].as_slice()));
    }

    #[test]
    fn unpinning_a_pinned_window_pins_the_active_one_in_its_place() {
        let (mut active, mut pinned) = (Some(2u64), vec![1u64]);
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Unpinned);
        assert_eq!((active, pinned.as_slice()), (Some(1), [2].as_slice()));
    }

    #[test]
    fn a_window_the_manager_does_not_track_changes_nothing() {
        let (mut active, mut pinned) = (Some(2u64), vec![1u64]);
        assert_eq!(toggle_membership(&mut active, &mut pinned, 9, id), Toggle::Untracked);
        assert_eq!((active, pinned.as_slice()), (Some(2), [1].as_slice()));
    }

    #[test]
    fn rectangles_overlap_only_when_they_share_area() {
        // issue 4764: a preview under the foreground window counts as covered only where they share area
        assert!(rects_overlap([0, 0, 100, 100], [50, 50, 150, 150]));
        assert!(rects_overlap([0, 0, 200, 200], [50, 50, 60, 60]));
        assert!(!rects_overlap([0, 0, 100, 100], [100, 0, 200, 100]));
        assert!(!rects_overlap([0, 0, 100, 100], [0, 100, 100, 200]));
        assert!(!rects_overlap([0, 0, 100, 100], [200, 200, 300, 300]));
    }

    #[test]
    fn toggle_raises_covered_or_minimized_preview_and_closes_visible_one() {
        let front = Some([0, 0, 1200, 800]);
        let overlapping = Some([100, 100, 600, 500]);
        let beside = Some([1200, 100, 1700, 500]);
        let offscreen = Some([-32000, -32000, -31840, -31972]);

        assert_eq!(toggle_action(false, false, false, None, None, None), ToggleAction::Open);
        // Minimized preview raises even though Windows reports an off-screen non-overlapping rect
        assert_eq!(toggle_action(true, true, false, Some(false), offscreen, front), ToggleAction::Raise);
        assert_eq!(toggle_action(true, true, true, None, offscreen, front), ToggleAction::Raise);
        // Behind and overlapping the foreground window -> raise
        assert_eq!(toggle_action(true, false, false, Some(false), overlapping, front), ToggleAction::Raise);
        // Behind the foreground window but beside it (no overlap) -> still visible, so close
        assert_eq!(toggle_action(true, false, false, Some(false), beside, front), ToggleAction::Close);
        // On top of or equal to the foreground window -> visible, so close
        assert_eq!(toggle_action(true, false, false, Some(true), overlapping, front), ToggleAction::Close);
        assert_eq!(toggle_action(true, false, true, None, overlapping, front), ToggleAction::Close);
        assert_eq!(toggle_action(true, false, false, None, overlapping, front), ToggleAction::Close);
    }
}
