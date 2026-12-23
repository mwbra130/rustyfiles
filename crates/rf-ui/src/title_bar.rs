//! Window captions. The OS owns the Windows move loop, snap menu and button presses.

use gpui::{AnyElement, App, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels,
    RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, TitlebarOptions,
    Window, WindowButton, WindowButtonLayout, WindowControlArea, WindowControls, WindowOptions,
    point, rgb, transparent_black};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use gpui::MouseButton;

use crate::{Icon, IconName, h_flex, tokens::{BORDER, caption, space, window as colors}};

/// Also used by windows that supply their own content in the frame.
pub fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            appears_transparent: true,
            traffic_light_position: Some(point(caption::LIGHT_OFFSET, caption::LIGHT_OFFSET)),
            title: None,
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
pub struct Labels {
    pub minimize: &'static str,
    pub maximize: &'static str,
    pub restore: &'static str,
    pub close: &'static str,
}

#[derive(Clone, Copy)]
pub enum Surface {
    Window { background: Hsla, text: Hsla, hover: Hsla, pressed: Hsla },
    /// White on a dark wash even in a light window (issue 2535).
    Overlay,
}

#[derive(IntoElement)]
pub struct TitleBar {
    pub surface: Surface,
    pub labels: Labels,
    pub height: Pixels,
    pub content: AnyElement,
}

const STANDARD: WindowButtonLayout = WindowButtonLayout {
    left: [None; gpui::MAX_BUTTONS_PER_SIDE],
    right: [Some(WindowButton::Minimize), Some(WindowButton::Maximize), Some(WindowButton::Close)],
};

fn layout(window: &Window, cx: &App) -> Option<WindowButtonLayout> {
    if cfg!(target_os = "macos") {
        None
    } else if cfg!(target_os = "linux") {
        // A server-decorated window already has a full set of buttons.
        matches!(window.window_decorations(), gpui::Decorations::Client { .. })
            .then(|| cx.button_layout().unwrap_or(STANDARD))
    } else {
        Some(STANDARD)
    }
}

fn visible(group: [Option<WindowButton>; gpui::MAX_BUTTONS_PER_SIDE], controls: WindowControls)
    -> impl Iterator<Item = WindowButton>
{
    group.into_iter().flatten().filter(move |button| match button {
        WindowButton::Minimize => controls.minimize,
        WindowButton::Maximize => controls.maximize,
        WindowButton::Close => true,
    })
}

impl Labels {
    fn control(self, button: WindowButton, maximized: bool) -> (WindowControlArea, IconName, &'static str) {
        use WindowButton::*;
        match button {
            Minimize => (WindowControlArea::Min, IconName::WindowMinimize, self.minimize),
            Maximize if maximized => (WindowControlArea::Max, IconName::WindowRestore, self.restore),
            Maximize => (WindowControlArea::Max, IconName::WindowMaximize, self.maximize),
            Close => (WindowControlArea::Close, IconName::WindowClose, self.close),
        }
    }
}

impl Surface {
    fn drag_inset(self, start: Pixels, fullscreen: bool, rem: Pixels) -> Pixels {
        if fullscreen && matches!(self, Self::Window { .. }) { start + space::MD.to_pixels(rem) } else { start }
    }

    fn button(self, button: WindowButton, labels: Labels, maximized: bool, side: Pixels) -> Stateful<Div> {
        let (area, icon, name) = labels.control(button, maximized);
        let control = h_flex().id(button.id()).role(Role::Button)
            .aria_label(SharedString::new_static(name))
            .w(caption::BUTTON).h_full().flex_shrink_0().justify_center()
            .window_control_area(area);
        let icon = Icon::new(icon).size(side);
        let control = if button == WindowButton::Close {
            use std::sync::LazyLock;
            static CLOSE: LazyLock<(Hsla, Hsla)> = LazyLock::new(|| {
                (rgb(colors::CLOSE_HOVER).into(), rgb(colors::CLOSE_PRESSED).into())
            });
            let (hover, pressed) = *CLOSE;
            control.hover(|s| s.bg(hover).text_color(colors::CLOSE_ICON))
                .active(|s| s.bg(pressed).text_color(colors::CLOSE_ICON))
                .child(icon)
        } else {
            let (hover, pressed, ink) = match self {
                Self::Window { text, hover, pressed, .. } => (hover, pressed, text),
                Self::Overlay => (caption::OVERLAY_HOVER, caption::OVERLAY_PRESSED, gpui::white()),
            };
            control.hover(|s| s.bg(hover)).active(|s| s.bg(pressed)).child(icon.text_color(ink))
        };
        #[cfg(target_os = "linux")]
        let control = control
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                match button {
                    WindowButton::Minimize => window.minimize_window(),
                    WindowButton::Maximize => window.zoom_window(),
                    WindowButton::Close => window.remove_window(),
                }
            });
        control
    }
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let rem = window.rem_size();
        let (background, text, side) = match self.surface {
            Surface::Window { background, text, .. } => (background, text, caption::ICON.to_pixels(rem)),
            Surface::Overlay => (caption::OVERLAY, gpui::white(), caption::OVERLAY_ICON),
        };
        let layout = layout(window, cx);
        let mut controls = window.window_controls();
        controls.minimize &= window.is_minimizable();
        controls.maximize &= window.is_resizable();
        let maximized = window.is_maximized();
        let buttons = |group| {
            visible(group, controls).map(move |b| self.surface.button(b, self.labels, maximized, side))
        };
        // GPUI mirrors the entire row, including the inset and the button order.
        let mut bar = h_flex().id("title-bar").w_full().flex_shrink_0().h(self.height)
            .bg(background).text_color(text);
        if matches!(self.surface, Surface::Window { .. }) {
            // The tabs sit against the bottom stroke, even over a clear material.
            bar = bar.border_b(BORDER).border_color(transparent_black());
        }
        // Keep the empty leading strip draggable on Windows. Linux may put
        // controls before the drag area and traffic lights stay physically left.
        let mut start = caption::START;
        if cfg!(target_os = "macos") {
            bar = if window.is_layout_rtl() { bar.pr(caption::TRAFFIC_LIGHTS) } else { bar.pl(caption::TRAFFIC_LIGHTS) };
            start = Pixels::ZERO;
        } else if cfg!(target_os = "linux") {
            bar = bar.pl(start);
            start = Pixels::ZERO;
        }
        let drag = h_flex().id("bar").h_full().flex_1().min_w_0()
            .pl(self.surface.drag_inset(start, window.is_fullscreen(), rem))
            .window_control_area(WindowControlArea::Drag);
        if let Some(layout) = layout {
            bar = bar.children(buttons(layout.left));
        }
        #[cfg(target_os = "linux")]
        let drag = if layout.is_some() && controls.window_menu {
            drag.on_mouse_down(MouseButton::Right, |event, window, _| window.show_window_menu(event.position))
        } else {
            drag
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut bar = movable(bar, window, cx);
        bar = bar.child(drag.child(self.content));
        if let Some(layout) = layout {
            bar = bar.children(buttons(layout.right));
        }
        bar
    }
}

// Only client-managed moves need a remembered press. A child that took the
// press must keep its click even if the pointer travels a few pixels.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn movable(drag: Stateful<Div>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    struct Press {
        armed: bool,
        #[cfg(target_os = "linux")]
        _layout: gpui::Subscription,
    }
    let press = window.use_state(cx, |_window, _| Press {
        armed: false,
        #[cfg(target_os = "linux")]
        _layout: _window.observe_button_layout_changed(|window, _| window.refresh()),
    });
    drag.on_mouse_down_out(window.listener_for(&press, |press, _, _, _| press.armed = false))
        .on_mouse_down(MouseButton::Left, window.listener_for(&press, |press, _, window, _| {
            press.armed = !window.default_prevented();
        }))
        .on_mouse_up(MouseButton::Left, window.listener_for(&press, |press, _, _, _| press.armed = false))
        .on_mouse_move(window.listener_for(&press, |press, event: &gpui::MouseMoveEvent, window, cx| {
            if std::mem::take(&mut press.armed) && event.pressed_button == Some(MouseButton::Left) {
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        }))
        .on_click(|event, window, _| {
            if event.click_count() == 2 {
                #[cfg(target_os = "linux")]
                window.zoom_window();
                #[cfg(target_os = "macos")]
                window.titlebar_double_click();
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{WindowButton::*, px};

    #[test]
    fn the_platform_still_owns_the_frame() {
        let options = window_options();
        assert!(options.app_owns_titlebar_drag);
        let title = options.titlebar.unwrap();
        assert!(title.appears_transparent);
        assert_eq!(title.traffic_light_position, Some(point(px(9.), px(9.))));
    }

    #[test]
    fn unsupported_buttons_leave_no_holes_or_change_of_order() {
        let mut controls = WindowControls::default();
        assert!(visible(STANDARD.left, controls).next().is_none());
        assert!(visible(STANDARD.right, controls).eq([Minimize, Maximize, Close]));
        controls.maximize = false;
        assert!(visible([Some(Close), Some(Maximize), Some(Minimize)], controls).eq([Close, Minimize]));
        controls.minimize = false;
        assert!(visible(STANDARD.right, controls).eq([Close]));
    }

    #[test]
    fn restore_changes_the_name_and_glyph_but_keeps_the_snap_target() {
        let names = Labels { minimize: "min", maximize: "max", restore: "restore", close: "close" };
        use WindowControlArea as Area;
        assert_eq!(names.control(Maximize, false), (Area::Max, IconName::WindowMaximize, "max"));
        assert_eq!(names.control(Maximize, true), (Area::Max, IconName::WindowRestore, "restore"));
        assert_eq!(names.control(Minimize, true), (Area::Min, IconName::WindowMinimize, "min"));
        assert_eq!(names.control(Close, false), (Area::Close, IconName::WindowClose, "close"));
    }

    #[test]
    fn fullscreen_inset_follows_text_size_and_leaves_media_in_place() {
        let clear = transparent_black();
        let surface = Surface::Window { background: clear, text: clear, hover: clear, pressed: clear };
        assert_eq!(surface.drag_inset(caption::START, false, px(16.)), px(12.));
        assert_eq!(surface.drag_inset(caption::START, true, px(16.)), px(24.));
        assert_eq!(surface.drag_inset(Pixels::ZERO, true, px(20.)), px(15.));
        assert_eq!(Surface::Overlay.drag_inset(caption::START, true, px(20.)), px(12.));
    }
}
