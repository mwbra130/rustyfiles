//! A main window that cannot be drawn on Wayland is opened through Xwayland instead.
//!
//! With no Vulkan driver installed, wgpu falls back to OpenGL, and on Wayland its OpenGL backend finds no EGL configuration it
//! accepts: it asks for ones that can also make pbuffers, and Mesa's Wayland displays offer window ones only (wgpu issue 11459).
//! The window then failed to open, and rustyfiles went on running with no window at all. The X server of the same session
//! (Xwayland) gives OpenGL the configuration it asks for, so the program switches to it once and opens the window there.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, GraphicalEnvironment, WindowBounds, WindowingRequest};

use crate::workspace::WindowStart;

/// The switch is tried once a run: a window that fails on X11 too is not answered by switching again.
static TRIED: AtomicBool = AtomicBool::new(false);
/// From the switch being asked for until the window it opens.
static SWITCHING: AtomicBool = AtomicBool::new(false);

/// True while a window that failed on Wayland is on its way through Xwayland.
pub(crate) fn switching() -> bool {
    SWITCHING.load(Ordering::Relaxed)
}

/// After a main window failed to open: when the program is on Wayland and the session has an X server, switches to that server and
/// opens the window there. True when the window is on its way.
pub(crate) fn open_on_x11(start: WindowStart, bounds: Option<WindowBounds>, cx: &mut App) -> bool {
    let Some(wayland) = cx.graphical_environment() else { return false };
    let Some(x11) = x11_of(&wayland) else { return false };
    // (GPUI does not leave a display server while a window of it is open)
    if !cx.windows().is_empty() || TRIED.swap(true, Ordering::Relaxed) {
        return false;
    }
    log::warn!("the window could not be drawn on Wayland: opening it through Xwayland ({:?})", x11.x11_display);
    SWITCHING.store(true, Ordering::Relaxed);
    cx.spawn(async move |cx| {
        let switched = match cx.update(|cx| cx.request_windowing(WindowingRequest::Headless)).await {
            Ok(()) => {
                let on_x11 = cx.update(|cx| cx.request_windowing(WindowingRequest::Windowed(x11))).await;
                // (left headless, every later window would draw nothing: back to Wayland, where at least the old error shows)
                if on_x11.is_err() {
                    let _ = cx.update(|cx| cx.request_windowing(WindowingRequest::Windowed(wayland))).await;
                }
                on_x11
            }
            Err(e) => Err(e),
        };
        SWITCHING.store(false, Ordering::Relaxed);
        match switched {
            Ok(()) => {
                cx.update(|cx| crate::open_main_window_handle(start, None, bounds, cx));
            }
            Err(e) => log::error!("switching to Xwayland: {e:#}"),
        }
    })
    .detach();
    true
}

/// The environment of the session's X server, when `env` is a Wayland session that has one.
fn x11_of(env: &GraphicalEnvironment) -> Option<GraphicalEnvironment> {
    let set = |v: &Option<std::ffi::OsString>| v.as_ref().is_some_and(|v| !v.is_empty());
    if !set(&env.wayland_display) || !set(&env.x11_display) {
        return None;
    }
    let mut x11 = env.clone();
    x11.wayland_display = None;
    Some(x11)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(wayland: Option<&str>, x11: Option<&str>) -> GraphicalEnvironment {
        GraphicalEnvironment {
            wayland_display: wayland.map(Into::into),
            x11_display: x11.map(Into::into),
            xdg_runtime_dir: Some("/run/user/1000".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_wayland_session_with_xwayland_gives_its_x_server() {
        let x11 = x11_of(&env(Some("wayland-0"), Some(":0"))).unwrap();
        assert_eq!(x11.wayland_display, None);
        assert_eq!(x11.x11_display.as_deref(), Some(std::ffi::OsStr::new(":0")));
        assert_eq!(x11.xdg_runtime_dir.as_deref(), Some(std::ffi::OsStr::new("/run/user/1000")));
    }

    #[test]
    fn no_switch_without_both_servers() {
        // already on X11, a Wayland session without Xwayland, and variables that are set but empty
        assert!(x11_of(&env(None, Some(":0"))).is_none());
        assert!(x11_of(&env(Some("wayland-0"), None)).is_none());
        assert!(x11_of(&env(Some("wayland-0"), Some(""))).is_none());
        assert!(x11_of(&env(Some(""), Some(":0"))).is_none());
    }
}
