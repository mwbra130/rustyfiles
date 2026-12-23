//! Windows 11 style flyouts with arbitrary content (the "Layout" panel…): a borderless
//! Acrylic popup window under a toolbar button, as tall as its content, closed by clicking
//! elsewhere or Esc. Menus use `fluent_menu`; this is for panels with controls.
//!
//! Opened from a window that shows glass the flyout is drawn on glass itself (`glass_watch::PopupGlass`) and its controls take the
//! liquid look; until the glass runs, and for good if it fails, it paints a plain panel fill.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::look::Popup;
use rf_ui::v_flex;

use crate::glass_watch::{self, PopupGlass};
#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use crate::theme::Palette;

/// Builds the flyout content on every frame (so it always shows the current state).
pub type Body = Rc<dyn Fn(&Palette, &mut Window, &mut App) -> AnyElement>;

struct Host {
    window: Option<AnyWindowHandle>,
    key: &'static str,
    /// When a flyout closed itself (focus left): a click on its button right after is the
    /// click that closed it, not a request to reopen.
    closed: Option<(&'static str, Instant)>,
}
impl Global for Host {}

fn host(cx: &mut App) -> &mut Host {
    if !cx.has_global::<Host>() {
        cx.set_global(Host { window: None, key: "", closed: None });
    }
    cx.global_mut::<Host>()
}

/// Whether a flyout is open (toolbar buttons hide their tooltips meanwhile).
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.window.is_some())
}

/// Closes the open flyout, if any.
pub fn close(cx: &mut App) {
    if let Some(w) = host(cx).window.take() {
        gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
}

/// Opens (or, when the same one is open, closes) the flyout `key` under `pos` (owner window
/// coordinates, the flyout's top-left), `width` logical pixels wide.
pub fn toggle(key: &'static str, pos: Point<Pixels>, width: f32, body: Body, explorer_style: bool, owner: &mut Window, cx: &mut App) {
    let h = host(cx);
    if h.window.is_some() && h.key == key {
        close(cx);
        return;
    }
    if h.closed.is_some_and(|(k, t)| k == key && t.elapsed() < Duration::from_millis(350)) {
        h.closed = None;
        return;
    }
    close(cx);
    let vw = f32::from(owner.viewport_size().width);
    let x = f32::from(pos.x).min(vw - width - 8.).max(8.);
    let mut origin = owner.bounds().origin + point(px(x), pos.y);
    // and inside the owner's display: a window that reaches over onto the next monitor must not take its flyout there (issue 47)
    if let Some(area) = owner.display(cx).map(|d| d.bounds()) {
        let right = area.origin.x + area.size.width - px(width + 8.);
        origin.x = origin.x.min(right).max(area.origin.x + px(8.));
    }
    let palette = Palette::for_window(owner);
    let dark = palette.dark;
    let surface = crate::theme::popup(cx, palette.liquid, explorer_style);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(width), px(80.))))),
        display_id: crate::theme::popup_display(owner, cx),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: surface.background(true),
        ..Default::default()
    };
    // the app window keeps its active look (Mica, caption) while the flyout has focus
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = cx.open_window_sync(opts, move |w, cx| {
        let hwnd = crate::theme::style_popup(w, cx, dark, surface.glass());
        crate::glass::keep_out_of_capture(hwnd);
        cx.new(|cx| FlyoutView::new(key, width, body, surface, dark, w, cx))
    });
    match r {
        Ok(w) => {
            let h = host(cx);
            h.window = Some(w.into());
            h.key = key;
        }
        Err(e) => {
            gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
            log::warn!("flyout: {e:#}")
        }
    }
}

struct FlyoutView {
    key: &'static str,
    width: f32,
    body: Body,
    surface: Popup,
    focus: FocusHandle,
    /// The glass behind the flyout, in the liquid look.
    glass: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl FlyoutView {
    fn new(
        key: &'static str,
        width: f32,
        body: Body,
        surface: Popup,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // (not while a screenshot is being taken: see `fluent_menu::observe_lost`)
        let subs = vec![crate::fluent_menu::observe_lost(window, cx, |this: &mut Self, _, cx| {
            let key = this.key;
            cx.defer(move |cx| {
                let h = host(cx);
                if h.key == key && h.window.is_some() {
                    h.closed = Some((key, Instant::now()));
                    close(cx);
                }
            });
        })];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let glass = surface.glass().then(|| PopupGlass::start(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        Self { key, width, body, surface, focus, glass, _watch: watch, _subs: subs }
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let content = (self.body)(&p, window, cx);
        let vh = window.viewport_size().height;
        let width = self.width;
        self.surface.panel(v_flex(), p.border)
            .size_full()
            .bg(p.popup_fill(self.surface, self.glass.as_ref()))
            .track_focus(&self.focus)
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(cx.global::<rf_ui::Theme>().font_family.clone())
            .text_color(p.text)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    // Deferred: a window can't be removed while it is being updated.
                    cx.defer(close);
                }
            })
            .child(
                div().relative().w_full().child(content).child(
                    // the window follows the content's height
                    canvas(
                        move |b, window, _| {
                            let h = b.size.height.ceil();
                            if (f32::from(h) - f32::from(vh)).abs() > 1. {
                                window.on_next_frame(move |w, _| w.resize(size(px(width), h)));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
            )
    }
}
