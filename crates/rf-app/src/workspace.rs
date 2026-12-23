//! Window chrome: title bar with tabs, toolbar (nav + breadcrumb/address + search),
//! sidebar, active tab content, status bar.

#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use crate::t;
use std::path::{Path, PathBuf};

use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::{icon, scroll, toolbar}};
use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_core::{Location, format};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::actions::*;
use crate::folder_view::{FolderEvent, FolderView, ViewMode};
use crate::image_cache::ImageCache;
use crate::preview::Preview;
use crate::places::{self, Places};
use crate::theme::{self, Palette};

// the sidebar's folder tree (setting `sidebar_tree`): the view and the window's hooks for it
#[path = "sidebar_tree.rs"]
pub(crate) mod sidebar_tree;
// the preview pane under the file list (setting `preview_position` = bottom)
#[path = "preview_dock.rs"]
mod preview_dock;
#[cfg(windows)]
#[path = "cloud_preview.rs"]
mod cloud_preview;
// commands typed into the address field (setting `address_commands`): what the Enter handler does with text that is not a place
#[path = "address_cmd.rs"]
mod address_cmd;
// the sidebar's folder groups under the pins (setting `sidebar_groups_on`): their headings, rows and New group button
#[path = "sidebar_groups_view.rs"]
mod sidebar_groups_view;

// the bookmarks bar under the address bar (setting `bookmarks_bar`, issue 694)
#[path = "bookmarks_bar.rs"]
mod bookmarks_bar;

/// Payload while a pinned sidebar entry is dragged (reordering).
#[derive(Clone)]
struct PinDrag {
    ix: usize,
    /// Identity of the dragged pin (indices of the drawn list can be stale).
    path: PathBuf,
    title: SharedString,
}

impl Render for PinDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        div()
            .px_3()
            .py_1p5()
            .rounded(theme::RADIUS)
            .bg(p.card_bg)
            .border_1()
            .border_color(p.accent)
            .text_sm()
            .text_color(p.text)
            .shadow_md()
            .child(self.title.clone())
    }
}

/// A separate payload keeps the virtual bin out of bookmark and folder drop handlers.
#[derive(Clone)]
struct RecyclePinDrag {
    ix: usize,
}

impl Render for RecyclePinDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        div().px_3().py_1p5().rounded(theme::RADIUS).bg(p.card_bg).border_1().border_color(p.accent)
            .text_sm().text_color(p.text).shadow_md().child(t!("Geri Dönüşüm Kutusu"))
    }
}

/// Payload while a tab is dragged (reordering or detaching).
#[derive(Clone)]
struct TabDrag {
    ix: usize,
    title: SharedString,
    location: Location,
    icon: L,
    windows_home: bool,
    pinned: bool,
    pill: Size<Pixels>,
}

/// Screen rectangle (device px) of the floating tab drag pill around the screen cursor.
fn tab_drag_popup_rect(cursor: (i32, i32), cursor_offset: Point<Pixels>, pill: Size<Pixels>, scale: f32) -> rf_win::dock::layout::Rect {
    let ox = f32::from(cursor_offset.x).clamp(0., f32::from(pill.width));
    let oy = f32::from(cursor_offset.y).clamp(0., f32::from(pill.height));
    let x = cursor.0 - (ox * scale).round() as i32;
    let y = cursor.1 - (oy * scale).round() as i32;
    let w = (f32::from(pill.width) * scale).ceil().max(1.) as i32;
    let h = (f32::from(pill.height) * scale).ceil().max(1.) as i32;
    rf_win::dock::layout::Rect::from_xywh(x, y, w, h)
}

/// Floating click-through popup view that renders the dragged tab above and outside any window, matching a real tab.
struct TabDragPopupView {
    title: SharedString,
    icon: L,
    windows_home: bool,
    pinned: bool,
}

impl Render for TabDragPopupView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let leading: AnyElement = if self.windows_home {
            crate::icons::windows_home_icon(icon::SM)
        } else {
            Icon::new(self.icon).size(icon::SM).text_color(p.accent).into_any_element()
        };
        h_flex()
            .size_full()
            .px_3()
            .gap_2()
            .items_center()
            .when(self.pinned, |d| d.px(px(0.)).justify_center())
            .rounded(theme::RADIUS)
            .bg(p.tab_active)
            .border_1()
            .border_color(p.accent)
            .text_sm()
            .text_color(p.text)
            .child(leading)
            .when(!self.pinned, |d| {
                d.child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(self.title.clone()))
            })
    }
}

/// Live tab temporarily snapped into another RustyFiles window's tab bar mid-drag.
struct SnappedTab {
    hwnd: isize,
    handle: AnyWindowHandle,
    ws: WeakEntity<Workspace>,
    tab_ix: usize,
    prev_active: usize,
    scale: f32,
    /// False when `open_tab` reused an existing singleton tab (Settings / Recycle Bin) instead of inserting one.
    added: bool,
    /// Cached target window screen rect `[left, top, right, bottom]` for per-frame midpoint reordering.
    rect: [i32; 4],
}

/// Whether `cursor` (device px) is inside a window's top tab bar snap band (`already_snapped` adds hysteresis so small wobble does not tear it out).
fn tab_bar_snap_hit(cursor: (i32, i32), win_rect: [i32; 4], scale: f32, already_snapped: bool) -> bool {
    if already_snapped {
        let pad_x = (16.0 * scale).round() as i32;
        let pad_top = (16.0 * scale).round() as i32;
        let pad_bot = (64.0 * scale).round() as i32;
        cursor.0 >= win_rect[0] - pad_x
            && cursor.0 < win_rect[2] + pad_x
            && cursor.1 >= win_rect[1] - pad_top
            && cursor.1 < win_rect[1] + pad_bot
    } else {
        let band_h = (44.0 * scale).round() as i32;
        cursor.0 >= win_rect[0] && cursor.0 < win_rect[2] && cursor.1 >= win_rect[1] && cursor.1 < win_rect[1] + band_h
    }
}

/// Whether `cursor` (device px) is over the column of tabs, `column_w` logical px wide, down the left of a window that draws its
/// tabs there (issue 1790): such a window has no tabs along its top, so a tab dragged from another window snaps in over the column
/// (issue 4285; before, only its top band took the tab).
/// `already_snapped` adds hysteresis as [`tab_bar_snap_hit`] does: 16 px around, and 20 px more into the window, as the strip's
/// band reaches 20 px further down, so the tab tears back out once the pointer is over the file list.
fn tab_column_snap_hit(cursor: (i32, i32), win_rect: [i32; 4], scale: f32, column_w: f32, already_snapped: bool) -> bool {
    let right = win_rect[0] + (column_w * scale).round() as i32;
    if already_snapped {
        let pad = (16.0 * scale).round() as i32;
        let pad_in = (20.0 * scale).round() as i32;
        cursor.0 >= win_rect[0] - pad && cursor.0 < right + pad_in && cursor.1 >= win_rect[1] - pad && cursor.1 < win_rect[3] + pad
    } else {
        cursor.0 >= win_rect[0] && cursor.0 < right && cursor.1 >= win_rect[1] && cursor.1 < win_rect[3]
    }
}

/// Target tab index inside a window's tab bar using its actual rendered tab widths.
/// When `current_ix` is `Some(cur)`, only swaps with an adjacent neighbor once the cursor crosses that neighbor's midpoint (no oscillation).
fn tab_snap_slot_from_widths(rel_x_logical: f32, widths: &[f32], current_ix: Option<usize>, pinned_count: usize, scroll_x: f32) -> usize {
    const TAB_GAP: f32 = 4.0;
    let start_x = f32::from(rf_ui::tokens::caption::START) + TITLEBAR_LEAD + TAB_GAP + scroll_x;
    if widths.is_empty() {
        return pinned_count;
    }
    let mut lefts = Vec::with_capacity(widths.len());
    let mut x = start_x;
    for &w in widths {
        lefts.push(x);
        x += w + TAB_GAP;
    }
    if let Some(cur) = current_ix {
        let cur = cur.min(widths.len() - 1);
        if cur > pinned_count && rel_x_logical < lefts[cur - 1] + widths[cur - 1] * 0.5 {
            return cur - 1;
        }
        if cur + 1 < widths.len() && rel_x_logical > lefts[cur + 1] + widths[cur + 1] * 0.5 {
            return cur + 1;
        }
        return cur;
    }
    for i in pinned_count..widths.len() {
        if rel_x_logical < lefts[i] + widths[i] * 0.5 {
            return i;
        }
    }
    widths.len()
}

/// [`tab_snap_slot_from_widths`] for a window that draws its tabs in the column at its left (issues 1790, 4285), from the pointer's height
/// in that window. `tab_widths` is only written by the strip at the top, so it is empty or stale there, and every row of the column
/// is `VTAB_ROW_H` high anyway: the rows are counted down from under the column's header and its "+" row, with the line that
/// stands between the pinned tabs and the others (`render_vertical_tabs`). `scroll_y` is the list's scroll offset (zero or less).
fn vtab_snap_slot(rel_y_logical: f32, header_h: f32, tab_count: usize, current_ix: Option<usize>, pinned_count: usize, scroll_y: f32) -> usize {
    const GAP: f32 = 4.0;
    if tab_count == 0 {
        return pinned_count;
    }
    // the header, then the "+" row and its bottom margin, then the list
    let list_top = header_h + VTAB_ROW_H + GAP + scroll_y;
    // the line is 1 px with a 4 px margin above and below it, and takes one more gap in the list
    let line = if pinned_count > 0 && pinned_count < tab_count { 1.0 + 4.0 + 4.0 + GAP } else { 0.0 };
    let middle = |i: usize| list_top + i as f32 * (VTAB_ROW_H + GAP) + if i >= pinned_count { line } else { 0.0 } + VTAB_ROW_H * 0.5;
    if let Some(cur) = current_ix {
        let cur = cur.min(tab_count - 1);
        if cur > pinned_count && rel_y_logical < middle(cur - 1) {
            return cur - 1;
        }
        if cur + 1 < tab_count && rel_y_logical > middle(cur + 1) {
            return cur + 1;
        }
        return cur;
    }
    (pinned_count..tab_count).find(|&i| rel_y_logical < middle(i)).unwrap_or(tab_count)
}

fn reorder_snapped_tab(snap: &mut SnappedTab, cursor: (i32, i32), cx: &mut App) {
    if !snap.added {
        return;
    }
    let Some(ws) = snap.ws.upgrade() else { return };
    let rel_x = (cursor.0 - snap.rect[0]) as f32 / snap.scale;
    let rel_y = (cursor.1 - snap.rect[1]) as f32 / snap.scale;
    let _ = snap.handle.update(cx, |_, w, cx| {
        ws.update(cx, |ws, cx| {
            let pinned = ws.tabs.iter().take_while(|t| t.pinned).count();
            let scroll = ws.tab_scroll.offset();
            let slot = match ws.tab_column_w(cx) {
                Some(_) => vtab_snap_slot(rel_y, f32::from(theme::titlebar_h()), ws.tabs.len(), Some(snap.tab_ix), pinned, f32::from(scroll.y)),
                None => tab_snap_slot_from_widths(rel_x, &ws.tab_widths, Some(snap.tab_ix), pinned, f32::from(scroll.x)),
            };
            if slot != snap.tab_ix && snap.tab_ix < ws.tabs.len() && slot < ws.tabs.len() {
                ws.move_tab(snap.tab_ix, slot, w, cx);
                snap.tab_ix = slot;
            }
        });
    });
}

fn revert_snapped_tab(snap: SnappedTab, cx: &mut App) {
    let Some(ws) = snap.ws.upgrade() else { return };
    let _ = snap.handle.update(cx, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            if snap.added {
                ws.remove_snapped_tab(snap.tab_ix, snap.prev_active, window, cx);
            } else if snap.prev_active < ws.tabs.len() {
                ws.activate(snap.prev_active, window, cx);
            }
        });
    });
}

#[derive(Default)]
struct TabDragPopupHost {
    made: Option<(WindowHandle<TabDragPopupView>, isize)>,
    shown: bool,
    generation: u64,
    cursor_offset: Point<Pixels>,
    pill: Size<Pixels>,
    perf_mode: bool,
    last_cursor: Option<(i32, i32)>,
    last_move: Option<std::time::Instant>,
    snapped: Option<SnappedTab>,
    /// Another RustyFiles window currently hovered by the floating pill (below its tab bar), highlighted as a drop target.
    hovered_target: Option<WeakEntity<Workspace>>,
    _tracker: Option<Task<()>>,
}

impl Global for TabDragPopupHost {}

fn set_tab_drag_hover(target: Option<WeakEntity<Workspace>>, cx: &mut App) {
    if !cx.has_global::<TabDragPopupHost>() {
        return;
    }
    if cx.global::<TabDragPopupHost>().hovered_target == target {
        return;
    }
    let old = std::mem::replace(&mut cx.global_mut::<TabDragPopupHost>().hovered_target, target.clone());
    if let Some(ws) = old.and_then(|w| w.upgrade()) {
        ws.update(cx, |ws, cx| {
            ws.ext_tab_drag_over = false;
            cx.notify();
        });
    }
    if let Some(ws) = target.and_then(|w| w.upgrade()) {
        ws.update(cx, |ws, cx| {
            ws.ext_tab_drag_over = true;
            cx.notify();
        });
    }
}

/// Returns `true` when the floating tab drag pill is allowed to move now (unthrottled normally, 60 fps in Performance mode).
fn tab_drag_move_allowed(perf_mode: bool, last_move: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    !perf_mode || last_move.is_none_or(|t| now.saturating_duration_since(t) >= std::time::Duration::from_millis(16))
}

fn take_tab_drag_state(cx: &mut App) -> (Option<isize>, Option<SnappedTab>) {
    if !cx.has_global::<TabDragPopupHost>() {
        return (None, None);
    }
    set_tab_drag_hover(None, cx);
    let h = cx.global_mut::<TabDragPopupHost>();
    h.generation += 1;
    h.shown = false;
    h.last_cursor = None;
    h.last_move = None;
    h._tracker = None;
    (h.made.map(|(_, hwnd)| hwnd), h.snapped.take())
}

fn hide_tab_drag_popup(cx: &mut App) {
    let (hwnd, snapped) = take_tab_drag_state(cx);
    if let Some(snap) = snapped {
        revert_snapped_tab(snap, cx);
    }
    if let Some(hwnd) = hwnd {
        // Hide the single reusable popup (like hover_tip.rs) outside the current App borrow: destroying and recreating it per drag
        // causes a visible D3D swapchain cold-start delay and Invalid window handle errors in gpui-pre-windows.
        cx.spawn(async move |_| rf_win::dock::panel::hide(hwnd)).detach();
    }
}

enum TabDragStep {
    Stop,
    /// Snapped into another window's tab bar: hide the floating pill and raise the target window without stealing focus.
    SnapTarget(isize),
    ShowPill(rf_win::dock::layout::Rect),
    Noop,
}

fn show_tab_drag_popup(
    drag: TabDrag,
    cursor_offset: Point<Pixels>,
    owner_hwnd: isize,
    owner_handle: AnyWindowHandle,
    display_id: Option<DisplayId>,
    dark: bool,
    cx: &mut App,
) {
    let TabDrag { title, location: loc, icon, windows_home, pinned, pill, .. } = drag;
    let perf_mode = cx.global::<crate::settings::Settings>().dock_performance;
    if cx.try_global::<TabDragPopupHost>().is_none() {
        cx.set_global(TabDragPopupHost::default());
    }
    let (_, old_snapped) = take_tab_drag_state(cx);
    if let Some(old) = old_snapped {
        revert_snapped_tab(old, cx);
    }
    let generation = {
        let h = cx.global_mut::<TabDragPopupHost>();
        h.generation += 1;
        h.shown = false;
        h.cursor_offset = cursor_offset;
        h.pill = pill;
        h.perf_mode = perf_mode;
        h.last_cursor = None;
        h.last_move = None;
        h.generation
    };
    let task = cx.spawn(async move |cx| {
        let ready: Option<(WindowHandle<TabDragPopupView>, isize, bool)> = cx.update(|cx| {
            if cx.try_global::<TabDragPopupHost>().is_none_or(|h| h.generation != generation) || !cx.has_active_drag() {
                return None;
            }
            if let Some((handle, hwnd)) = cx.global::<TabDragPopupHost>().made
                && handle.update(cx, |_, _, _| ()).is_ok()
            {
                return Some((handle, hwnd, false));
            }
            let make_opts = |disp| WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), pill))),
                display_id: disp,
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let handle = cx
                .open_window_sync(make_opts(display_id), move |_, cx| {
                    cx.new(|_| TabDragPopupView { title: SharedString::default(), icon: L::Folder, windows_home: false, pinned: false })
                })
                .or_else(|e| {
                    log::warn!("tab_drag_popup: open_window failed ({e:#}), retrying without display_id");
                    cx.open_window_sync(make_opts(None), move |_, cx| {
                        cx.new(|_| TabDragPopupView { title: SharedString::default(), icon: L::Folder, windows_home: false, pinned: false })
                    })
                })
                .map_err(|e| log::warn!("tab_drag_popup: open_window retry failed: {e:#}"))
                .ok()?;
            let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0)?;
            cx.global_mut::<TabDragPopupHost>().made = Some((handle, hwnd));
            Some((handle, hwnd, true))
        });
        let Some((handle, hwnd, created)) = ready else { return };
        // make_popup calls SetWindowPos(SWP_FRAMECHANGED), which dispatches WM_MOVE/WM_SIZE synchronously; run outside cx.update.
        if created {
            let _ = rf_win::dock::island::make_popup(hwnd);
            rf_win::window::set_click_through(hwnd);
        }
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| {
                v.title = title;
                v.icon = icon;
                v.windows_home = windows_home;
                v.pinned = pinned;
                cx.notify();
                window.refresh();
            });
        });
        // Win32 SetWindowPos synchronously dispatches WM_MOVE/WM_SIZE to GPUI's WndProc, so keep it outside cx.update.
        rf_win::window::set_dark_mode(hwnd, dark);
        // On first creation only, let the popup paint its first frame before revealing the HWND.
        if created {
            cx.background_executor().timer(std::time::Duration::from_millis(17)).await;
        }
        let mut snapped_hwnd: isize = 0;
        let mut button_up_since: Option<std::time::Instant> = None;
        let mut saw_owner_fg = false;
        loop {
            // Give WM_LBUTTONUP 150 ms to reach GPUI before treating an up hardware button as a lost release (otherwise the 16 ms poll can cancel a real drop).
            let button_lost = if rf_win::dock::panel::any_button_down() {
                button_up_since = None;
                false
            } else {
                button_up_since.get_or_insert_with(std::time::Instant::now).elapsed() >= std::time::Duration::from_millis(150)
            };
            // Only treat foreground change as a cancel after the owner window has actually been in front (dragging straight from an unfocused
            // window can start before Windows finishes handing foreground over), and never self-cancel on our own popup hwnd.
            let fg = rf_win::dock::foreground_root();
            if owner_hwnd != 0 && fg == owner_hwnd {
                saw_owner_fg = true;
            }
            let fg_lost = saw_owner_fg && owner_hwnd != 0 && fg != 0 && fg != owner_hwnd && fg != hwnd;
            // Another app (e.g. Snipping Tool) took foreground, Escape was pressed, or MouseUp never arrived after release: end the drag.
            let external_cancel = fg_lost || button_lost || rf_win::dock::dragkeys::escape_down();
            let cursor = rf_win::dock::panel::cursor();
            let under = cursor.map_or(0, |c| rf_win::window::root_window_at_screen_excluding(c.0, c.1, hwnd));
            let under_rect = (under != 0 && under != owner_hwnd).then(|| rf_win::window::rect_of(under)).flatten();
            let snapped_rect = (snapped_hwnd != 0).then(|| rf_win::window::rect_of(snapped_hwnd)).flatten();
            let (step, next_snapped): (TabDragStep, isize) = cx.update(|cx| {
                let active = cx.has_active_drag();
                if !cx.has_global::<TabDragPopupHost>() {
                    return (TabDragStep::Stop, 0);
                }
                let stop = cx.global::<TabDragPopupHost>().generation != generation || !active || external_cancel;
                if stop {
                    set_tab_drag_hover(None, cx);
                    let snapped = {
                        let h = cx.global_mut::<TabDragPopupHost>();
                        h.shown = false;
                        h.snapped.take()
                    };
                    if external_cancel {
                        if let Some(snap) = snapped {
                            revert_snapped_tab(snap, cx);
                        }
                        if active {
                            TAB_DRAGGED.store(-1, std::sync::atomic::Ordering::Relaxed);
                            let _ = owner_handle.update(cx, |_, window, cx| {
                                cx.stop_active_drag(window);
                            });
                        }
                    } else if let Some(snap) = snapped {
                        // Put back if take_tab_drag_state didn't consume it yet.
                        cx.global_mut::<TabDragPopupHost>().snapped = Some(snap);
                    }
                    return (TabDragStep::Stop, 0);
                }
                let Some(c) = cursor else { return (TabDragStep::Noop, snapped_hwnd) };
                let now = std::time::Instant::now();
                // 1. Already snapped into another window's tab bar: reorder live or tear back out.
                if let Some(mut snap) = cx.global_mut::<TabDragPopupHost>().snapped.take() {
                    if let Some(r) = snapped_rect
                        && let Some(t_ws) = snap.ws.upgrade()
                        && match t_ws.read(cx).tab_column_w(cx) {
                            Some(column_w) => tab_column_snap_hit(c, r, snap.scale, column_w, true),
                            None => tab_bar_snap_hit(c, r, snap.scale, true),
                        }
                    {
                        snap.rect = r;
                        reorder_snapped_tab(&mut snap, c, cx);
                        let hwnd_keep = snap.hwnd;
                        cx.global_mut::<TabDragPopupHost>().snapped = Some(snap);
                        return (TabDragStep::Noop, hwnd_keep);
                    }
                    // Dragged away from the target tab bar: remove the temporary tab and bring back the floating pill.
                    revert_snapped_tab(snap, cx);
                    let mon_scale = rf_win::window::scale_at_screen(c.0, c.1);
                    let h = cx.global_mut::<TabDragPopupHost>();
                    h.shown = true;
                    h.last_cursor = Some(c);
                    h.last_move = Some(now);
                    return (TabDragStep::ShowPill(tab_drag_popup_rect(c, h.cursor_offset, h.pill, mon_scale)), 0);
                }
                // 2. Floating pill over another RustyFiles window: snap into its tab bar, or highlight its body as a drop target.
                let mut hovered_ws: Option<WeakEntity<Workspace>> = None;
                if under != 0
                    && under != owner_hwnd
                    && let Some(r) = under_rect
                {
                    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
                    let target = list.into_iter().find_map(|(t_handle, t_ws)| {
                        let up = t_ws.upgrade().filter(|w| w.read(cx).picker.is_none())?;
                        let (t_hwnd, t_scale) = t_handle
                            .update(cx, |_, w, _| (crate::look::window::hwnd_of(w), w.scale_factor().max(0.01)))
                            .ok()?;
                        (t_hwnd == under).then_some((t_handle, t_ws, up, t_scale))
                    });
                    if let Some((t_handle, t_ws_weak, t_ws, t_scale)) = target {
                        let column_w = t_ws.read(cx).tab_column_w(cx);
                        let over_tabs = match column_w {
                            Some(w) => tab_column_snap_hit(c, r, t_scale, w, false),
                            None => tab_bar_snap_hit(c, r, t_scale, false),
                        };
                        if over_tabs {
                            let rel_x = (c.0 - r[0]) as f32 / t_scale;
                            let rel_y = (c.1 - r[1]) as f32 / t_scale;
                            let loc_clone = loc.clone();
                            let snap_info = t_handle
                                .update(cx, |_, w, cx| {
                                    t_ws.update(cx, |ws, cx| {
                                        let prev_active = ws.active;
                                        let before = ws.tabs.len();
                                        let pinned_cnt = ws.tabs.iter().take_while(|t| t.pinned).count();
                                        let scroll = ws.tab_scroll.offset();
                                        let want_slot = match column_w {
                                            Some(_) => vtab_snap_slot(rel_y, f32::from(theme::titlebar_h()), before, None, pinned_cnt, f32::from(scroll.y)),
                                            None => tab_snap_slot_from_widths(rel_x, &ws.tab_widths, None, pinned_cnt, f32::from(scroll.x)),
                                        };
                                        ws.open_tab(loc_clone, w, cx);
                                        // Snap in at full size: the new-tab grow-from-28px animation looks choppy while dragging across slots.
                                        ws.tab_anim = None;
                                        let added = ws.tabs.len() > before;
                                        let tab_ix = if added {
                                            let ix = ws.tabs.len() - 1;
                                            let slot = want_slot.min(ix);
                                            ws.move_tab(ix, slot, w, cx);
                                            slot
                                        } else {
                                            ws.active
                                        };
                                        (tab_ix, prev_active, added)
                                    })
                                })
                                .ok();
                            if let Some((tab_ix, prev_active, added)) = snap_info {
                                set_tab_drag_hover(None, cx);
                                let h = cx.global_mut::<TabDragPopupHost>();
                                h.shown = false;
                                h.snapped = Some(SnappedTab {
                                    hwnd: under,
                                    handle: t_handle,
                                    ws: t_ws_weak,
                                    tab_ix,
                                    prev_active,
                                    scale: t_scale,
                                    added,
                                    rect: r,
                                });
                                return (TabDragStep::SnapTarget(under), under);
                            }
                        } else {
                            hovered_ws = Some(t_ws_weak);
                        }
                    }
                }
                set_tab_drag_hover(hovered_ws, cx);
                // 3. Normal floating pill tracking (per-monitor DPI at cursor so mixed-DPI monitors stay crisp and correctly sized).
                let h = cx.global_mut::<TabDragPopupHost>();
                if !h.shown || (h.last_cursor != Some(c) && tab_drag_move_allowed(h.perf_mode, h.last_move, now)) {
                    let mon_scale = rf_win::window::scale_at_screen(c.0, c.1);
                    h.shown = true;
                    h.last_cursor = Some(c);
                    h.last_move = Some(now);
                    return (TabDragStep::ShowPill(tab_drag_popup_rect(c, h.cursor_offset, h.pill, mon_scale)), 0);
                }
                (TabDragStep::Noop, 0)
            });
            snapped_hwnd = next_snapped;
            match step {
                TabDragStep::Stop => {
                    rf_win::dock::panel::hide(hwnd);
                    break;
                }
                TabDragStep::SnapTarget(target_hwnd) => {
                    rf_win::dock::panel::hide(hwnd);
                    rf_win::window::raise_no_activate(target_hwnd);
                }
                TabDragStep::ShowPill(rect) => {
                    rf_win::dock::panel::show_at(hwnd, rect);
                }
                TabDragStep::Noop => {}
            }
            cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
        }
    });
    cx.global_mut::<TabDragPopupHost>()._tracker = Some(task);
}

/// The tab being dragged, while one is (index in its window): a release outside the window moves it (`Workspace::tab_released_outside`).
static TAB_DRAGGED: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(-1);

/// Whether a tab let go of over the rectangle of its own window (`own`) is let go of over another window all the same: the one it shows
/// snapped into, or another rustyfiles window (one of `others`) lying on top of its own there (`on_top`, the window under the pointer).
/// The window a tab is dragged from holds the mouse until the button comes up, so the release comes to it, and its own drop targets under
/// the pointer took it though that window hid them: a snapped tab stayed in both windows (issue 4266). Another program's window on top is
/// left out: it can be see-through where nothing is drawn, and this window's drop targets take the release there as before.
fn tab_release_goes_elsewhere(snapped: bool, on_top: isize, own: isize, others: &[isize]) -> bool {
    snapped || (on_top != 0 && on_top != own && others.contains(&on_top))
}

impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The pill is rendered in its own click-through popup window so it is never clipped at the top tab bar and can float outside the window.
        // Schedule a zero-delay move/reorder per rendered drag frame (full monitor refresh rate; capped to 60 fps in Performance mode) outside the App borrow.
        if cx.has_global::<TabDragPopupHost>() {
            let now = std::time::Instant::now();
            let can_step = {
                let h = cx.global::<TabDragPopupHost>();
                tab_drag_move_allowed(h.perf_mode, h.last_move, now)
            };
            if can_step && let Some(c) = rf_win::dock::panel::cursor() {
                if cx.global::<TabDragPopupHost>().snapped.is_some() && cx.global::<TabDragPopupHost>().last_cursor != Some(c) {
                    let mut snap = cx.global_mut::<TabDragPopupHost>().snapped.take();
                    if let Some(ref mut s) = snap {
                        reorder_snapped_tab(s, c, cx);
                    }
                    let h = cx.global_mut::<TabDragPopupHost>();
                    h.snapped = snap;
                    h.last_cursor = Some(c);
                    h.last_move = Some(now);
                } else {
                    let h = cx.global_mut::<TabDragPopupHost>();
                    if h.shown && h.snapped.is_none() && let Some((_, hwnd)) = h.made && h.last_cursor != Some(c) {
                        h.last_cursor = Some(c);
                        h.last_move = Some(now);
                        let generation = h.generation;
                        let mon_scale = rf_win::window::scale_at_screen(c.0, c.1);
                        let rect = tab_drag_popup_rect(c, h.cursor_offset, h.pill, mon_scale);
                        cx.spawn(async move |_, cx| {
                            // Re-check before SetWindowPos(SWP_SHOWWINDOW) so a queued move never re-shows a hidden or snapped pill.
                            let still_floating = cx.update(|cx| {
                                cx.try_global::<TabDragPopupHost>()
                                    .is_some_and(|h| h.generation == generation && h.shown && h.snapped.is_none())
                            });
                            if still_floating {
                                rf_win::dock::panel::show_at(hwnd, rect);
                            }
                        })
                        .detach();
                    }
                }
            }
        }
        div()
    }
}
#[derive(Clone)]
/// Window placement to go back to when leaving the compact overlay.
struct CompactRestore {
    rect: [i32; 4],
    maximized: bool,
    topmost: bool,
}

/// Compact overlay size and minimum (logical px).
const COMPACT_W: f32 = 420.;
const COMPACT_H: f32 = 560.;
const SHELF_W: f32 = 260.;
const SHELF_MIN_W: f32 = 160.;
const NARROW_PREVIEW_LIST_MIN_W: f32 = 220.;
const STATUS_CENTER_BUTTON_W: f32 = 32.;
const CONTENT_BORDER_W: f32 = 1.;
const CONTENT_CARD_RIGHT_MARGIN_W: f32 = 8.;
#[cfg(target_os = "windows")]
const COMPACT_MIN: (u16, u16) = (crate::MAIN_WINDOW_MIN_SIZE.0 as u16, 300);
#[cfg(not(target_os = "windows"))]
const COMPACT_MIN: (u16, u16) = (340, 300);

#[derive(Clone, Copy, Debug, PartialEq)]
struct ToolbarChrome {
    compact: bool,
    pad_x_px: f32,
    gap_px: f32,
    nav_button_px: f32,
    mode_button_px: Pixels,
    omnibar_margin_x_px: f32,
    omnibar_min_w_px: f32,
}

fn toolbar_chrome(available_width: f32, explorer_look: bool, has_settings_button: bool) -> ToolbarChrome {
    let nav_count = 4. + if has_settings_button { 1. } else { 0. };
    let gap_count = nav_count + 1.;
    let full_gap_px = if explorer_look { 16. } else { 4. };
    let full_required_w = 16. + nav_count * 32. + STATUS_CENTER_BUTTON_W + gap_count * full_gap_px + 8. + 160.;
    if available_width >= full_required_w {
        ToolbarChrome {
            compact: false,
            pad_x_px: 8.,
            gap_px: full_gap_px,
            nav_button_px: 32.,
            mode_button_px: toolbar::MODE,
            omnibar_margin_x_px: 4.,
            omnibar_min_w_px: 160.,
        }
    } else {
        ToolbarChrome {
            compact: true,
            pad_x_px: 4.,
            gap_px: 2.,
            nav_button_px: 24.,
            mode_button_px: toolbar::COMPACT_MODE,
            omnibar_margin_x_px: 0.,
            omnibar_min_w_px: 0.,
        }
    }
}

fn main_sidebar_visible(sidebar_open: bool, compact_mode: bool, viewport_width: f32, sidebar_width: f32, vertical_tabs_width: f32) -> bool {
    sidebar_open && !compact_mode && viewport_width >= sidebar_width + vertical_tabs_width + rf_core::previewpane::LIST_MIN_W
}

fn vertical_tabs_layout(setting_width: f32, setting_collapsed: bool, viewport_width: f32) -> (f32, bool, bool) {
    let full_width = vertical_tabs_width(setting_width, false);
    let room_for_full = viewport_width >= full_width + rf_core::previewpane::LIST_MIN_W;
    let collapsed = setting_collapsed || !room_for_full;
    (vertical_tabs_width(setting_width, collapsed), collapsed, room_for_full)
}

fn normal_narrow_preview_fits(preview_bottom: bool, room_for_preview: bool, main_row_width: f32) -> bool {
    !preview_bottom && !room_for_preview && main_row_width >= NARROW_PREVIEW_LIST_MIN_W + PREVIEW_MIN
}

fn docked_right_preview_width(
    pane_shown: bool,
    preview_bottom: bool,
    floating_preview: bool,
    force_normal_preview: bool,
    preview_width: f32,
    main_row_width: f32,
) -> f32 {
    if !pane_shown || preview_bottom || floating_preview {
        0.
    } else if force_normal_preview {
        preview_width.min((main_row_width - NARROW_PREVIEW_LIST_MIN_W).max(PREVIEW_MIN))
    } else {
        // A width saved in a wider window is clamped to the room this window has (issue 4479). The saved value itself is left alone.
        preview_width.min((main_row_width - rf_core::previewpane::LIST_MIN_W).max(PREVIEW_MIN))
    }
}

fn shelf_width(shelf_open: bool, main_row_width: f32, right_preview_width: f32) -> Option<f32> {
    if !shelf_open {
        return None;
    }
    let remaining_width = main_row_width - right_preview_width - rf_core::previewpane::LIST_MIN_W;
    let width = remaining_width.min(SHELF_W);
    (width >= SHELF_MIN_W).then_some(width)
}

/// A tab holds one folder view, or two side by side (dual pane).
#[derive(Clone)]
struct Tab {
    left: Entity<FolderView>,
    right: Option<Entity<FolderView>>,
    right_active: bool,
    /// Pinned: at the left end, narrow (icon only), no close button, and no close command closes it until it is unpinned.
    pinned: bool,
    /// A name the user gave the tab. It shows instead of the folder's name and stays when the tab goes to another folder (the way
    /// browsers and Arke keep a tab's name: it is the tab's name, not the folder's).
    name: Option<String>,
    /// The tab (its left pane) this one was opened from in the background, until it is looked at: see `open_tab_beside`.
    opener: Option<EntityId>,
}

impl Tab {
    fn new(left: Entity<FolderView>) -> Self {
        Self { left, right: None, right_active: false, pinned: false, name: None, opener: None }
    }

    /// The pane that has focus (toolbar, sidebar and status bar act on it).
    fn view(&self) -> &Entity<FolderView> {
        match (&self.right, self.right_active) {
            (Some(r), true) => r,
            _ => &self.left,
        }
    }
}

struct SessionLabelCache {
    name: String,
    font: Font,
    font_size: Pixels,
    text_width: f32,
}

fn session_text_width(
    cache: &mut Option<SessionLabelCache>,
    name: &str,
    font: &Font,
    font_size: Pixels,
    measure: impl FnOnce() -> f32,
) -> f32 {
    if let Some(previous) = cache
        && previous.name == name && previous.font == *font && previous.font_size == font_size
    {
        return previous.text_width;
    }
    let text_width = measure();
    *cache = Some(SessionLabelCache { name: name.to_owned(), font: font.clone(), font_size, text_width });
    text_width
}

pub struct Workspace {
    tabs: Vec<Tab>,
    /// Compact overlay (small, always-on-top window): the placement to restore on exit.
    compact: Option<CompactRestore>,
    active: usize,
    closed: Vec<Location>,
    places: Entity<Places>,
    images: Entity<ImageCache>,
    ops: Entity<crate::status_center::Ops>,
    preview: Entity<Preview>,
    #[cfg(windows)]
    cloud_preview: Option<cloud_preview::CloudPreview>,
    preview_open: bool,
    /// The window has no room for the open preview pane, which then hides (`preview_room`): the toolbar's button shows it off, and a
    /// press closes the preview (issue 1458: the button stayed lit while the pane was gone).
    preview_no_room: bool,
    /// Space: big preview of the focused item over the file list.
    quick_look: Option<Entity<Preview>>,
    shelf: Entity<crate::shelf_view::ShelfView>,
    shelf_open: bool,
    address: Entity<InputState>,
    editing_address: bool,
    /// Location shown when inline address editing started, so any navigation away refreshes the bar.
    address_edit_loc: Option<Location>,
    /// The Omnibar is in search mode (Ctrl+F / its search button) instead of showing the path.
    search_mode: bool,
    /// The search runs over every indexed drive (issue 736) instead of the tab's folder: the
    /// scope the Omnibar's globe button picks, taken up again from an active search's root.
    search_everywhere: bool,
    /// (dark, system appearance) last pushed to the window frame (see render).
    frame_dark: Option<(bool, WindowAppearance)>,
    /// Background material last applied to the window.
    applied_backdrop: Option<crate::settings::BackdropPref>,
    /// The backdrop setting last seen: a change of it lets Glass try again after a failure.
    backdrop_pref_seen: Option<crate::settings::BackdropPref>,
    /// This window's Glass: the HWND the engine was given (0: none), the tint it was given, and whether it failed (the window is on Mica).
    glass_hwnd: isize,
    glass_dark: Option<bool>,
    glass_failed: bool,
    /// The engine has drawn this window's glass and the window is see-through now. Until then it keeps its Mica: a transparent window
    /// with nothing behind it shows the desktop through the palette's translucent layers.
    glass_shown: bool,
    /// The window is cloaked until its glass shows (`GLASS_REVEAL_WAIT`).
    glass_cloaked: bool,
    /// How the engine last said it keeps the windows out of the capture: the settings page's note depends on it, and the engine can
    /// change it later (a session that fails makes it fall back).
    glass_capture: rf_win::glass::CaptureMode,
    /// Counts the attach attempts; a watcher of an older attempt stops.
    glass_gen: u32,
    /// Set by `render` around the call that builds the sidebar: the selected row of that sidebar is a glass lens (the engine draws the
    /// pill behind the scene) instead of the Fluent fill. False for the rail and for the rail's peek over the content, which is opaque.
    sidebar_lens: bool,
    /// The selected row of this frame's sidebar has claimed the lens (only the first of several selected rows does). A frame that ends
    /// without a claim takes the lens out.
    sidebar_lens_claimed: std::cell::Cell<bool>,
    /// Set by `render` around the call that builds the tab strip: the selected tab is a glass lens (the engine draws it behind the
    /// scene) instead of the Fluent fill.
    tab_lens: bool,
    /// This frame's strip gave the selected tab its lens / the "+" button its lens. A frame that ends without a claim takes the lens out.
    tab_lens_claimed: bool,
    plus_lens_claimed: bool,
    /// Address-bar folder completions for the typed text, and the highlighted one.
    addr_suggest: Vec<PathBuf>,
    addr_sel: Option<usize>,
    _addr_task: Option<Task<()>>,
    search: Entity<InputState>,
    /// The highlighted row of the previous-searches list under the empty search box (the searches,
    /// then the clear row last): the arrow keys move it and Enter takes it, as with the address
    /// completions above. It was mouse-only, so the list could not be walked from the keyboard.
    search_hist_sel: Option<usize>,
    /// Files' "Filter by" strip under the command bar (name filter for this folder).
    filter_bar: bool,
    // Enter targets the arrow-selected result rather than the first result in this filter session.
    filter_arrow_used: bool,
    filter_input: Entity<InputState>,
    parent_backspace: ParentBackspace,
    sidebar_open: bool,
    sidebar_w: f32,
    sidebar_width_explorer_mode: bool,
    /// Icons only (RAIL_W wide); file dialogs start this way.
    sidebar_rail: bool,
    /// The full sidebar shown over the content while the pointer is on the rail (or on it).
    rail_peek: [bool; 2],
    /// The colour the window shows behind the rail (Mica's wallpaper tint), read off the screen
    /// when the full sidebar opens over the content: painted with it, the sidebar looks like the
    /// docked one instead of a neutral grey slab over a tinted window.
    rail_peek_bg: Option<Hsla>,
    /// The full sidebar is out over the content (the state the last frame drew), it is on its way back in, and a number that
    /// changes with every turn (the motions are keyed by it, and a way back in that was overtaken by a new opening ends nothing).
    rail_peek_open: bool,
    rail_peek_closing: bool,
    rail_peek_serial: u64,
    /// The pointer is on the rail, and where it has been resting: the full sidebar opens only once it rests there (the Dock's rule,
    /// `rf_win::dock::thin::Intent`), not for a pointer passing over the rail on its way to the list.
    rail_hovering: bool,
    rail_intent: rf_win::dock::thin::Intent,
    preview_w: f32,
    /// The preview pane at the bottom: its height, the measured row and the debounced write (idle while the pane is at the right).
    preview_dock: preview_dock::Dock,
    /// Debounced settings write after a pane resize.
    _width_save: Option<Task<()>>,
    /// The saved session this window holds (opened from it, or saved under it): its name stands at the far left of the tabs, so the
    /// workspace is known at a glance (a Reddit suggestion, 2026-11-18). Shown only while a session of that name is saved.
    session_name: Option<String>,
    session_label_cache: Option<SessionLabelCache>,
    palette: Option<Entity<crate::command_palette::CommandPalette>>,
    dialog: Option<AnyView>,
    quick_jump: Option<Entity<crate::quick_jump::QuickJump>>,
    quick_jump_return_to_name: bool,
    bulk: Option<Entity<crate::bulk_rename::BulkRename>>,
    /// Last window title / session snapshot we pushed (avoid redundant work every frame).
    last_title: String,
    /// Tab strip scrolling (many tabs): keeps the active tab in view.
    tab_scroll: ScrollHandle,
    sidebar_scroll_hovered: bool,
    /// A file drag rests near the top (-1) or the bottom (1) edge of the sidebar's list, which then scrolls by itself (issue 301).
    sidebar_edge: i8,
    _sidebar_edge_task: Option<Task<()>>,
    tab_scrolled_to: Option<usize>,
    /// Whether the last frame drew the tabs in the column at the left (issue 1790): a change of it starts the other strip at
    /// the top of its own list.
    tabs_vertical: bool,
    /// Last rendered width (logical px) of each tab in `self.tabs`, used for accurate cross-window tab-bar snapping.
    tab_widths: Vec<f32>,
    /// True while a tab dragged from another RustyFiles window is hovering over this window's body.
    ext_tab_drag_over: bool,
    tab_strip_w: f32,
    /// Tab being opened with an animation: (its view, a serial so each opening animates anew).
    tab_anim: Option<(Entity<FolderView>, u64)>,
    tab_anim_serial: u64,
    /// The tab being opened is a NEW tab the user asked for (Ctrl+T, "+"): it is opened even when another tab already shows its folder.
    asked_new_tab: bool,
    /// Settings → "dual_pane_tab_card": the card under a dual-pane tab that names its other pane's folder (see `tab_hovered`), the
    /// tab the pointer rests on while the card waits to open, and a serial so each opening or closing animates anew.
    tab_pane_card: Option<PaneCard>,
    tab_card_wait: Option<u64>,
    tab_card_serial: u64,
    /// Files dragged over an inactive tab: (tab, serial). Held still there, the tab opens.
    drag_hover_tab: Option<(usize, u64)>,
    /// Files are being dragged over the window: the sidebar shows its "drop here to pin" row.
    sidebar_ext_drag: bool,
    /// Settings → "tab_focus_cycle": the tab bar's own keyboard focus, and the tab its Left and Right have come to (its ring shows it).
    tabbar_focus: FocusHandle,
    tabbar_cursor: usize,
    /// Settings → "tab_focus_cycle" with the folder tree off: the sidebar's places (Home, the pins, the drives, the phones…) are a stop
    /// of Tab's round. Its keyboard focus (tracked by no element, as the tab bar's), the row Up and Down have come to, the places in
    /// the order the last drawing of the sidebar made their rows, and the row the ring is drawn on in this drawing.
    sidebar_focus: FocusHandle,
    sidebar_kb: usize,
    sidebar_kb_rows: std::cell::RefCell<Vec<Location>>,
    sidebar_kb_ring: Option<usize>,
    /// Folders dragged over a pinned place's top or bottom edge: they are pinned before (`false`) or after (`true`) it, where a
    /// line shows, as in Explorer's Quick access. Over the rest of the row they go into that folder.
    pin_insert: Option<(PathBuf, bool)>,
    /// Whether the dragged items hold a folder, by the first item's path (asked once a drag, not on every move).
    pin_drag_dirs: Option<(PathBuf, bool)>,
    /// Folders dragged over the Pinned heading: they go before the first pin (this one), where the same line shows.
    pin_header_drop: Option<PathBuf>,
    /// The bookmark whose name is being edited on the bookmarks bar, its text field and the field's events.
    bookmark_rename: Option<(usize, Entity<InputState>, Subscription)>,
    /// With "live" dragging on the bookmarks bar, where what is dragged over it would land (the others make room).
    bookmark_drop: Option<bookmarks_bar::DropPreview>,
    /// How many bookmarks fit on the bar, measured after the last painting (`None`: all of them): the rest go behind its » button.
    bookmarks_fit: Option<usize>,
    /// The sidebar's folder tree (empty unless the setting is on).
    side_tree: sidebar_tree::Holder,
    /// The libraries opened in the sidebar to their folders (Discussion 710), by their `.library-ms` file.
    open_libraries: std::collections::HashSet<PathBuf>,
    /// This window answers another app's Open/Save dialog (see `picker`).
    picker: Option<std::rc::Rc<crate::picker::PickSession>>,
    /// The menu of an address bar arrow that is open, and the folder it lists (`None`: the drives). While it is open, resting on
    /// another arrow opens that one's menu, as in Explorer (Discord, 2026-12-13).
    crumb_open: Option<(Option<PathBuf>, Entity<crate::fluent_menu::MenuView>)>,
    /// Counts the dialog's size changes: only the last one is kept (`set_picker`).
    picker_size_gen: u64,
    /// Window width from the last frame (breadcrumb collapsing).
    viewport_w: f32,
    /// The address box's width for the path as last laid out (logical px; 0 before the first layout): what the breadcrumb folds its
    /// leading folders to fit (issue 164: a guess from the window's width folded them with room to spare).
    crumb_room: std::rc::Rc<std::cell::Cell<f32>>,
    /// HyperDownload is installed: the sidebar has its row (looked at on start and when the Add-ons page changes something).
    hd_installed: bool,
    /// The tab being opened now stays a single pane whatever "Open new tabs in dual pane" says (`open_tab_selecting`).
    single_pane_once: bool,
    /// `addons::CHANGES` when `hd_installed` was looked at.
    hd_seen: u64,
    last_session: Vec<String>,
    _bulk_sub: Option<Subscription>,
    _palette_sub: Option<Subscription>,
    _quick_jump_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

/// Every open main window's workspace, so app-level events (a second launch) can reach one.
#[derive(Default)]
pub struct OpenWorkspaces(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);
impl Global for OpenWorkspaces {}

pub(crate) fn show_dialog(title: &'static str, form: impl rf_ui::dialog::Form, window: &mut Window, cx: &mut App) {
    let Some(owner) = cx.try_global::<OpenWorkspaces>().and_then(|all| all.0.iter()
        .find(|(handle, _)| *handle == window.window_handle()).and_then(|(_, ws)| ws.upgrade())) else { return };
    owner.update(cx, |this, cx| {
        if this.dialog.is_some() { return; }
        let owner = cx.weak_entity();
        this.dialog = Some(rf_ui::dialog::Dialog::open(form, title, t!("İptal"), t!("Tamam"),
            crate::folder_view::scrollbar_mode(), window, cx, move |cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.dialog = None;
                    cx.notify();
                });
            }));
        cx.notify();
    });
}

/// The windows that are an Open / Save dialog. Kept outside the workspaces on purpose: `browser_windows` runs while a workspace is
/// being drawn or updated, and GPUI panics when an entity is read in that state (the program closed on its first frame, issue 4948).
#[derive(Default)]
struct PickerWindows(std::collections::HashSet<WindowId>);
impl Global for PickerWindows {}

#[derive(Clone)]
struct MainPlacement {
    bounds: [f32; 5],
    display: Option<(String, [f32; 2])>,
}

impl MainPlacement {
    fn capture(window: &Window, cx: &App) -> Option<Self> {
        // A closing window is still told its bounds changed after the HWND is gone: closing deactivates it, GPUI hands the
        // deactivation over in a task that runs after DestroyWindow, and that handler always calls `bounds_changed`. The
        // placement cannot be read then (every closed window logged "failed to get window placement: Invalid window handle"),
        // and the one kept while the window was alive is the one to save (issue 1380).
        // SAFETY: IsWindow only asks whether the handle still names a window.
        #[cfg(windows)]
        if Workspace::hwnd(window).is_some_and(|h| !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(windows::Win32::Foundation::HWND(h as _))) }.as_bool()) {
            return None;
        }
        let (b, max) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (b, 0.),
            WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, 1.),
        };
        if b.size.width < px(500.) || b.size.height < px(350.) {
            return None;
        }
        let bounds = [f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height), max];
        let current_display = window.display(cx);
        let display = Workspace::hwnd(window)
            .and_then(rf_win::dock::monitors::monitor_of_window)
            .and_then(|h| {
                let on_monitor = |id| u64::from(id) == h as u64;
                current_display.as_ref().filter(|d| on_monitor(d.id())).cloned()
                    .or_else(|| cx.displays().into_iter().find(|d| on_monitor(d.id())))
            })
            .or(current_display)
            .and_then(|d| {
                let offset = b.origin - d.bounds().origin;
                Some((d.uuid().ok()?.to_string(), [f32::from(offset.x), f32::from(offset.y)]))
            });
        Some(Self { bounds, display })
    }

    fn apply(self, settings: &mut crate::settings::Settings) {
        settings.window = Some(self.bounds);
        settings.window_display = self.display;
    }
}

#[derive(Default)]
struct MainPlacements(std::collections::HashMap<WindowId, MainPlacement>);
impl Global for MainPlacements {}

fn remember_placement(window: &Window, cx: &mut App) {
    if let Some(placement) = MainPlacement::capture(window, cx) {
        cx.default_global::<MainPlacements>().0.insert(window.window_handle().window_id(), placement);
    }
}

pub(crate) fn save_closed_placement(id: WindowId, cx: &mut App) {
    if let Some(placement) = cx.default_global::<MainPlacements>().0.remove(&id) {
        cx.update_global::<crate::settings::Settings, _>(|s, _| placement.apply(s));
        cx.global::<crate::settings::Settings>().save();
    }
}

/// A second launch forwarded its argument: open it as a tab in the most recent live window
/// and bring that window up; with no window left, open a new one.
/// Taskbar jump list: "New window" / "New tab" and the pinned folders. Rewritten only when the
/// pins or the language change; test runs (several instances) leave the user's list alone.
fn update_jump_list(places: &crate::places::Places) {
    static LAST: std::sync::Mutex<Option<(Vec<(String, PathBuf)>, Vec<(String, PathBuf)>, [&'static str; 4])>> = std::sync::Mutex::new(None);
    if !places.loaded || !places.extras_loaded || std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() || std::env::var_os("RUSTYFILES_INSTANCE").is_some() {
        return;
    }
    // as the sidebar shows them: a built in title in the UI language and a folder name as it is
    let pins: Vec<(String, PathBuf)> = places.pinned.iter().map(|p| (crate::places::pin_title(p), p.path.clone())).collect();
    // the folders used last (Windows' recent items), without the pinned ones
    let recent: Vec<(String, PathBuf)> = places
        .recent
        .iter()
        .filter(|r| r.is_dir && !pins.iter().any(|(_, p)| *p == r.target))
        .take(6)
        .map(|r| (rf_win::localized::label_if_known(&r.target).map_or_else(|| r.name.clone(), |l| l.to_string()), r.target.clone()))
        .collect();
    let labels = [t!("Yeni pencere"), t!("Yeni sekme"), t!("Sabitlenenler"), t!("Son klasörler")];
    {
        let mut last = LAST.lock().unwrap();
        if last.as_ref() == Some(&(pins.clone(), recent.clone(), labels)) {
            return;
        }
        *last = Some((pins.clone(), recent.clone(), labels));
    }
    let Ok(exe) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) else { return };
    // A run of changes is ONE write: of the last of them, a moment after it (`TURN` says which change is the last). WHY: the recent
    // folders can change several times within a second (nine times in five seconds in a user's log), every change started a write
    // on a thread of its own, and the writes collided ("unable to remove the file to be replaced", see `rf_win::jumplist::set`).
    use std::sync::atomic::Ordering::Relaxed;
    static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let turn = TURN.fetch_add(1, Relaxed) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(JUMP_LIST_SETTLE);
        if TURN.load(Relaxed) != turn {
            return;
        }
        let tasks = [(labels[0], rf_win::jumplist::NEW_WINDOW_ARG), (labels[1], "")];
        let cats = [(labels[2].to_string(), pins), (labels[3].to_string(), recent)];
        if let Err(e) = rf_win::jumplist::set(&exe, &tasks, &cats) {
            // (not written: the next look at the places writes it, even when nothing has changed by then)
            if TURN.load(Relaxed) == turn {
                *LAST.lock().unwrap() = None;
            }
            // one warning in a run of the app: where the list cannot be written at all (a policy), every try would add a line
            if WARNED.swap(true, Relaxed) {
                log::debug!("jump list: {e:#}");
            } else {
                log::warn!("jump list: {e:#}");
            }
        }
    });
}

/// How long the jump list waits after a change of its content before it is written (see `update_jump_list`).
const JUMP_LIST_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);

/// Settings, asked for from outside a window (DirectLook's tray icon, the tray menu, a start with `--settings=<page>`): the window
/// that has Settings open comes forward on that tab; otherwise a Settings tab is opened in an existing window (issue 3376), and
/// a new window is opened only when none is open. Says whether the request is taken care of (see `route_ipc_shown`).
pub fn show_settings(cx: &mut App) -> bool {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    let mut fallback: Option<(AnyWindowHandle, Entity<Workspace>)> = None;
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        let (is_picker, tab) = {
            let w = ws.read(cx);
            // (an Open/Save picker is another app's dialog, as in `route_ipc_shown`)
            (w.picker.is_some(), w.tabs.iter().position(|t| matches!(t.view().read(cx).location(), Location::Settings)))
        };
        if is_picker {
            continue;
        }
        if fallback.is_none() {
            fallback = Some((handle, ws.clone()));
        }
        let Some(tab) = tab else { continue };
        let shown = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.activate(tab, window, cx));
                window.activate_window();
            })
            .is_ok();
        if shown {
            return true;
        }
    }
    if let Some((handle, ws)) = fallback {
        let shown = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.open_tab(Location::Settings, window, cx));
                window.activate_window();
            })
            .is_ok();
        if shown {
            return true;
        }
    }
    crate::open_main_window_made(Some(Location::Settings), None, None, cx)
}

/// The "What's new" page, asked for from outside a window (the About page's row, the one-time offer after an update): the tab that
/// shows it comes forward, else a tab is opened in the window that was opened last (an Open / Save picker is another app's dialog,
/// as in `show_settings`), else a window is. Says whether it is taken care of.
pub fn show_whats_new(cx: &mut App) -> bool {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let shown = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.open_tab(Location::WhatsNew, window, cx));
                window.activate_window();
            })
            .is_ok();
        if shown {
            return true;
        }
    }
    crate::open_main_window_made(Some(Location::WhatsNew), None, None, cx)
}

/// Whether `path` lives on drive `letter` (`E:\…`, `\\?\E:\…`).
pub fn on_drive(path: &std::path::Path, letter: char) -> bool {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut c = s.chars();
    matches!((c.next(), c.next()), (Some(l), Some(':')) if l.eq_ignore_ascii_case(&letter))
}

/// Windows asks to eject `letter` ("Safely remove", eject from our sidebar or Explorer): every
/// window lets go of it — panes on that drive go Home (their folder watchers, size walks and
/// listings stop), its previews close, queued thumbnails are dropped.
pub fn release_drive(letter: char, cx: &mut App) {
    // the name index too: a drive with no change journal (exFAT) is followed with a watcher on its root, which held it (issue 622)
    rf_win::indexer::release_drive(letter);
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let _ = handle.update(cx, |_, _, cx| ws.update(cx, |w, cx| w.release_drive(letter, cx)));
    }
}

/// `paths` are about to be deleted, moved or renamed: nothing of ours may hold a handle under them, or Windows refuses the move
/// of a folder (the Recycle Bin is a move) with "Folder Access Denied" (issue 1236). In every window the folder tree closes its
/// open folders there and a pane showing a folder inside goes to the folder above. Call it from no update of a window or a
/// workspace (a deferred call, a task): it updates them all.
pub fn release_paths(paths: &[PathBuf], cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let _ = handle.update(cx, |_, _, cx| ws.update(cx, |w, cx| w.release_paths(paths, cx)));
    }
}

/// Updates every open workspace's sidebar Recycle Bin icon state (`full`) when bin contents change.
pub(crate) fn set_recycle_full(full: bool, cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (_, ws) in list {
        if let Some(ws) = ws.upgrade() {
            let places = ws.read(cx).places.clone();
            places.update(cx, |places, cx| places.set_recycle_full(full, cx));
        }
    }
}

/// Something was recycled: every pane showing the Recycle Bin (any tab, any window) reads it again (issue 609).
pub(crate) fn reload_bins(cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (_, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let (views, places) = {
            let w = ws.read(cx);
            let views: Vec<Entity<FolderView>> = w.tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
            (views, w.places.clone())
        };
        for v in views {
            v.update(cx, |v, cx| v.reload_bin(cx));
        }
        places.update(cx, |places, cx| places.refresh_recycle_icon(cx));
    }
}

/// The disk analyses that are open (any tab, any window).
pub(crate) fn open_analyses(cx: &App) -> Vec<Entity<crate::disk_usage::DiskUsageView>> {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    let mut found = Vec::new();
    for ws in list.iter().filter_map(|(_, ws)| ws.upgrade()) {
        for t in &ws.read(cx).tabs {
            found.extend(std::iter::once(&t.left).chain(&t.right).filter_map(|v| v.read(cx).analysis()));
        }
    }
    found
}

#[cfg(windows)]
pub(crate) fn reread_cloud(folders: &std::collections::HashSet<PathBuf>, cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (_, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let views: Vec<_> = ws.read(cx).tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
        for view in views {
            if view.read(cx).location().cloud_address().is_some_and(|p| folders.contains(p)) {
                view.update(cx, |v, cx| v.refresh(cx));
            }
        }
    }
}

/// A transfer or a deletion is over: every pane (of any tab, of any window) that shows a folder it changed reads it again where the system's change
/// notices can't be relied on, and so does the folder tree.
pub(crate) fn reread_touched(touched: &rf_core::touched::Touched, cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    // the sizes remembered for the changed folders and every folder above them, also where no pane shows them now (issue 965: a
    // deletion in a subfolder, then Back, showed the parent's old size)
    for d in touched.all_dirs() {
        rf_win::foldersize::shared_cache().invalidate_up(&d);
    }
    let dirs = touched.remote_dirs();
    for (_, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let (views, tree) = {
            let w = ws.read(cx);
            let views: Vec<Entity<FolderView>> = w.tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
            (views, w.side_tree.view())
        };
        for v in views {
            v.update(cx, |v, cx| v.reread_touched(touched, cx));
        }
        if let Some(tree) = tree.filter(|_| !dirs.is_empty()) {
            tree.update(cx, |t, cx| t.reread(&dirs, cx));
        }
    }
}

/// An operation of ours rewrote `archive` (a paste, a deletion, a rename, a new folder): every pane (of any tab, of any window) on the
/// archive or on a folder in it reads it again. No change notice can be waited for there — a pane's path inside an archive is not a
/// folder on the disk — and the archive's date may not even move.
pub(crate) fn reread_archive(archive: &Path, cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (_, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let views: Vec<Entity<FolderView>> = ws.read(cx).tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
        for v in views {
            v.update(cx, |v, cx| v.reread_archive(archive, cx));
        }
    }
}

/// Whether any app window (not a menu / flyout popup) is still open.
/// The open main windows (not Settings, DirectLook or popups).
pub fn main_windows(cx: &App) -> Vec<AnyWindowHandle> {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>()
        .map(|g| open.into_iter().filter(|w| g.0.iter().any(|(h, ws)| ws.upgrade().is_some() && w.window_id() == h.window_id())).collect())
        .unwrap_or_default()
}

/// The browser windows that draw a transfer strip or card. A picker window draws neither.
pub(crate) fn browser_windows(cx: &App) -> Vec<AnyWindowHandle> {
    let open = cx.windows();
    let pickers = cx.try_global::<PickerWindows>();
    cx.try_global::<OpenWorkspaces>()
        .map(|g| {
            open.into_iter()
                .filter(|w| {
                    !pickers.is_some_and(|p| p.0.contains(&w.window_id()))
                        && g.0.iter().any(|(h, ws)| ws.upgrade().is_some() && w.window_id() == h.window_id())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The folders open in the tabs of rustyfiles' windows (not an Open / Save dialog's), each once, in the order of the windows and their
/// tabs. Issue 226: the dialog offers them as tabs of its own, one click away.
pub(crate) fn open_folders(cx: &App) -> Vec<PathBuf> {
    let open = cx.windows();
    let mut out: Vec<PathBuf> = Vec::new();
    let Some(all) = cx.try_global::<OpenWorkspaces>() else { return out };
    for (h, ws) in &all.0 {
        let Some(ws) = ws.upgrade() else { continue };
        if !open.iter().any(|w| w.window_id() == h.window_id()) {
            continue;
        }
        let ws = ws.read(cx);
        if ws.picker.is_some() {
            continue;
        }
        for t in &ws.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                if let Some(p) = v.read(cx).location().path() {
                    let p = p.to_path_buf();
                    if !out.iter().any(|o| o.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

/// Like [`open_folders`], but puts each window's active tab first (most recently created window first)
/// so Quick Jump (`Ctrl+G`) defaults to the folder the user was just looking at.
/// `exclude` skips the caller's own workspace entity so calling inside a `Workspace` update never re-borrows it.
pub(crate) fn open_folders_active_first(exclude: Option<EntityId>, cx: &App) -> Vec<PathBuf> {
    let open = cx.windows();
    let mut out: Vec<PathBuf> = Vec::new();
    let Some(all) = cx.try_global::<OpenWorkspaces>() else { return out };
    let mut push_unique = |p: PathBuf| {
        if !out.iter().any(|o| o.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
            out.push(p);
        }
    };
    let live: Vec<_> = all
        .0
        .iter()
        .rev()
        .filter_map(|(h, ws)| {
            let ws = ws.upgrade()?;
            if exclude == Some(ws.entity_id()) || !open.iter().any(|w| w.window_id() == h.window_id()) || ws.read(cx).picker.is_some() {
                return None;
            }
            Some(ws)
        })
        .collect();
    for ws in &live {
        if let Some(p) = ws.read(cx).active_tab().read(cx).location().path() {
            push_unique(p.to_path_buf());
        }
    }
    for ws in &live {
        for t in &ws.read(cx).tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                if let Some(p) = v.read(cx).location().path() {
                    push_unique(p.to_path_buf());
                }
            }
        }
    }
    out
}

pub fn any_main_window(cx: &App) -> bool {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>()
        .is_some_and(|g| g.0.iter().any(|(h, ws)| ws.upgrade().is_some() && open.iter().any(|w| w.window_id() == h.window_id())))
}

pub(crate) const WIN_E_ARG: &str = "--win-e";
pub(crate) const WIN_E_PLACE: &str = "shell:MyComputerFolder";

/// Where Win+E opens: the place File Explorer's own "Open File Explorer to" names (`Explorer\Advanced\LaunchTo`).
pub(crate) fn win_e_place() -> &'static str {
    #[cfg(windows)]
    let launch_to = windows_registry::CURRENT_USER.open(rf_core::desktop::virtuals::KEY_ADVANCED).and_then(|k| k.get_u32("LaunchTo")).ok();
    #[cfg(not(windows))]
    let launch_to = None;
    win_e_place_for(launch_to)
}

/// `LaunchTo` 2 is Home; 1, other values and no value keep This PC, the place Win+E opened before it was read.
fn win_e_place_for(launch_to: Option<u32>) -> &'static str {
    match launch_to {
        Some(2) => rf_core::history::HOME_SHELL_PARSING,
        _ => WIN_E_PLACE,
    }
}

/// A second launch's message that asks for a file to be shown selected in its folder
/// (`rustyfiles /select,<file>`, like Explorer).
pub const SELECT_PREFIX: &str = "\u{1}select:";

/// A file to select in the window that just opened its folder ("Show in folder" from another app,
/// see rf_win::shell_window): selected in place, or its folder opened when no window shows it.
pub const SELECT_HERE_PREFIX: &str = "\u{1}select-here:";

/// A file to show selected from inside rustyfiles itself (the Downloads page's "Show in folder"): a new tab of the last window,
/// even with "open folders from other programs in a new window" on, which is about other programs (HyperDownload issue 1).
pub const SELECT_TAB_PREFIX: &str = "\u{1}select-tab:";

/// A second launch on a shell folder (a phone, Network…) reaches the running window as this
/// prefix plus the folder's parsing name (and, in a saved session, a tab and its name).
pub const SHELL_PREFIX: &str = "rustyfiles-shell:";

/// How a tab is kept in the saved session: a folder's path, a search's folder, the Recycle Bin,
/// Downloads, Settings and shell folders (a phone…) by name; other places come back as Home ("").
fn session_text(loc: &Location) -> String {
    // An @ in a remote name is not the end of a URL password.
    if let Some(folder) = loc.cloud_address().and_then(rf_core::hyperdrive::CloudPath::parse) {
        return folder.address().to_string_lossy().into_owned();
    }
    match loc {
        Location::Path(p) => rf_core::history::redact_credentials(&p.to_string_lossy()),
        Location::Search { root, .. } => root.to_string_lossy().into_owned(),
        Location::RecycleBin => "shell:RecycleBinFolder".into(),
        Location::Downloads => "rustyfiles:downloads".into(),
        // (a Settings tab came back as Home after a restart, Discord 2026-12-20)
        Location::Settings => "rustyfiles:settings".into(),
        Location::Shell { parsing, name } => format!("{SHELL_PREFIX}{parsing}\t{name}"),
        _ => String::new(),
    }
}

/// What the session keeps of the tabs: the left pane of each, and for the tabs that are split the right pane with whether it had
/// the focus. `tabs` is each tab's left place and, when it is split, its right place and that flag.
fn session_record(tabs: &[(Location, Option<(Location, bool)>)]) -> (Vec<String>, Vec<crate::settings::SessionPane>) {
    let left = tabs.iter().map(|(l, _)| session_text(l)).collect();
    let panes = tabs
        .iter()
        .enumerate()
        .filter_map(|(tab, (_, right))| right.as_ref().map(|(loc, active)| crate::settings::SessionPane { tab, location: session_text(loc), active: *active }))
        .collect();
    (left, panes)
}

/// Where a place written by [`session_text`] leads back to.
fn session_place(text: &str) -> Location {
    if text.is_empty() { Location::Home } else { parse_launch(text).0 }
}

/// The second panes to open again when `tabs` tabs came back: for each tab that exists the first pane the record names for it (a
/// record from a session with more tabs, or one edited by hand, must not open a pane for a tab that is not there or two for one).
fn panes_to_restore(panes: &[crate::settings::SessionPane], tabs: usize) -> Vec<(usize, Location, bool)> {
    let mut seen = std::collections::BTreeSet::new();
    panes.iter().filter(|p| p.tab < tabs && seen.insert(p.tab)).map(|p| (p.tab, session_place(&p.location), p.active)).collect()
}

/// The tabs that are pinned or named, as the session keeps them. `tabs` is each tab's (pinned, name).
fn tab_marks(tabs: &[(bool, Option<String>)]) -> Vec<crate::settings::SessionTabMark> {
    tabs.iter()
        .enumerate()
        .filter(|(_, (pinned, name))| *pinned || name.is_some())
        .map(|(tab, (pinned, name))| crate::settings::SessionTabMark { tab, pinned: *pinned, name: name.clone().unwrap_or_default() })
        .collect()
}

/// What the marks of a session give back for `tabs` tabs: each tab's (pinned, name). A mark of a tab that is not there is dropped, a
/// blank name is no name, and only the tabs from the left end on that are all marked pinned stay pinned: pinned tabs are a group at
/// the left end, and a record edited by hand (or from a session with fewer tabs) must not leave one behind an unpinned tab.
fn marks_to_restore(marks: &[crate::settings::SessionTabMark], tabs: usize) -> Vec<(bool, Option<String>)> {
    let mut out: Vec<(bool, Option<String>)> = vec![(false, None); tabs];
    for m in marks.iter().filter(|m| m.tab < tabs) {
        let name = m.name.trim();
        out[m.tab] = (m.pinned, (!name.is_empty()).then(|| name.to_string()));
    }
    let mut run = true;
    for t in out.iter_mut() {
        run &= t.0;
        t.0 = run;
    }
    out
}

/// Where tab `ix` ends up when it is pinned or unpinned: the end of the pinned group when pinned, the start of the unpinned tabs when
/// unpinned. Both are the number of OTHER pinned tabs (pinned tabs are always the first ones).
fn pin_destination(pinned: &[bool], ix: usize) -> usize {
    pinned.iter().enumerate().filter(|(i, p)| **p && *i != ix).count()
}

/// Where a dragged tab may be dropped: pinned tabs stay among the pinned ones, the others behind them (a drop on the wrong side goes to
/// the nearest place on the right one).
fn drag_destination(pinned: &[bool], from: usize, to: usize) -> usize {
    let group = pinned.iter().filter(|p| **p).count();
    let last = pinned.len().saturating_sub(1);
    if pinned.get(from).copied().unwrap_or(false) { to.min(group.saturating_sub(1)) } else { to.clamp(group, last) }
}

/// Where a tab opened from tab `from` (`me`) goes: right after it, and after the tabs opened from it that nobody has looked at yet, so
/// that several opened in a row keep their order. Never among the pinned ones.
fn beside_slot<K: PartialEq>(pinned: &[bool], openers: &[Option<K>], from: usize, me: &K) -> usize {
    let start = (from + 1).max(pinned.iter().filter(|p| **p).count());
    start + openers.iter().skip(start).take_while(|o| o.as_ref() == Some(me)).count()
}

/// The tabs "Close other tabs" closes with `keep` in front: all but `keep`, and pinned tabs stay.
fn others_to_close(pinned: &[bool], keep: usize) -> Vec<usize> {
    (0..pinned.len()).filter(|i| *i != keep && !pinned[*i]).collect()
}

/// The tabs "Close tabs to the right / left" of `ix` closes; pinned tabs stay.
fn side_to_close(pinned: &[bool], ix: usize, right: bool) -> Vec<usize> {
    let range = if right { ix + 1..pinned.len() } else { 0..ix.min(pinned.len()) };
    range.filter(|i| !pinned[*i]).collect()
}

/// What tells that the session has to be written again: the places of all panes (not which pane has the focus: a click from one
/// pane to the other is not worth a write of the settings file; the focus is written when the places change and at exit).
fn session_key(left: &[String], panes: &[crate::settings::SessionPane], marks: &[crate::settings::SessionTabMark]) -> Vec<String> {
    left.iter()
        .cloned()
        .chain(panes.iter().map(|p| format!("\u{1}{}\u{1}{}", p.tab, p.location)))
        .chain(marks.iter().map(|m| format!("\u{2}{}\u{2}{}\u{2}{}", m.tab, m.pinned, m.name)))
        .collect()
}

/// A folder of a portable device (a phone over MTP) or another shell namespace extension, named by a parsing name: what F5 and F6
/// copy to and from. Not This PC, whose items are the drives.
fn is_device_folder(loc: &Location) -> bool {
    matches!(loc, Location::Shell { parsing, .. } if parsing.starts_with("::") && !loc.is_this_pc())
}

/// Drives appear in This PC under a localized label. Keep the root as the key for that row.
pub(crate) fn selection_for(p: &Path) -> Option<(Location, String)> {
    if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
        return Some((Location::Path(dir.to_path_buf()), name.to_string_lossy().into_owned()));
    }
    #[cfg(windows)]
    if p.is_absolute() && p.parent().is_none()
        && let Some(std::path::Component::Prefix(prefix)) = p.components().next()
        && let std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) = prefix.kind()
    {
        return Some((Location::this_pc(), format!("{}:\\", letter as char)));
    }
    None
}

/// What a launch message opens: a folder (or Home), and maybe a name to select there.
pub fn parse_launch(msg: &str) -> (Location, Option<String>) {
    let m = msg.trim();
    let m = if m == WIN_E_ARG { win_e_place() } else { m };
    if let Some(rest) = m.strip_prefix(SHELL_PREFIX) {
        let (parsing, name) = rest.split_once('\t').unwrap_or((rest, ""));
        return (Location::Shell { parsing: parsing.to_string(), name: name.to_string() }, None);
    }
    if let Some(loc) = Location::from_shell_name(m) {
        return (loc, None);
    }
    // a shell folder named by its parsing name (a phone's folder, as the Status Center's "Open destination" hands it): not a path
    if m.starts_with("::") {
        return (Location::Shell { parsing: m.to_string(), name: String::new() }, None);
    }
    if let Some((parent, name)) = m.strip_prefix(SELECT_PREFIX).and_then(|file| selection_for(Path::new(file))) {
        return (parent, Some(name));
    }
    if m.is_empty() { (Location::Home, None) } else { (Location::Path(PathBuf::from(m)), None) }
}

/// The list that owns the picture DirectLook shows: the one whose shown item is `showing`. None when no list holds it
/// (opened from Explorer, or the list was closed since) or when nothing is followed yet.
fn look_owner_index(showing: Option<&std::path::Path>, targets: &[Option<PathBuf>]) -> Option<usize> {
    let showing = showing?;
    targets.iter().position(|t| t.as_deref() == Some(showing))
}

/// DirectLook asked for the next or the previous item (an arrow key in its window): the list it shows the picture of moves its
/// selection by one and DirectLook is sent the item now selected. Only while DirectLook was opened from our list.
fn step_quick_look(forward: bool, cx: &mut App) {
    if !crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let showing = LOOK_FOLLOWED.lock().unwrap().clone();
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    // Every list that could be the one the picture came from: each window's tabs, the tab in front first, and in a dual pane the
    // pane that has the focus first.
    let mut lists: Vec<(AnyWindowHandle, Entity<FolderView>)> = Vec::new();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        let ws = ws.read(cx);
        // an Open/Save picker is another program's dialog: never its list
        if ws.picker().is_some() {
            continue;
        }
        let active = ws.active_tab_index();
        let (mut front, mut rest) = (Vec::new(), Vec::new());
        for (ix, (view, other)) in ws.tab_panes().into_iter().enumerate() {
            let side = if ix == active { &mut front } else { &mut rest };
            side.push(view);
            if let Some(other) = other {
                side.push(other);
            }
        }
        // so that a picture no list claims steps from the list it used to step from: the tab in front of the newest window
        for view in front.into_iter().chain(rest) {
            lists.push((handle, view));
        }
    }
    // The list the picture belongs to is the one holding that file. WHY: the step used to go to the front tab of the newest
    // window, so with a second tab or window opened since (or looked at) it moved that one's selection instead — and when
    // nothing was selected there, nothing happened at all and the picture stayed however many times an arrow was pressed.
    let targets: Vec<Option<PathBuf>> =
        lists.iter().map(|(_, v)| {
            let tab = v.read(cx);
            #[cfg(windows)]
            if let Some((_, _, file, _, _)) = tab.cloud_file() { return Some(file.address()); }
            tab.preview_target().map(|(p, _)| p)
        }).collect();
    if let Some(ix) = look_owner_index(showing.as_deref(), &targets) {
        let owner = lists.remove(ix);
        lists.insert(0, owner);
    }
    let Some((handle, view)) = lists.into_iter().next() else { return };
    let done = handle
        .update(cx, |_, _, cx| {
            view.update(cx, |v, cx| {
                v.step_selection(forward, cx);
                #[cfg(windows)]
                if v.cloud_file().is_some() { cx.emit(FolderEvent::CloudFollow); }
            });
            view.read(cx).preview_target()
        })
        .ok();
    if let Some((path, e)) = done.flatten() {
        *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
        crate::archive_view::look_send(path, e.size, true);
    }
}

/// Writes every open main window's session and placement into the settings, as closing a window does (a restart quits without
/// closing them, and the new process opened at the place the window had at its LAST close: seen in a test copy).
/// The open windows of the file manager, each with its workspace (the state API reads them, issue 690).
pub(crate) fn open_workspaces(cx: &App) -> Vec<(AnyWindowHandle, WeakEntity<Workspace>)> {
    cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default()
}

/// Every window's sidebar reads its places again (a drive renamed in Properties: issue 729, the old name stayed until a restart).
pub fn refresh_places_everywhere(cx: &mut App) {
    for (_, ws) in open_workspaces(cx) {
        if let Some(ws) = ws.upgrade() {
            ws.update(cx, |w, cx| w.places.update(cx, |p, cx| p.refresh(cx)));
        }
    }
}

/// When a main window was last asked to close (its close button, Alt+F4): what [`close_took`] measures from.
static CLOSE_ASKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// Main windows that were asked to close and may still be on their way out (the window handle, when).
static CLOSING: std::sync::Mutex<Vec<(isize, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());

/// How long a window that was asked to close is taken for one that is going.
const CLOSING_TTL: std::time::Duration = std::time::Duration::from_secs(30);

fn mark_closing(hwnd: isize) {
    if let Ok(mut g) = CLOSING.lock() {
        let now = std::time::Instant::now();
        g.retain(|(_, t)| now.saturating_duration_since(*t) < CLOSING_TTL);
        g.push((hwnd, now));
    }
}

/// Pure part of [`going_away`]: whether `hwnd` is among the windows asked to close at `now`.
fn closing_has(list: &[(isize, std::time::Instant)], hwnd: isize, now: std::time::Instant) -> bool {
    hwnd != 0 && list.iter().any(|(h, t)| *h == hwnd && now.saturating_duration_since(*t) < CLOSING_TTL)
}

/// Whether a main window is on its way out: its close is queued, was asked for and has not finished, or the window is gone already.
/// WHY: a request that is answered by such a window is lost with it (the window closes right after, and no window is left to show the
/// request). Only the UI thread can look into a window's queue: call it from there.
pub(crate) fn going_away(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let asked = CLOSING.lock().is_ok_and(|g| closing_has(&g, hwnd, std::time::Instant::now()));
    asked || !rf_win::window::exists(hwnd) || rf_win::window::close_pending(hwnd)
}

fn note_close_asked() {
    if let Ok(mut g) = CLOSE_ASKED.lock() {
        *g = Some(std::time::Instant::now());
    }
}

/// How long ago the window that has just gone was asked to close; asked once.
pub(crate) fn close_took() -> Option<std::time::Duration> {
    CLOSE_ASKED.lock().ok().and_then(|mut g| g.take()).map(|t| t.elapsed())
}

/// Runs one step of closing a window and says so in the log when it held the window for long. WHY: two users report a window that
/// takes one to two seconds to close once it has stood open for a while (issue 3699), with "ui held" in their logs and nothing that
/// names the step; here it closes in 6 ms whatever is tried. A reporter's log holds warnings only, so a slow step is a warning.
fn timed_close_step<R>(what: &str, f: impl FnOnce() -> R) -> R {
    let t = std::time::Instant::now();
    let r = f();
    let ms = t.elapsed().as_millis();
    if ms >= 150 {
        log::warn!("close: {what} took {ms} ms");
    }
    r
}

/// Every window, for quit paths that never go through `on_window_should_close` (see `save_and_quit`).
pub(crate) fn hide_all_windows(cx: &mut App) {
    for w in cx.windows() {
        let _ = w.update(cx, |_, window, _| Workspace::hide_window(window));
    }
}

pub fn save_all_sessions(cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let _ = handle.update(cx, |_, window, cx| {
            ws.update(cx, |w, cx| w.save_session(window, cx));
        });
    }
}

/// A saved session waiting for the window that opens it (`open_named_session` -> `Workspace::new`).
static PENDING_NAMED: std::sync::Mutex<Option<crate::settings::NamedSession>> = std::sync::Mutex::new(None);

/// Opens the session saved as `name` in a new window.
pub fn open_named_session(name: &str, cx: &mut App) {
    let Some(session) = cx.global::<crate::settings::Settings>().saved_sessions.iter().find(|s| s.name == name).cloned() else { return };
    *PENDING_NAMED.lock().unwrap() = Some(session);
    crate::open_main_window(None, None, None, cx);
    // (a window that could not open leaves nothing waiting for the next one)
    PENDING_NAMED.lock().unwrap().take();
}

/// The first "Oturum N" (N from 1) that no saved session has.
fn free_session_name(taken: &[String]) -> String {
    (1..).map(|n| format!("{} {n}", t!("Oturum"))).find(|n| !taken.contains(n)).unwrap_or_default()
}

/// The saved sessions after saving `session`: one of the same name is replaced where it stood, a new name goes at the end.
fn remember_named(list: &mut Vec<crate::settings::NamedSession>, session: crate::settings::NamedSession) {
    match list.iter_mut().find(|s| s.name.eq_ignore_ascii_case(&session.name)) {
        Some(old) => *old = session,
        None => list.push(session),
    }
}

/// Selects `file` in the newest window whose current tab shows its folder (and brings that window
/// forward); false when none does.
fn select_in_open_folder(file: &std::path::Path, cx: &mut App) -> bool {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { return false };
    let key = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let want = key(dir);
    let name = name.to_string_lossy().into_owned();
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        let view = ws.read(cx).active_view();
        let here = matches!(view.read(cx).location(), Location::Path(p) if key(p) == want);
        if !here {
            continue;
        }
        let name = name.clone();
        if handle
            .update(cx, |_, window, cx| {
                view.update(cx, |v, cx| v.select_now(name, cx));
                window.activate_window();
            })
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// The `/select,` file of the first launch, picked up by the first window.
pub static START_SELECT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// DirectLook'a en son gönderilen dosya (seçim değişince yalnız yenisi gider).
static LOOK_FOLLOWED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// The two files Space compares: exactly two selected, both files. A folder is not compared, nor
/// an item inside an archive (`inside_archive`: it has no path of its own to open).
fn look_pair(selection: &[(PathBuf, bool)], inside_archive: impl Fn(&Path) -> bool) -> Option<(PathBuf, PathBuf)> {
    match selection {
        [(a, false), (b, false)] if !inside_archive(a) && !inside_archive(b) => Some((a.clone(), b.clone())),
        _ => None,
    }
}

/// Two files selected in one pane, for the preview pane to offer their diff (issue 1915): the pair Space gives DirectLook
/// (`look_pair`), the upper one first. A selection of more or fewer, a folder, or an item inside an archive gives none.
fn two_selected_files(tab: &FolderView) -> Option<(PathBuf, PathBuf)> {
    let mut sel = tab.selected.iter().copied();
    let (Some(a), Some(b), None) = (sel.next(), sel.next(), sel.next()) else { return None };
    // (the pane asks at every frame: the list is walked with plain compares and left at the second one)
    let shown: Vec<(PathBuf, bool)> =
        tab.visible.iter().copied().filter(|&ei| ei == a || ei == b).take(2).filter_map(|ei| Some((tab.path_of(ei)?, tab.entries.get(ei as usize)?.is_dir()))).collect();
    look_pair(&shown, |p| crate::archive_view::split_inside(p).is_some())
}

/// The one file selected in a pane (folders and other selections give none).
fn one_selected_file(tab: &FolderView) -> Option<PathBuf> {
    let mut sel = tab.selected.iter().copied();
    let (Some(ei), None) = (sel.next(), sel.next()) else { return None };
    if tab.entries.get(ei as usize)?.is_dir() {
        return None;
    }
    tab.path_of(ei)
}

/// True for a picture that a double click or Enter should show in DirectLook (Settings → DirectLook → "Open pictures in
/// DirectLook") instead of handing it to the system's photo viewer, whose arrows only walk the folder it was given.
pub(crate) fn opens_in_look(path: &std::path::Path, cx: &App) -> bool {
    let s = cx.global::<crate::settings::Settings>();
    s.look_pictures_open
        && s.directlook_enabled
        && path
            .extension()
            .map(|x| x.to_string_lossy().to_lowercase())
            .is_some_and(|x| crate::look::viewers::image::EXTENSIONS.contains(&x.as_str()))
}

/// Shows `path` in DirectLook the way Space does (`toggle_quick_look`): the list keeps its item selected, and the arrows in the
/// preview — the keys and the ones on the picture — step to the items beside it. For `opens_in_look`.
pub(crate) fn open_in_quick_look(path: PathBuf, size: u64) {
    *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
    // an item inside an archive is extracted first
    crate::archive_view::look_send(path, size, false);
    crate::folder_view::QUICK_LOOK_OPEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Ctrl+Enter (`FolderView::open_in_directlook`): `path` in DirectLook, in the preview already open when there is one (Space's
/// Toggle would close it), else in a new one.
pub(crate) fn show_in_quick_look(path: PathBuf, size: u64) {
    let open = crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed);
    *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
    // an item inside an archive is extracted first
    crate::archive_view::look_send(path, size, open);
    crate::folder_view::QUICK_LOOK_OPEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether any non-picker main browser window is currently open.
pub(crate) fn has_browser_window(cx: &App) -> bool {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>().is_some_and(|g| {
        g.0.iter().any(|(h, ws)| {
            ws.upgrade().is_some_and(|w| w.read(cx).picker.is_none())
                && open.iter().any(|w| w.window_id() == h.window_id())
        })
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowStart {
    Default,
    At(Location),
    RestoreAndAdd(Location),
}

impl From<Option<Location>> for WindowStart {
    fn from(start: Option<Location>) -> Self {
        start.map_or(Self::Default, Self::At)
    }
}

pub(crate) fn can_restore_win_e_session(prefs: &crate::settings::Settings) -> bool {
    prefs.run_in_background && prefs.startup == crate::settings::StartupPref::Continue && !prefs.session_tabs.is_empty()
}

/// Only Win+E should inherit the explicit new-tab folder. Keep Explorer's
/// Home/This PC choice as the fallback, and leave explicit shell paths alone.
pub(crate) fn win_e_folder(msg: &str, prefs: &crate::settings::Settings) -> Option<Location> {
    if msg.trim() != WIN_E_ARG { return None; }
    startup_folder(prefs).map(Location::Path)
}

fn forwarded_launch(msg: &str, prefs: &crate::settings::Settings) -> (Location, Option<String>) {
    win_e_folder(msg, prefs).map_or_else(|| parse_launch(msg), |folder| (folder, None))
}

pub(crate) fn startup_folder(prefs: &crate::settings::Settings) -> Option<PathBuf> {
    if prefs.startup != crate::settings::StartupPref::NewTab
        || prefs.new_tab_opens != crate::settings::NewTabOpens::Folder
        || prefs.new_tab_folder.is_empty()
    {
        return None;
    }
    let raw = prefs.new_tab_folder.as_str();
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return None;
    }
    let p = PathBuf::from(raw);
    if rf_win::drives::is_network_path(&p) || !p.is_dir() {
        return None;
    }
    Some(p)
}

fn launch_window_start(msg: &str, has_browser_window: bool, loc: Location, prefs: &crate::settings::Settings) -> WindowStart {
    if !has_browser_window {
        if msg.trim().is_empty() {
            return WindowStart::Default;
        }
        // A Win+E that names a place must not replace the saved tabs when reopening from the background (issue 1516).
        // Clicking This PC asks for the same place by another name (issue 3333): the saved tabs come back and the
        // clicked place is the tab in front, instead of the last tab standing in for it.
        if (msg.trim() == WIN_E_ARG || loc == Location::this_pc() && !msg.starts_with(SELECT_PREFIX)) && can_restore_win_e_session(prefs) {
            return WindowStart::RestoreAndAdd(loc);
        }
    }
    let trimmed = msg.trim();
    if loc == Location::Home && trimmed != WIN_E_ARG && trimmed != WIN_E_PLACE && startup_folder(prefs).is_some() {
        return WindowStart::Default;
    }
    WindowStart::At(loc)
}

/// A request that names no folder: a plain start (empty), Win+E and an explicit Home. With `reuse_window_on_launch` such a request
/// only brings the open window forward: it has nothing to show that the window does not show already. (A plain start was covered
/// already; Win+E, which the Dock and the key layer hand over as `--win-e`, and an explicit Home still got a Home tab each time.)
pub(crate) fn names_no_folder(msg: &str) -> bool {
    let t = msg.trim();
    t.is_empty() || t == WIN_E_ARG || t == rf_core::history::HOME_SHELL_PARSING
}

/// [`names_no_folder`], and with Settings → `this_pc_opens_home` on also a request for This PC (the Dock's This PC and File Explorer
/// buttons, a shortcut to `shell:MyComputerFolder` or `::{20D04FE0-...}`): This PC opens as Home then, so such a request has nothing
/// to show that Home does not, and it got a Home tab per start.
pub(crate) fn names_no_folder_for(msg: &str, this_pc_opens_home: bool) -> bool {
    names_no_folder(msg) || (this_pc_opens_home && !msg.starts_with(SELECT_PREFIX) && parse_launch(msg).0.is_this_pc())
}

pub fn route_ipc(msg: String, cx: &mut App) {
    route_ipc_shown(msg, cx);
}

/// [`route_ipc`], saying whether the request is taken care of: false only when it needed a window and none could be made. The
/// launch of a second process waits for this answer (see `rf_win::handover`) and shows the folder itself on false.
pub fn route_ipc_shown(msg: String, cx: &mut App) -> bool {
    // the dock's "Çıkış" (issue 410)
    if msg.trim() == crate::search_pipe::QUIT_MSG {
        cx.defer(crate::background::quit_all);
        return true;
    }
    // the dock's file search asks this app over the pipe (the dock does not hold the name index), and a window-less start greets it
    if crate::search_pipe::handle_private(&msg, cx.global::<crate::settings::Settings>().name_index) {
        return true;
    }
    // a setting changed from the dock's right-click menu: the open Settings window shows it (issue 2717)
    if let Some(m) = crate::dock::control::MenuSettings::decode(&msg) {
        if crate::dock::control::MenuSettings::of(cx.global::<crate::settings::Settings>()) != m {
            crate::settings::update(cx, move |s| m.apply(s));
        }
        return true;
    }
    if let Some(pipe) = msg.strip_prefix(crate::picker::PICK_PREFIX) {
        crate::picker::begin(pipe.to_string(), cx);
        return true;
    }
    match crate::look::ipc::ToApp::decode(&msg) {
        Some(crate::look::ipc::ToApp::LookClosed) => {
            crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
            *LOOK_FOLLOWED.lock().unwrap() = None;
            crate::quick_search::preview_closed(cx);
            return true;
        }
        Some(crate::look::ipc::ToApp::Step(forward)) => {
            step_quick_look(forward, cx);
            return true;
        }
        Some(crate::look::ipc::ToApp::OpenSettings) => {
            crate::settings_view::open_page(crate::settings_view::Page::Look, cx);
            return show_settings(cx);
        }
        None => {}
    }
    // `rustyfiles --settings=<page>` while rustyfiles runs (the Dock's "Dock settings", its control centre)
    if let Some(page) = msg.strip_prefix(crate::settings_view::OPEN_PAGE_PREFIX) {
        crate::settings_view::open_place(crate::settings_nav::place_from_arg(page.trim()), cx);
        return show_settings(cx);
    }
    if let Some(file) = msg.strip_prefix(SELECT_HERE_PREFIX) {
        if !select_in_open_folder(std::path::Path::new(file), cx) {
            return route_ipc_shown(format!("{SELECT_PREFIX}{file}"), cx);
        }
        return true;
    }
    if msg.trim() == rf_win::jumplist::NEW_WINDOW_ARG {
        let start = untargeted_launch_tab(cx.global::<crate::settings::Settings>());
        return crate::open_main_window_made(Some(start), None, None, cx);
    }
    if msg.trim() == crate::downloads_view::LAUNCH_ARG {
        crate::downloads_view::open_window(cx);
        return true;
    }
    if msg.trim() == crate::quick_search::LAUNCH_ARG {
        crate::quick_search::toggle(cx);
        return true;
    }
    // a download the browser handed to HyperDownload: a card of the Status Center
    if let Some(gid) = msg.trim().strip_prefix(crate::hyperdownload::FOLLOW_PREFIX) {
        crate::hyperdownload::follow(gid.to_string(), cx);
        return true;
    }
    crate::shell::desktop::open::mark("main: the line to open a place arrived");
    let (msg, ours) = match msg.strip_prefix(SELECT_TAB_PREFIX) {
        Some(file) => (format!("{SELECT_PREFIX}{file}"), true),
        None => (msg, false),
    };
    // Settings → `reuse_window_on_launch`: a start with no folder only brings the open window forward, no new tab
    if names_no_folder_for(&msg, cx.global::<crate::settings::Settings>().this_pc_opens_home) && !ours && cx.global::<crate::settings::Settings>().reuse_window_on_launch && bring_forward_open_window(cx) {
        crate::shell::desktop::open::mark("main: the open window was brought forward, no tab");
        return true;
    }
    let (loc, select) = if msg.trim().is_empty() {
        (untargeted_launch_tab(cx.global::<crate::settings::Settings>()), None)
    } else {
        forwarded_launch(&msg, cx.global::<crate::settings::Settings>())
    };
    // the folder is read while its window or tab is made: the view takes the reading over (launch_prefetch)
    if let Location::Path(p) = &loc {
        crate::launch_prefetch::start(p);
    }
    // (with "open folders from other programs in a new window" on, no window takes it as a tab: issue 77)
    let list = if cx.global::<crate::settings::Settings>().launch_in_new_window && !ours {
        Vec::new()
    } else {
        cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default()
    };
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        // a window whose close is already queued is going away: a tab opened in it would go with it
        if handle.update(cx, |_, window, _| going_away(crate::look::window::hwnd_of(window))).unwrap_or(false) {
            continue;
        }
        // an Open/Save picker is another app's dialog: a launch never becomes one of its tabs
        // (with only a picker open, rustyfiles started from the Start menu opened in it)
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let on_current = handle
            .update(cx, |_, window, _| rf_win::switcher::source::is_on_current_virtual_desktop(crate::look::window::hwnd_of(window)))
            .unwrap_or(false);
        if !on_current {
            continue;
        }
        let (target, sel) = (loc.clone(), select.clone());
        let ok = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.open_tab_selecting(target, sel, window, cx));
                // In front, as Explorer's window comes: the request comes from another program (Win+E caught by the dock, the
                // desktop, a download manager), so this program is not the one in front and a plain request to come forward was
                // refused (issue 379). The switcher's way to the front tries harder and flashes the button at worst.
                let hwnd = crate::look::window::hwnd_of(window);
                rf_win::window::reveal_workspace(hwnd);
                if hwnd == 0 || rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd) == rf_win::switcher::activate::Outcome::Gone {
                    window.activate_window();
                }
            })
            .is_ok();
        if ok {
            crate::shell::desktop::open::mark("main: the place is open in a new tab and the window asked to come forward");
            return true;
        }
    }
    *START_SELECT.lock().unwrap() = select;
    let start = launch_window_start(&msg, has_browser_window(cx), loc, cx.global::<crate::settings::Settings>());
    // (a new window comes to the front the same way: issue 379)
    let made = crate::open_main_window_in_front_with_start(start, None, cx).is_some();
    crate::shell::desktop::open::mark("main: a new window was made for the place");
    made
}

/// The newest main window (not an Open/Save picker) comes to the front, restored if it was minimised, as a launch from another program
/// brings one (see `route_ipc_shown`). False when there is none.
pub(crate) fn bring_forward_open_window(cx: &mut App) -> bool {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        // (a window whose close is already queued is going away: bringing it forward would answer a request with a window that is gone)
        if handle.update(cx, |_, window, _| going_away(crate::look::window::hwnd_of(window))).unwrap_or(false) {
            continue;
        }
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let ok = handle
            .update(cx, |_, window, _| {
                let hwnd = crate::look::window::hwnd_of(window);
                rf_win::window::reveal_workspace(hwnd);
                if hwnd == 0 || rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd) == rf_win::switcher::activate::Outcome::Gone {
                    window.activate_window();
                }
            })
            .is_ok();
        if ok {
            return true;
        }
    }
    false
}

/// A file shown in its folder, selected, in a new tab of the window the request came from (`from`). When that window is no file
/// manager window (the Downloads window of its own), a window is picked as for any request ([`route_ipc`]). Call it OUTSIDE every
/// window's update (deferred).
///
/// WHY (HyperDownload issue 1, twice: "Show in folder still opens a tab in a new window instead of opening a tab in the current
/// window"). The button's handler runs inside its own window's update, and `route_ipc` updates the window it picks: the very
/// window that was being updated could not be updated again, the loop found no other one, and a new window was made. So with one
/// window open, which is the usual case, the button always opened a second one.
pub fn show_in_folder_from(from: AnyWindowHandle, file: &Path, cx: &mut App) {
    let (loc, select) = parse_launch(&format!("{SELECT_PREFIX}{}", file.display()));
    let here = cx
        .try_global::<OpenWorkspaces>()
        .and_then(|g| g.0.iter().find(|(h, _)| *h == from).and_then(|(_, ws)| ws.upgrade()))
        .filter(|ws| ws.read(cx).picker.is_none());
    if let Some(ws) = here
        && from.update(cx, |_, window, cx| ws.update(cx, |w, cx| w.open_tab_selecting(loc, select, window, cx))).is_ok()
    {
        return;
    }
    route_ipc(format!("{SELECT_TAB_PREFIX}{}", file.display()), cx);
}

/// Puts a search at the front of the remembered ones (once, whatever its case; ten are kept).
fn remember_search(history: &mut Vec<String>, q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    history.retain(|h| !h.eq_ignore_ascii_case(q) && rf_core::entry::fold_case(h) != rf_core::entry::fold_case(q));
    history.insert(0, q.to_string());
    history.truncate(10);
}

/// Where an arrow key lands in the previous-searches list (`rows` counts the clear row at the end):
/// down from no highlight is the first search, up from none is the clear row, and both wrap round,
/// the way the address completions walk.
fn search_history_step(sel: Option<usize>, rows: usize, down: bool) -> Option<usize> {
    if rows == 0 {
        return None;
    }
    Some(match (sel, down) {
        (None, true) => 0,
        (None, false) => rows - 1,
        (Some(i), true) => (i + 1) % rows,
        (Some(i), false) => (i + rows - 1) % rows,
    })
}

/// A key of Total Commander's that Settings → "tc_keys" gives the file list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcKey {
    /// F5: the selection copied into the other pane.
    Copy,
    /// F6: the selection moved into the other pane.
    Move,
    /// F7: a new folder.
    NewFolder,
    /// F8: the selection deleted (Settings → `tc_confirm_ops` asks first).
    Delete,
    /// Insert: the item under the keyboard marked or unmarked, then the next one.
    Mark,
}

/// The Total Commander key `key` is, pressed alone: F5, F6 or F7 with Shift are Copy/Move to the other pane and a modified Insert
/// is Ctrl+Insert's copy or Shift+Insert's paste, which keep their own bindings.
fn tc_key(key: &Keystroke) -> Option<TcKey> {
    let m = &key.modifiers;
    if m.control || m.alt || m.shift || m.platform {
        return None;
    }
    match key.key.as_str() {
        "f5" => Some(TcKey::Copy),
        "f6" => Some(TcKey::Move),
        "f7" => Some(TcKey::NewFolder),
        "f8" => Some(TcKey::Delete),
        "insert" => Some(TcKey::Mark),
        _ => None,
    }
}

#[cfg(test)]
mod tc_key_tests {
    use super::{TcKey, tc_key};
    use gpui::{Keystroke, OperatingSystem};

    #[test]
    fn only_the_bare_keys_are_total_commanders() {
        let k = |s: &str| tc_key(&Keystroke::parse_with_os(s, OperatingSystem::Windows).unwrap());
        assert_eq!(k("f5"), Some(TcKey::Copy));
        assert_eq!(k("f6"), Some(TcKey::Move));
        assert_eq!(k("f7"), Some(TcKey::NewFolder));
        // (the places F5 and F6 copy to and from: a phone's folder is one, This PC and Home are not)
        let phone = rf_core::Location::Shell { parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#vid_04e8\SID-{10001,,242114080768}".into(), name: String::new() };
        assert!(super::is_device_folder(&phone));
        assert!(!super::is_device_folder(&rf_core::Location::this_pc()));
        assert!(!super::is_device_folder(&rf_core::Location::Home));
        assert_eq!(k("f8"), Some(TcKey::Delete));
        assert_eq!(k("insert"), Some(TcKey::Mark));
        // the chords keep their own bindings: Shift+F5 / Shift+F6 to the other pane, Ctrl+Insert copy, Shift+Insert paste
        assert_eq!(k("shift-f5"), None);
        assert_eq!(k("ctrl-insert"), None);
        assert_eq!(k("shift-insert"), None);
        assert_eq!(k("alt-f7"), None);
        assert_eq!(k("f9"), None);
    }
}

#[cfg(test)]
mod search_history_tests {
    use super::search_history_step;

    #[test]
    fn the_arrow_keys_walk_the_previous_searches_and_wrap() {
        // three searches and the clear row
        assert_eq!(search_history_step(None, 4, true), Some(0), "down starts at the first search");
        assert_eq!(search_history_step(None, 4, false), Some(3), "up starts at the clear row");
        assert_eq!(search_history_step(Some(0), 4, true), Some(1));
        assert_eq!(search_history_step(Some(3), 4, true), Some(0), "down past the clear row wraps to the top");
        assert_eq!(search_history_step(Some(0), 4, false), Some(3), "up past the first search wraps to the clear row");
        assert_eq!(search_history_step(Some(2), 4, false), Some(1));
        assert_eq!(search_history_step(None, 0, true), None, "no list, no highlight");
    }
}

/// The pages a window keeps in one tab: asked for again, the tab that shows them comes to the front (issues 281, 300, 1412).
fn one_tab_per_window(loc: &Location) -> bool {
    matches!(loc, Location::Settings | Location::RecycleBin | Location::Downloads | Location::WhatsNew)
}

/// Whether two places are the same one for a tab that is there already: equal, or This PC and Home when `this_pc_opens_home` turns
/// This PC into Home.
fn same_place(a: &Location, b: &Location, this_pc_opens_home: bool) -> bool {
    let norm = |l: &Location| if this_pc_opens_home && l.is_this_pc() { Location::Home } else { l.clone() };
    norm(a) == norm(b)
}

fn should_reuse_tab(loc: &Location, reuse_existing_tab: bool) -> bool {
    one_tab_per_window(loc) || (!matches!(loc, Location::Home) && reuse_existing_tab)
}

/// Where a new tab asked for by the user starts: Home, or the place of the tab in front when the setting says "the current
/// folder". Settings and the Recycle Bin are one tab per window, so "the same place again" would only go back to that tab and
/// no tab would open (issue 358): from them a new tab starts at Home. A search place is not copied either: opening it would
/// run the same search a second time beside the first (issue 2942), so the new tab opens the folder the search started from.
fn new_tab_start(current_folder: bool, front: Option<Location>) -> Location {
    match front.filter(|loc| current_folder && !one_tab_per_window(loc)) {
        Some(Location::Search { root, .. }) => Location::Path(root),
        Some(loc) => loc,
        None => Location::Home,
    }
}

/// The tabs (their places in `keys`, ascending) that show what an earlier one shows: the same place in each pane. Of each such group
/// the tab in front (`active`) stays, else the first.
fn duplicate_tabs<K: PartialEq>(keys: &[K], active: usize) -> Vec<usize> {
    let mut gone = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        // the tab that stays for this group: the active one when it is in the group, else the first of it
        let keeper = if keys.get(active) == Some(k) { active } else { keys.iter().position(|o| o == k).unwrap_or(i) };
        if i != keeper {
            gone.push(i);
        }
    }
    gone
}

/// How long the card under a dual-pane tab takes to fold out or away, how long the pointer rests on the tab before it does, and its
/// height (one line of small text).
const PANE_CARD_MS: u64 = 180;
const PANE_CARD_DELAY_MS: u64 = 250;
const PANE_CARD_H: f32 = 26.;

/// The card under a dual-pane tab (Settings → "dual_pane_tab_card"): the tab it is for (its left pane's entity), whether it is open
/// or folding away, whether it folds out (it does not when it moves over from the tab beside), and a serial for its animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaneCard {
    tab: u64,
    open: bool,
    grow: bool,
    serial: u64,
}

/// The card after the pointer came onto (`on`) or left `tab`. A card that is showing, or still folding away, moves to the tab the
/// pointer came onto as it is, without folding out again; leaving the tab whose card is open folds it away; anything else leaves it.
fn pane_card_on_hover(card: Option<PaneCard>, tab: u64, on: bool, serial: u64) -> Option<PaneCard> {
    match (card, on) {
        (Some(_), true) => Some(PaneCard { tab, open: true, grow: false, serial }),
        (None, true) => Some(PaneCard { tab, open: true, grow: true, serial }),
        (Some(c), false) if c.tab == tab && c.open => Some(PaneCard { tab, open: false, grow: false, serial }),
        (c, false) => c,
    }
}

/// The card itself: the other pane's folder with the dual-pane icon, under the tab (`tab_w` wide at least, `tab_h` the tab's
/// height). It is drawn over everything, deferred, so it moves neither the other tabs nor the list below, in the theme's card
/// colours; it folds out and away by its height and opacity (at once with animations off).
fn tab_pane_card(card: PaneCard, name: SharedString, tab_w: f32, tab_h: f32, p: &Palette) -> impl IntoElement {
    let body = h_flex()
        .id(("tab-pane-card", card.tab))
        .w(px(tab_w.max(140.)))
        .h(px(PANE_CARD_H))
        .px_2()
        .gap_2()
        .items_center()
        .overflow_hidden()
        .rounded(theme::RADIUS_SM)
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .shadow_md()
        .text_xs()
        .text_color(p.text_secondary)
        .child(Icon::new(L::Columns2).size(icon::XS).text_color(p.accent))
        .child(div().min_w_0().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name));
    let animate = crate::settings::animations();
    let ms = std::time::Duration::from_millis(PANE_CARD_MS);
    let body: AnyElement = match (card.open, animate) {
        (true, true) if card.grow => body
            .with_animation(("tab-pane-card-in", card.serial), Animation::new(ms).with_easing(ease_out_quint()), |el, t| {
                el.h(px(PANE_CARD_H * t)).opacity(t)
            })
            .into_any_element(),
        (true, _) => body.into_any_element(),
        (false, true) => body
            .with_animation(("tab-pane-card-out", card.serial), Animation::new(ms).with_easing(ease_out_quint()), |el, t| {
                el.h(px(PANE_CARD_H * (1. - t))).opacity(1. - t)
            })
            .into_any_element(),
        (false, false) => div().into_any_element(),
    };
    div().absolute().top(px(tab_h + 2.)).left_0().child(deferred(anchored().snap_to_window().child(body)))
}

#[cfg(test)]
mod pane_card_tests {
    use super::{PaneCard, pane_card_on_hover};

    #[test]
    fn the_card_folds_out_once_and_follows_the_pointer_along_the_tabs() {
        let a = pane_card_on_hover(None, 1, true, 1);
        assert_eq!(a, Some(PaneCard { tab: 1, open: true, grow: true, serial: 1 }), "from outside: it folds out");
        // onto the tab beside it: the same card moves over without folding out again (no flicker)
        let b = pane_card_on_hover(a, 2, true, 2);
        assert_eq!(b, Some(PaneCard { tab: 2, open: true, grow: false, serial: 2 }));
        // the late "left" of the first tab changes nothing
        assert_eq!(pane_card_on_hover(b, 1, false, 3), b);
        // leaving the tab whose card is open folds it away; coming back while it folds takes it up again at once
        let closing = pane_card_on_hover(b, 2, false, 4);
        assert_eq!(closing, Some(PaneCard { tab: 2, open: false, grow: false, serial: 4 }));
        assert_eq!(pane_card_on_hover(closing, 3, true, 5), Some(PaneCard { tab: 3, open: true, grow: false, serial: 5 }));
        assert_eq!(pane_card_on_hover(None, 3, false, 6), None, "no card: leaving opens none");
    }
}

#[cfg(test)]
mod duplicate_tab_tests {
    use super::duplicate_tabs;

    #[test]
    fn of_tabs_that_show_the_same_the_one_in_front_or_the_first_stays() {
        assert_eq!(duplicate_tabs(&["a", "b", "a", "c", "a"], 3), vec![2, 4]);
        assert_eq!(duplicate_tabs(&["a", "b", "a", "c", "a"], 2), vec![0, 4], "the tab in front stays");
        assert!(duplicate_tabs(&["a", "b", "c"], 0).is_empty());
        assert_eq!(duplicate_tabs(&[("a", None), ("a", Some("b")), ("a", None)], 1), vec![2], "a dual tab differs from a single one");
    }
}

#[cfg(test)]
mod new_tab_tests {
    use super::new_tab_start;
    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    fn a_new_tab_starts_at_home_or_where_the_front_tab_is() {
        let folder = Location::Path(PathBuf::from(r"C:\Work"));
        assert_eq!(new_tab_start(false, Some(folder.clone())), Location::Home);
        assert_eq!(new_tab_start(true, Some(folder.clone())), folder);
        assert_eq!(new_tab_start(true, None), Location::Home);
    }

    #[test]
    fn a_new_tab_from_a_search_opens_the_folder_it_started_from() {
        // (issue 2942: copying the search place ran the same search again in the new tab)
        let search = Location::Search { root: PathBuf::from(r"C:\Work"), query: "report".into() };
        assert_eq!(new_tab_start(true, Some(search)), Location::Path(PathBuf::from(r"C:\Work")));
    }

    #[test]
    fn a_new_tab_from_settings_or_the_recycle_bin_starts_at_home() {
        // (issue 358: these are one tab per window, so asking for the same place again opened nothing)
        assert_eq!(new_tab_start(true, Some(Location::Settings)), Location::Home);
        assert_eq!(new_tab_start(true, Some(Location::RecycleBin)), Location::Home);
        assert_eq!(new_tab_start(true, Some(Location::Downloads)), Location::Home);
    }
}

/// The folder a tab's terminal button would open, if the tab has one: a real disk folder,
/// not an archive, not FTP or a network share. Called for every tab on every frame, so it
/// looks at the path only and never asks the disk (a stat of a share that went away blocks
/// the UI thread for seconds); a folder merely named like an archive goes without the button.
pub(crate) fn tab_terminal_dir(loc: &Location) -> Option<PathBuf> {
    let Location::Path(p) = loc else { return None };
    (!rf_core::hyperdrive::is_cloud(p) && !rf_win::ftp::is_remote(p) && rf_win::network::server_root(p).is_none() && !crate::nav_touch::may_hold_archive(p))
        .then(|| p.clone())
}

impl Workspace {
    pub(crate) fn new(
        start: WindowStart,
        ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // a press on a file leaves the window behind until it is not a drag, as in Explorer (issue 169)
        rf_win::press_activate::install(crate::look::window::hwnd_of(window));
        // the portable copy: a taskbar pin of this window starts its launcher, which updates keep (issue 184)
        rf_win::portable::mark_window(crate::look::window::hwnd_of(window), crate::installer::window_app_id());
        if let Some(mut rx) = ipc {
            cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt;
                while let Some(msg) = rx.next().await {
                    let ok = this
                        .update_in(cx, |ws, window, cx| {
                            let (loc, select) = forwarded_launch(&msg, cx.global::<crate::settings::Settings>());
                            ws.open_tab_selecting(loc, select, window, cx);
                            window.activate_window();
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            })
            .detach();
        }
        let places = cx.new(Places::new);
        let images = cx.new(ImageCache::new);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        let ops = cx.global::<crate::status_center::OpsGlobal>().0.clone();
        cx.observe(&ops, |_, _, cx| cx.notify()).detach();
        let preview = {
            let images = images.clone();
            cx.new(|cx| Preview::new(images, cx))
        };
        cx.observe(&places, |_, places, cx| {
            update_jump_list(places.read(cx));
            cx.notify()
        })
        .detach();
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Yol girin")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ada ya da *.pdf gibi bir kalıba göre arayın; Enter alt klasörlere de bakar")));
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Dosya adı")));

        let mut subs = Vec::new();
        // Intercept before GPUI dispatches BackspaceBack or the input's delete action.
        // Neither action carries the physical key's repeat information.
        let ws = cx.entity().downgrade();
        let window_id = window.window_handle().window_id();
        subs.push(cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle().window_id() != window_id || ev.keystroke.key != "backspace" {
                return;
            }
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |this, cx| this.handle_parent_backspace(&ev.keystroke, window, cx));
            }
        }));
        // Settings → "tab_focus_cycle": the tab bar's keys. Its focus handle is tracked by no element (a click on the strip must not
        // take the keyboard from the list), so its keys reach no element's listener and are taken here, before the bindings
        let ws = cx.entity().downgrade();
        subs.push(cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle().window_id() != window_id {
                return;
            }
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |this, cx| {
                    if this.tabbar_focus.is_focused(window) {
                        this.tabbar_key(&ev.keystroke, window, cx);
                    } else if this.sidebar_focus.is_focused(window) {
                        this.sidebar_key(&ev.keystroke, window, cx);
                    }
                });
            }
        }));
        // Settings → "tc_keys": F5, F6, F7 and Insert of Total Commander, taken before the bindings (F5 is Refresh, F6 the pane switch)
        // only while the setting is on and the file list has the keyboard; off, nothing changes
        let ws = cx.entity().downgrade();
        subs.push(cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle().window_id() != window_id || tc_key(&ev.keystroke).is_none() {
                return;
            }
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |this, cx| this.handle_tc_key(&ev.keystroke, window, cx));
            }
        }));
        subs.push(cx.subscribe_in(&address, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => {
                let from_completion = this.addr_sel.and_then(|i| this.addr_suggest.get(i)).is_some();
                let text = match this.addr_sel.and_then(|i| this.addr_suggest.get(i)) {
                    Some(p) => p.to_string_lossy().into_owned(),
                    None => input.read(cx).value().to_string(),
                };
                this.finish_address_edit();
                if text.trim().to_lowercase().starts_with("shell:") {
                    // resolve in the background (shell namespace), then navigate
                    let t = text.trim().to_string();
                    let work = cx.background_spawn(async move { rf_win::shell::resolve_shell_path(&t) });
                    cx.spawn_in(window, async move |this, cx| {
                        if let Some(p) = work.await {
                            let _ = this.update_in(cx, |ws, window, cx| ws.navigate(Location::Path(p), window, cx));
                        }
                    })
                    .detach();
                    this.focus_active(window, cx);
                    cx.notify();
                    return;
                }
                // a place as always; with the setting on, text that names no place is tried as a program (address_cmd.rs)
                this.enter_address_text(text, from_completion, window, cx);
            }
            // (not while the box's own right-click menu has the keyboard: text_menu.rs)
            InputEvent::Blur if !crate::fluent_menu::is_open(cx) => {
                this.finish_address_edit();
                cx.notify();
            }
            InputEvent::Change => {
                // the highlight belongs to the previous text
                this.addr_sel = None;
                if this.editing_address {
                    let text = input.read(cx).value().to_string();
                    this.update_suggestions(text, cx);
                }
            }
            _ => {}
        }));
        subs.push(cx.subscribe_in(&filter_input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.filter_arrow_used = false;
                let q = input.read(cx).value().to_string();
                if let Some(tab) = this.tabs.get(this.active).map(|t| t.view().clone()) {
                    tab.update(cx, |v, cx| v.set_query(q, cx));
                }
            }
            InputEvent::PressEnter { .. } => {
                let arrow_used = std::mem::take(&mut this.filter_arrow_used);
                if cx.global::<crate::settings::Settings>().filter_arrow_navigation {
                    // A selection alone keeps the input focused for further editing.
                    // Opening a file or folder ends the filter session, including the query.
                    if this.active_tab().clone().update(cx, |v, cx| v.accept_filter_result(arrow_used, cx)) {
                        if this.filter_bar {
                            this.toggle_filter_bar(window, cx);
                        }
                    }
                } else {
                    this.focus_active(window, cx);
                }
            }
            InputEvent::Blur => this.filter_arrow_used = false,
            _ => {}
        }));
        subs.push(cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                // Enter on a highlighted previous search runs it again; on the clear row under
                // them it clears the list, as a click on either does.
                if input.read(cx).value().trim().is_empty()
                    && let Some(i) = this.search_hist_sel.take()
                {
                    let history = cx.global::<crate::settings::Settings>().search_history.clone();
                    match history.get(i) {
                        Some(q) => {
                            let q = q.clone();
                            this.search.update(cx, |s, cx| s.set_value(q.clone(), window, cx));
                            this.run_search(q, window, cx);
                        }
                        None if i == history.len() && !history.is_empty() => {
                            crate::settings::update(cx, |s| s.search_history.clear());
                            cx.notify();
                        }
                        None => {}
                    }
                    return;
                }
                // Enter: search this folder and all subfolders.
                let q = input.read(cx).value().trim().to_string();
                this.run_search(q, window, cx);
                return;
            }
            if let InputEvent::Change = ev {
                // typing takes the list away, so its highlight goes with it
                this.search_hist_sel = None;
                let q = input.read(cx).value().to_string();
                if let Some(tab) = this.tabs.get(this.active).map(|t| t.view().clone()) {
                    tab.update(cx, |v, cx| v.set_query(q, cx));
                }
            }
            // clicking elsewhere: the Omnibar shows the path again (the query stays as a chip)
            if let InputEvent::Blur = ev {
                if this.search_mode && !crate::fluent_menu::is_open(cx) {
                    this.search_mode = false;
                    this.search_hist_sel = None;
                    cx.notify();
                }
            }
        }));

        // Repaint the status-bar renderer badge when the hybrid renderer switches devices.
        cx.spawn(async move |this, cx| {
            let mut last = (gpui_platform_windows::hybrid::switch_count(), gpui_platform_windows::hybrid::mode());
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
                // (a closed window's loop ends here: it only ended on a device switch before, so every window ever opened kept
                // waking the process 1.25 times a second for its whole life)
                if this.upgrade().is_none() {
                    break;
                }
                let now = (gpui_platform_windows::hybrid::switch_count(), gpui_platform_windows::hybrid::mode());
                if now != last {
                    last = now;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();

        cx.observe_global::<crate::settings::Settings>(|this, cx| {
            // the language may have changed: the jump list follows
            update_jump_list(this.places.read(cx));
            // another window may have dragged the preview pane's height
            this.sync_preview_height(cx);
            let s = cx.global::<crate::settings::Settings>();
            // a file dialog keeps its own preview state (`picker_preview_open`)
            if this.picker.is_none() {
                this.preview_open = s.preview_open;
                if this.sidebar_rail != s.sidebar_rail {
                    this.sidebar_rail = s.sidebar_rail;
                    this.rail_peek = [false; 2];
                    this.rail_peek_open = false;
                    this.rail_peek_closing = false;
                }
            }
            this.sidebar_open = s.sidebar_open;
            cx.notify();
        })
        .detach();
        cx.observe_global::<crate::tags::Tags>(|_, cx| cx.notify()).detach();
        cx.observe_global::<crate::stopped_drives::StoppedDrives>(|_, cx| cx.notify()).detach();
        // The system's light / dark switch reaches the window as an event only; nothing else redraws it. The palette and the glass's tint
        // (`set_dark`) are decided in `render`, so a window left alone would keep the old theme until the next click.
        cx.observe_window_appearance(window, |_: &mut Self, window, cx| {
            let dark = matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
            // (once per real switch: the other windows, and a window just made, only draw again)
            if crate::settings::system_dark_changed(dark) {
                crate::settings::system_appearance_changed(dark);
                crate::settings::follow_system_appearance(cx);
                crate::icon_theme::clear_caches();
                crate::image_cache::clear_for_pack_change(cx);
                crate::settings::prewarm_icon_pack(cx);
            }
            window.refresh();
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                // Key-up may be delivered to a different application after switching away.
                this.parent_backspace.reset();
            }
            // (a drag picture left on the screen after a drag goes when rustyfiles comes to the front: issue 80)
            if window.is_window_active() {
                rf_win::dnd::sweep_drag_images();
            }
            if crate::settings::windows_file_explorer_theme() {
                cx.notify();
            }
        })
        .detach();
        // Keep the latest placement while the HWND is alive. Closing the native frame can
        // destroy it before GPUI is able to update the workspace from its should-close callback.
        remember_placement(window, cx);
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            if this.picker.is_none() {
                remember_placement(window, cx);
            }
            this.preview.update(cx, |pv, _| pv.invalidate_host());
            cx.notify();
        })
        .detach();
        let ws = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            note_close_asked();
            mark_closing(crate::look::window::hwnd_of(window));
            // The window goes off the screen FIRST, before the saves below: what follows a closing window can take a while
            // (when it was the last one, the quit waits for the search index to come to rest (`save_and_quit`, up to 2 s, on this
            // thread on purpose), and the window is only destroyed after that), so the window stood there for a second or two
            // after the click, longer the longer it had been open, because the index then has more to write (issue 3699, since
            // 1.3.0; the cause was pointed out in pull request 3892). Measured with a quit made to wait 1.5 s: the window was
            // gone after 1510 ms without this and after 6 ms with it. Hiding does not disturb the save: placement is read
            // through the window handle, not from what is on screen.
            Self::hide_window(window);
            if let Some(ws) = ws.upgrade() {
                timed_close_step("saving the session and the settings", || ws.update(cx, |w, cx| w.save_session(window, cx)));
            }
            timed_close_step("releasing the preview host", || Self::release_preview_host(window));
            true
        });
        let prefs = cx.global::<crate::settings::Settings>().clone();
        {
            let entry = (window.window_handle(), cx.entity().downgrade());
            let list = &mut cx.default_global::<OpenWorkspaces>().0;
            list.retain(|(_, w)| w.upgrade().is_some());
            list.push(entry);
        }
        let shelf = cx.new(crate::shelf_view::ShelfView::new);
        let shelf_sub = cx.subscribe_in(&shelf, window, |this, _, ev, window, cx| this.on_shelf_event(ev, window, cx));

        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            places,
            images,
            ops,
            preview,
            #[cfg(windows)]
            cloud_preview: None,
            quick_look: None,
            preview_open: prefs.preview_open,
            preview_no_room: false,
            shelf,
            shelf_open: false,
            address,
            editing_address: false,
            address_edit_loc: None,
            search_mode: false,
            search_everywhere: false,
            frame_dark: None,
            applied_backdrop: None,
            backdrop_pref_seen: None,
            glass_hwnd: 0,
            glass_dark: None,
            glass_failed: false,
            glass_shown: false,
            glass_cloaked: false,
            glass_capture: rf_win::glass::CaptureMode::Off,
            glass_gen: 0,
            sidebar_lens: false,
            sidebar_lens_claimed: std::cell::Cell::new(false),
            tab_lens: false,
            tab_lens_claimed: false,
            plus_lens_claimed: false,
            addr_suggest: Vec::new(),
            addr_sel: None,
            _addr_task: None,
            search,
            search_hist_sel: None,
            filter_bar: false,
            filter_arrow_used: false,
            filter_input,
            parent_backspace: ParentBackspace::default(),
            sidebar_open: prefs.sidebar_open,
            compact: None,
            sidebar_w: if prefs.windows_file_explorer_theme {
                prefs.sidebar_width_for_explorer_look()
            } else {
                prefs.sidebar_width
            }
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            sidebar_width_explorer_mode: prefs.windows_file_explorer_theme,
            sidebar_rail: prefs.sidebar_rail,
            rail_peek: [false; 2],
            rail_peek_bg: None,
            rail_peek_open: false,
            rail_peek_closing: false,
            rail_peek_serial: 0,
            rail_hovering: false,
            rail_intent: rf_win::dock::thin::Intent::default(),
            preview_w: prefs.preview_width.clamp(PREVIEW_MIN, PREVIEW_MAX),
            preview_dock: preview_dock::Dock::new(prefs.preview_height),
            _width_save: None,
            session_name: None,
            session_label_cache: None,
            palette: None,
            dialog: None,
            quick_jump: None,
            quick_jump_return_to_name: false,
            bulk: None,
            last_title: String::new(),
            tab_scroll: ScrollHandle::new(),
            sidebar_scroll_hovered: false,
            sidebar_edge: 0,
            _sidebar_edge_task: None,
            tab_scrolled_to: None,
            tabs_vertical: false,
            tab_widths: Vec::new(),
            ext_tab_drag_over: false,
            tab_strip_w: 0.,
            tab_anim: None,
            tab_anim_serial: 0,
            asked_new_tab: false,
            tab_pane_card: None,
            tab_card_wait: None,
            tab_card_serial: 0,
            drag_hover_tab: None,
            sidebar_ext_drag: false,
            tabbar_focus: cx.focus_handle(),
            tabbar_cursor: 0,
            sidebar_focus: cx.focus_handle(),
            sidebar_kb: 0,
            sidebar_kb_rows: std::cell::RefCell::new(Vec::new()),
            sidebar_kb_ring: None,
            pin_insert: None,
            pin_drag_dirs: None,
            pin_header_drop: None,
            bookmark_rename: None,
            bookmark_drop: None,
            bookmarks_fit: None,
            side_tree: Default::default(),
            open_libraries: Default::default(),
            picker: None,
            crumb_open: None,
            picker_size_gen: 0,
            viewport_w: 1300.,
            crumb_room: Default::default(),
            hd_installed: crate::addons::installed(crate::hyperdownload::ID).is_some(),
            single_pane_once: false,
            hd_seen: crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed),
            last_session: Vec::new(),
            _bulk_sub: None,
            _palette_sub: None,
            _quick_jump_sub: None,
            _subs: { let mut s = subs; s.push(shelf_sub); s },
        };
        let (start, extra_tab) = match start {
            WindowStart::Default => (None, None),
            WindowStart::At(loc) => (Some(loc), None),
            WindowStart::RestoreAndAdd(loc) => (None, Some(loc)),
        };
        match start {
            Some(loc) => {
                let select = START_SELECT.lock().unwrap().take();
                this.open_tab_selecting(loc, select, window, cx)
            }
            // a saved session asked for by name (`open_named_session`): its tabs, its split panes, its active tab
            None if PENDING_NAMED.lock().unwrap().is_some() => {
                let named = PENDING_NAMED.lock().unwrap().take().unwrap_or_default();
                this.session_name = Some(named.name.clone());
                this.append_session_tabs(&named.tabs, &named.panes, window, cx);
                if this.tabs.is_empty() {
                    this.open_tab(Location::Home, window, cx);
                }
                this.apply_marks(0, &named.marks);
                let a = named.active.min(this.tabs.len() - 1);
                this.activate(a, window, cx);
            }
            None if prefs.startup == crate::settings::StartupPref::Continue && !prefs.session_tabs.is_empty() => {
                this.append_session_tabs(&prefs.session_tabs, &prefs.session_panes, window, cx);
                this.apply_marks(0, &prefs.session_tab_marks);
                let a = prefs.session_active.min(this.tabs.len() - 1);
                this.activate(a, window, cx);
            }
            None if prefs.startup == crate::settings::StartupPref::Pages && !prefs.startup_pages.is_empty() => {
                for t in &prefs.startup_pages {
                    let loc = parse_location(t).unwrap_or(Location::Home);
                    this.open_tab(loc, window, cx);
                }
                this.activate(0, window, cx);
            }
            None => this.open_tab(startup_folder(&prefs).map(Location::Path).unwrap_or(Location::Home), window, cx),
        }
        if let Some(loc) = extra_tab {
            // The place Win+E asks for may be one of the restored tabs already (the session saved when the window last closed has the
            // tab this very request added): it comes to the front instead of one more tab of the same place each time the window is
            // closed and Win+E opens it again.
            match this.tab_showing_place(&loc, prefs.this_pc_opens_home, cx) {
                Some(ix) => this.activate(ix, window, cx),
                None => this.open_tab(loc, window, cx),
            }
        }
        // The tabs a window opens WITH are simply there: the opening animation is for a tab that is opened in a window one is looking
        // at. WHY: `open_tab` started it for the first tab too, so every new window spent its first third of a second growing its
        // tab and sliding the "+" in (seen frame by frame, 2026-11-16: the folder is listed in the first picture, the tab strip moves
        // for 280 ms more), and the speed test, which waits for the picture to stand still, counted that as "not open yet".
        this.tab_anim = None;
        this
    }

    /// Open/Save dialog window: its answer, filter and session (see `picker`).
    /// The preview pane on/off: the saved setting, or only this window when it is a file dialog.
    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let v = !self.preview_open;
        if self.picker.is_some() {
            self.preview_open = v;
            crate::settings::update(cx, |s| s.picker_preview_open = v);
            cx.notify();
        } else {
            crate::settings::update(cx, |s| s.preview_open = v);
        }
    }

    pub(crate) fn set_picker(&mut self, session: std::rc::Rc<crate::picker::PickSession>, window: &mut Window, cx: &mut Context<Self>) {
        let (patterns, folders_only) = (session.patterns(), session.folders_only());
        for t in &mut self.tabs {
            t.right = None;
            t.right_active = false;
            t.left.update(cx, |v, cx| {
                v.leave_split();
                v.set_picking(patterns.clone(), folders_only, cx);
            });
        }
        // the keyboard starts in the file name box so a full path can be pasted at once (issue 1785)
        session.name.update(cx, |st, cx| st.focus(window, cx));
        self.picker = Some(session);
        cx.default_global::<PickerWindows>().0.insert(window.window_handle().window_id());
        cx.default_global::<MainPlacements>().0.remove(&window.window_handle().window_id());
        // the dialog's size is kept once the user resized it, a moment after the last change (issue 89)
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            let s = window.bounds().size;
            let want = [f32::from(s.width).round() as u16, f32::from(s.height).round() as u16];
            this.picker_size_gen += 1;
            let generation = this.picker_size_gen;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.picker_size_gen == generation && cx.global::<crate::settings::Settings>().picker_size != Some(want) {
                        crate::settings::update(cx, |s| s.picker_size = Some(want));
                    }
                });
            })
            .detach();
        })
        .detach();
        // the preview pane helps picking (Windows' dialogs have one too): on until it is closed in a dialog, which the next dialogs
        // remember (issue 87); the sidebar starts as a strip of icons (it opens over the list while hovered)
        self.preview_open = cx.global::<crate::settings::Settings>().picker_preview_open;
        self.sidebar_rail = cx.global::<crate::settings::Settings>().picker_sidebar_rail;
        // closing the window (X, Alt+F4) cancels; it is not the user's session
        let ws = cx.entity().downgrade();
        // A second registration replaces the one from `Workspace::new` (GPUI keeps one should-close callback per window),
        // so this one carries the hide too: an Open / Save dialog closed with X or Alt+F4 went through here only, and stood
        // on screen while the answer was written and the preview host released (issue 3699).
        window.on_window_should_close(cx, move |window, cx| {
            note_close_asked();
            Self::hide_window(window);
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |ws, _| crate::picker::answer_cancel(ws));
            }
            Self::release_preview_host(window);
            true
        });
        cx.notify();
    }

    /// Whether this window is an Open / Save dialog.
    pub(crate) fn is_picker(&self) -> bool {
        self.picker.is_some()
    }

    /// Each tab's panes, the active one first, the other of a dual pane second (the state API, issue 690).
    pub(crate) fn tab_panes(&self) -> Vec<(Entity<FolderView>, Option<Entity<FolderView>>)> {
        self.tabs
            .iter()
            .map(|t| {
                let other = match (&t.right, t.right_active) {
                    (Some(_), true) => Some(t.left.clone()),
                    (Some(r), false) => Some(r.clone()),
                    (None, _) => None,
                };
                (t.view().clone(), other)
            })
            .collect()
    }

    /// The index of the tab in front.
    pub(crate) fn active_tab_index(&self) -> usize {
        self.active
    }

    pub(crate) fn picker(&self) -> Option<std::rc::Rc<crate::picker::PickSession>> {
        self.picker.clone()
    }

    pub(crate) fn active_view(&self) -> Entity<FolderView> {
        self.active_tab().clone()
    }

    /// Settings → "dual_pane_tab_card": the pointer came onto (`on`) or left a dual-pane tab (`key`: its left pane). Coming from
    /// outside the tabs the card opens after a moment, so a pointer on its way past the tab bar opens none; from another tab's card it
    /// is there at once, without folding out again, so moving along the tabs does not make it flicker. Leaving, it folds away.
    fn tab_hovered(&mut self, key: u64, on: bool, cx: &mut Context<Self>) {
        if on {
            self.tab_card_wait = Some(key);
            if self.tab_pane_card.is_some() {
                self.show_pane_card(key, cx);
            } else {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(PANE_CARD_DELAY_MS)).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.tab_card_wait == Some(key) {
                            this.show_pane_card(key, cx);
                        }
                    });
                })
                .detach();
            }
            return;
        }
        if self.tab_card_wait == Some(key) {
            self.tab_card_wait = None;
        }
        self.tab_card_serial += 1;
        let next = pane_card_on_hover(self.tab_pane_card, key, false, self.tab_card_serial);
        if next == self.tab_pane_card {
            return;
        }
        self.tab_pane_card = next;
        // (gone once it has folded away, unless the pointer came back to a tab meanwhile)
        let serial = self.tab_card_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(PANE_CARD_MS + 40)).await;
            let _ = this.update(cx, |this, cx| {
                if this.tab_pane_card.is_some_and(|c| !c.open && c.serial == serial) {
                    this.tab_pane_card = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn show_pane_card(&mut self, key: u64, cx: &mut Context<Self>) {
        self.tab_card_serial += 1;
        self.tab_pane_card = pane_card_on_hover(self.tab_pane_card, key, true, self.tab_card_serial);
        cx.notify();
    }

    /// Open/Save dialog: another file type chosen (1-based).
    pub(crate) fn set_pick_filter(&mut self, ix: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pk) = self.picker.clone() else { return };
        let before = pk.patterns();
        pk.filter_ix.set(ix);
        let patterns = pk.patterns();
        // Save: the name's extension follows the chosen type, as in Windows' own dialog (issue 424)
        if pk.req.mode == rustyfiles_dialog::proto::Mode::Save {
            let typed = pk.name.read(cx).value().to_string();
            if let Some(name) = crate::picker::renamed_for_type(&typed, &before, &patterns) {
                pk.name.update(cx, |st, cx| st.set_value(name, window, cx));
            }
        }
        for t in &self.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                v.update(cx, |v, cx| v.set_picking(patterns.clone(), pk.folders_only(), cx));
            }
        }
        cx.notify();
    }

    fn save_session(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let placement = MainPlacement::capture(window, cx);
        if let Some(placement) = &placement {
            cx.default_global::<MainPlacements>().0.insert(window.window_handle().window_id(), placement.clone());
        }
        let (tabs, panes, marks) = self.session_now(cx);
        let active = self.active;
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.session_tabs = tabs;
            s.session_panes = panes;
            s.session_tab_marks = marks;
            s.session_active = active;
            if let Some(placement) = placement {
                placement.apply(s);
            }
        });
        // synchronous: the process is about to exit
        cx.global::<crate::settings::Settings>().save();
    }

    /// The tabs as the session keeps them, now ([`session_record`]).
    fn session_now(&self, cx: &App) -> (Vec<String>, Vec<crate::settings::SessionPane>, Vec<crate::settings::SessionTabMark>) {
        let marks = tab_marks(&self.tabs.iter().map(|t| (t.pinned, t.name.clone())).collect::<Vec<_>>());
        let tabs: Vec<(Location, Option<(Location, bool)>)> =
            self.tabs.iter().map(|t| (t.left.read(cx).location().clone(), t.right.as_ref().map(|r| (r.read(cx).location().clone(), t.right_active)))).collect();
        let (left, panes) = session_record(&tabs);
        (left, panes, marks)
    }

    fn append_session_tabs(
        &mut self,
        tabs: &[String],
        panes: &[crate::settings::SessionPane],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.tabs.len();
        // The saved layout wins: a default split would already occupy the pane we need to restore.
        let previous = std::mem::replace(&mut self.single_pane_once, true);
        for tab in tabs {
            self.open_tab(session_place(tab), window, cx);
        }
        self.single_pane_once = previous;
        for (ix, loc, active) in panes_to_restore(panes, self.tabs.len() - start) {
            self.open_second_pane(start + ix, loc, active, window, cx);
        }
    }

    /// Pins and names the tabs `from..` as the session recorded (`marks`, indexed from `from`): see [`marks_to_restore`].
    fn apply_marks(&mut self, from: usize, marks: &[crate::settings::SessionTabMark]) {
        let n = self.tabs.len().saturating_sub(from);
        for (t, (pinned, name)) in self.tabs.iter_mut().skip(from).zip(marks_to_restore(marks, n)) {
            t.pinned = pinned;
            t.name = name;
        }
    }

    /// Gives tab `ix` its second pane at `loc` (a tab of the last session that was split); `active`: that pane has the focus.
    fn open_second_pane(&mut self, ix: usize, loc: Location, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() || ix >= self.tabs.len() || self.tabs[ix].right.is_some() {
            return;
        }
        let view = self.new_view(loc, window, cx);
        view.update(cx, |v, _| v.dual = true);
        self.tabs[ix].left.update(cx, |v, _| v.dual = true);
        self.tabs[ix].right = Some(view);
        self.tabs[ix].right_active = active;
    }

    fn active_tab(&self) -> &Entity<FolderView> {
        self.tabs[self.active].view()
    }

    fn pane_target(&self, cx: &App) -> Option<(PathBuf, rf_core::Entry)> {
        #[cfg(windows)]
        if let Some(preview) = &self.cloud_preview { return preview.target(); }
        self.active_tab().read(cx).preview_target()
    }

    fn pane_content(&self, _p: &Palette, _cx: &Context<Self>) -> AnyElement {
        #[cfg(windows)]
        if let Some(panel) = self.cloud_preview.as_ref().and_then(|pv| pv.placeholder(_p, _cx)) {
            return panel;
        }
        self.preview.clone().into_any_element()
    }

    /// The two files the preview pane offers to compare (issue 1915): two selected in the active pane, or, in a split tab, one
    /// selected in each pane, the left (or top) pane's first, as the panes are laid out.
    pub(crate) fn preview_pair(&self, cx: &App) -> Option<(PathBuf, PathBuf)> {
        let here = self.active_tab().read(cx);
        if here.selected.len() != 1 {
            return two_selected_files(here);
        }
        let tab = &self.tabs[self.active];
        let (left, right) = (one_selected_file(tab.left.read(cx))?, one_selected_file(tab.right.as_ref()?.read(cx))?);
        look_pair(&[(left, false), (right, false)], |p| crate::archive_view::split_inside(p).is_some())
    }

    /// Tab (`forward`) and Shift+Tab: the keyboard goes round the window's panes, the address bar, the folder tree (when it is on
    /// screen) and the file list, as Explorer's Tab does (issue 38: "TAB does not work anywhere"). A rename in the list keeps it.
    /// In the Open / Save dialog the name box is one of the stops, right after the list, as in Windows' own dialog.
    fn cycle_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().read(cx).renaming.is_some() {
            // (in the rename box Tab goes on to the next item's name, issue 395)
            self.active_tab().update(cx, |v, cx| v.rename_step(forward, window, cx));
            return;
        }
        // Settings → "tab_focus_cycle": the round of the tab bar, the tree and the panes (not in the Open / Save dialog, whose round
        // has its name box)
        if cx.global::<crate::settings::Settings>().tab_focus_cycle && self.picker.is_none() {
            self.cycle_ring(forward, window, cx);
            return;
        }
        let tree = self.tree_focus(cx);
        let picker = self.picker();
        let in_name = picker.as_ref().is_some_and(|s| s.name.read(cx).focus_handle(cx).is_focused(window));
        if forward && in_name && picker.as_ref().is_some_and(|s| crate::picker::suggest_tab(s, window, cx)) {
            cx.notify();
            return;
        }
        let here = if self.editing_address {
            Pane::Address
        } else if in_name {
            Pane::Name
        } else if tree.as_ref().is_some_and(|f| f.is_focused(window)) {
            Pane::Tree
        } else {
            Pane::List
        };
        match next_pane(here, forward, tree.is_some(), picker.is_some()) {
            Pane::Address => self.begin_address_edit(window, cx),
            // (the dialog's name box: a click in the list and Tab there brings the keyboard to the name, as Windows' dialog does)
            Pane::Name => {
                if self.editing_address {
                    self.finish_address_edit();
                }
                if let Some(s) = picker {
                    s.name.update(cx, |st, cx| st.focus(window, cx));
                }
                cx.notify();
            }
            to => {
                if self.editing_address {
                    self.finish_address_edit();
                }
                // (the pane the keyboard comes to shows where it is: its row in view, the first one when none was chosen; issue 38)
                match (to, tree) {
                    (Pane::Tree, Some(f)) => {
                        window.focus(&f, cx);
                        self.tree_keyboard_entered(cx);
                    }
                    _ => {
                        self.focus_active(window, cx);
                        self.active_tab().clone().update(cx, |v, cx| v.keyboard_entered(cx));
                    }
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fh = self.active_tab().read(cx).focus.clone();
        window.focus(&fh, cx);
    }

    /// Settings → "tab_focus_cycle": Tab (`forward`) or Shift+Tab from where the keyboard is to the next part of the round: the tab
    /// bar (not while the tabs stand in the column at the left), the folder tree when it is shown, the left pane, the right pane of a
    /// split tab ([`next_ring`]). The part it comes to shows where it is: the tab bar the ring on the active tab, the tree and the
    /// lists their row in view.
    fn cycle_ring(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tree = self.tree_focus(cx);
        let dual = self.tabs[self.active].right.is_some();
        // (the sidebar's places are the stop when it shows no folder tree)
        let places = self.sidebar_open && tree.is_none();
        let here = if self.tabbar_focus.is_focused(window) {
            Ring::Tabs
        } else if tree.as_ref().is_some_and(|f| f.is_focused(window)) {
            Ring::Tree
        } else if self.sidebar_focus.is_focused(window) {
            Ring::Places
        } else if dual && self.tabs[self.active].right_active {
            Ring::Right
        } else {
            Ring::Left
        };
        if self.editing_address {
            self.finish_address_edit();
        }
        match next_ring(here, forward, !self.tabs_vertical, tree.is_some(), places, dual) {
            Ring::Tabs => {
                self.tabbar_cursor = self.active;
                window.focus(&self.tabbar_focus, cx);
            }
            Ring::Places => {
                // (on the open place's row when it has one, as Explorer's navigation pane starts on the open folder)
                let cur = self.active_tab().read(cx).location().clone();
                self.sidebar_kb = self.sidebar_kb_rows.borrow().iter().position(|l| *l == cur).unwrap_or(0);
                window.focus(&self.sidebar_focus, cx);
            }
            Ring::Tree => {
                if let Some(f) = tree {
                    window.focus(&f, cx);
                    self.tree_keyboard_entered(cx);
                }
            }
            to => {
                self.set_active_pane(to == Ring::Right, cx);
                self.focus_active(window, cx);
                self.active_tab().clone().update(cx, |v, cx| v.keyboard_entered(cx));
            }
        }
        cx.notify();
    }

    /// A key while the tab bar has the keyboard (Settings → "tab_focus_cycle"): Left and Right (Home, End) move its ring over the
    /// tabs, Enter or Space brings the ringed tab forward and the keyboard stays here, Tab and Shift+Tab go on round, Esc goes back
    /// to the list.
    fn tabbar_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &keystroke.modifiers;
        if m.control || m.alt || m.platform || self.tabs.is_empty() {
            return;
        }
        let key = keystroke.key.as_str();
        match key {
            "tab" => self.cycle_ring(!m.shift, window, cx),
            "enter" | "space" if !m.shift => {
                let ix = self.tabbar_cursor.min(self.tabs.len() - 1);
                self.activate(ix, window, cx);
                window.focus(&self.tabbar_focus, cx);
            }
            "escape" => {
                self.focus_active(window, cx);
                cx.notify();
            }
            _ => match tabbar_step(self.tabbar_cursor, self.tabs.len(), key).filter(|_| !m.shift) {
                Some(to) => {
                    self.tabbar_cursor = to;
                    cx.notify();
                }
                None => return,
            },
        }
        cx.stop_propagation();
    }

    /// A key while the sidebar's places have the keyboard (Settings → "tab_focus_cycle", the folder tree off): Up and Down (Home,
    /// End) move the ring over the places, Enter or Space opens the ringed one in the pane and the keyboard stays here, as in
    /// Explorer's navigation pane; Tab and Shift+Tab go on round, Esc goes back to the list.
    fn sidebar_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        let n = self.sidebar_kb_rows.borrow().len();
        match keystroke.key.as_str() {
            "tab" => self.cycle_ring(!m.shift, window, cx),
            "escape" => {
                self.focus_active(window, cx);
                cx.notify();
            }
            "enter" | "space" if !m.shift => {
                let Some(target) = self.sidebar_kb_rows.borrow().get(self.sidebar_kb.min(n.saturating_sub(1))).cloned() else { return };
                self.navigate(target, window, cx);
                window.focus(&self.sidebar_focus, cx);
                cx.notify();
            }
            key => match sidebar_step(self.sidebar_kb, n, key).filter(|_| !m.shift) {
                Some(to) => {
                    self.sidebar_kb = to;
                    cx.notify();
                }
                None => return,
            },
        }
        cx.stop_propagation();
    }

    fn new_view(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) -> Entity<FolderView> {
        let places = self.places.clone();
        let images = self.images.clone();
        let tab = cx.new(|cx| FolderView::new(loc, places, images, cx));
        if let Some(pk) = self.picker.clone() {
            tab.update(cx, |v, cx| v.set_picking(pk.patterns(), pk.folders_only(), cx));
        }
        let sub = cx.subscribe_in(&tab, window, |this, emitter, ev: &FolderEvent, window, cx| match ev {
            FolderEvent::Picked(paths) => crate::picker::picked(this, paths.clone(), window, cx),
            FolderEvent::PickerText(text) => crate::picker::pasted_text(this, text, window, cx),
            FolderEvent::SidebarMenu(path) => this.sidebar_menu(path.clone(), window, cx),
            FolderEvent::ToOtherPane(kind, paths) => {
                if let Some(other) = this.other_pane(emitter) {
                    let dest = match other.read(cx).location() {
                        loc if loc.cloud_address().is_some() => loc.cloud_address().map(Path::to_path_buf),
                        Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) && !rf_win::ftp::is_remote(p) && rf_win::network::server_root(p).is_none() => Some(p.clone()),
                        // a phone's (portable device's) folder: Windows' engine copies into it by its parsing name, as a paste does
                        loc @ Location::Shell { parsing, .. } if is_device_folder(loc) => Some(PathBuf::from(parsing)),
                        _ => None,
                    };
                    if let Some(dest) = dest {
                        crate::status_center::transfer(cx, *kind, paths.clone(), dest);
                    }
                }
            }
            FolderEvent::OpenInOtherPane(loc) => {
                if let Some(other) = this.other_pane(emitter) {
                    other.update(cx, |v, cx| v.navigate(loc.clone(), cx));
                }
            }
            // Discussion 3003: the archive opens in the second pane, the folder the user was in stays in the first. A tab with one
            // pane is split for it, so a single double-click gives the side-by-side view the setting promises.
            FolderEvent::OpenArchiveInOtherPane(loc) => {
                let ix = this.active;
                if this.tabs[ix].right.is_none() {
                    this.toggle_dual_pane(window, cx);
                }
                if let Some(right) = this.tabs[ix].right.clone() {
                    this.tabs[ix].right_active = true;
                    right.update(cx, |v, cx| v.navigate(loc.clone(), cx));
                    this.focus_active(window, cx);
                }
                cx.notify();
            }
            FolderEvent::OpenInNewTab(loc) => {
                // a view asked for by name (disk usage) is what the user wants to see now
                let wanted = matches!(loc, Location::DiskUsage(_));
                let front = wanted || cx.global::<crate::settings::Settings>().focus_new_tab;
                this.open_tab_beside(loc.clone(), None, front, window, cx);
            }
            FolderEvent::OpenInNewTabSelecting(loc, name) => {
                let front = cx.global::<crate::settings::Settings>().focus_new_tab;
                this.open_tab_beside(loc.clone(), Some(name.clone()), front, window, cx);
            }
            FolderEvent::OpenInBackgroundTab(loc) => {
                // The user asked for the background by name: the tab in front stays, whatever the setting says.
                this.open_tab_beside(loc.clone(), None, false, window, cx);
            }
            // (and for the front: the new tab is the one shown)
            FolderEvent::OpenInFrontTab(loc) => this.open_tab_beside(loc.clone(), None, true, window, cx),
            FolderEvent::OpenInNewWindow(loc) => {
                let loc = loc.clone();
                let mut b = window.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                cx.defer(move |cx| {
                    crate::open_main_window_in_front_at(Some(loc), Some(WindowBounds::Windowed(b)), cx);
                });
            }
            FolderEvent::QuickLook => this.toggle_quick_look(cx),
            #[cfg(windows)]
            FolderEvent::CloudDirectLook => {
                if emitter.entity_id() == this.active_tab().entity_id() {
                    this.request_cloud_preview(cloud_preview::Action::DirectLook, cx);
                }
            }
            #[cfg(windows)]
            FolderEvent::CloudFollow => {
                if emitter.entity_id() == this.active_tab().entity_id() {
                    this.sync_cloud_preview(false, true, cx);
                    cx.notify();
                }
            }
            FolderEvent::CloseDirectLook => this.close_direct_look(cx),
            // (Windows' own Open / Save dialog closes on Escape: ours too, issue 389)
            FolderEvent::Escape => {
                if this.picker.is_some() {
                    crate::picker::cancel(this, window);
                }
            }
            FolderEvent::StartFilter(text) => {
                // the first letter opens the bar with it; the next ones are typed into the bar, which has the focus now
                let q = format!("{}{text}", emitter.read(cx).filter.query);
                this.filter_bar = true;
                this.filter_arrow_used = false;
                this.filter_input.update(cx, |s, cx| {
                    s.set_value(q.clone(), window, cx);
                    s.focus(window, cx);
                });
                emitter.update(cx, |v, cx| v.set_query(q, cx));
                cx.notify();
            }
            FolderEvent::StartSearch(text) => {
                // the first letter opens the search box with it; the next ones are typed into the box, which has the focus now (live
                // filter of this folder; Enter searches the subfolders too)
                let q = if this.search_mode { format!("{}{text}", this.search.read(cx).value()) } else { text.clone() };
                this.enter_search(window, cx);
                this.search.update(cx, |s, cx| {
                    s.set_value(q.clone(), window, cx);
                    s.focus(window, cx);
                });
                emitter.update(cx, |v, cx| v.set_query(q, cx));
                cx.notify();
            }
            FolderEvent::NeedPassword(archive, wrong) => {
                let view = emitter.downgrade();
                crate::archive_view::ask_password(archive.clone(), *wrong, window, cx, move |cx| {
                    let _ = view.update(cx, |v, cx| v.refresh(cx));
                });
            }
            FolderEvent::SftpQuestion(q) => crate::sftp_ask::ask(q.clone(), emitter.downgrade(), window, cx),
            FolderEvent::FtpQuestion(q) => crate::ftp_ask::ask(q.clone(), emitter.downgrade(), window, cx),
            FolderEvent::BulkRename(paths) => this.open_bulk_rename(paths.clone(), window, cx),
            FolderEvent::AddToShelf(paths) => {
                let paths = paths.clone();
                this.shelf.update(cx, |s, cx| {
                    s.add(paths, cx);
                });
                this.shelf_open = true;
                cx.notify();
            }
        });
        self._subs.push(sub);
        cx.observe(&tab, |_, _, cx| cx.notify()).detach();
        tab
    }

    /// `open_tab`, then selects `select` (a name in that folder) once it is listed.
    pub fn open_tab_selecting(&mut self, loc: Location, select: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        // a file to be shown selected, asked for by another program: one pane, if so set (discussion 1244: "the same folder open on
        // both sides makes it harder to spot the selection")
        self.single_pane_once = select.is_some() && cx.global::<crate::settings::Settings>().reveal_single_pane;
        let before = self.tabs.len();
        self.open_tab(loc, window, cx);
        self.single_pane_once = false;
        if let Some(name) = select {
            if self.tabs.len() > before {
                self.active_tab().update(cx, |v, _| v.set_reselect(name));
            } else {
                // the folder's open tab was reused (Settings > Tabs, issue 4533): it is listed already, so no listing to come would
                // apply a pending selection; it is selected now (or once the tab's own listing still running ends)
                self.active_tab().update(cx, |v, cx| v.select_now(name, cx));
            }
        }
    }

    /// A tab for `loc` at the end of the strip, left in the background (no animation, the active tab stays).
    pub(crate) fn add_quiet_tab(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.new_view(loc, window, cx);
        self.tabs.push(Tab::new(view));
    }

    /// Another tab that shows Settings: Settings is opened once per window, a second request goes to that tab (issue 281).
    fn settings_tab_elsewhere(&self, cx: &App) -> Option<usize> {
        self.tabs.iter().enumerate().find_map(|(i, t)| {
            let shows = std::iter::once(&t.left).chain(t.right.as_ref()).any(|v| matches!(v.read(cx).location(), Location::Settings));
            (i != self.active && shows).then_some(i)
        })
    }

    /// A tab that shows `loc` in one of its panes: the active one when it does, else the first.
    /// The tab (the one in front first) that shows `loc`, with This PC and Home taken for one place when `this_pc_opens_home` sends
    /// This PC to Home.
    fn tab_showing_place(&self, loc: &Location, this_pc_opens_home: bool, cx: &App) -> Option<usize> {
        let shows = |t: &Tab| std::iter::once(&t.left).chain(t.right.as_ref()).any(|v| same_place(v.read(cx).location(), loc, this_pc_opens_home));
        if self.tabs.get(self.active).is_some_and(shows) { Some(self.active) } else { self.tabs.iter().position(shows) }
    }

    fn tab_showing(&self, loc: &Location, cx: &App) -> Option<usize> {
        let shows = |t: &Tab| std::iter::once(&t.left).chain(t.right.as_ref()).any(|v| v.read(cx).location() == loc);
        if self.tabs.get(self.active).is_some_and(shows) { Some(self.active) } else { self.tabs.iter().position(shows) }
    }

    /// A folder opened in a new tab from outside the file list (the sidebar, the folder tree, the address bar, a bookmark), by a
    /// middle click or Ctrl+click: in front or behind as Settings › General › "Always switch to a folder opened in a new tab" says, the
    /// same as from the list; `shift` turns it round for this one click, as in browsers.
    pub(crate) fn open_tab_as_set(&mut self, loc: Location, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        let front = cx.global::<crate::settings::Settings>().focus_new_tab != shift;
        self.open_tab_beside(loc, None, front, window, cx);
    }

    /// A tab the user opens in this window, shown at once (`front`) or left behind, with `select` selected in it. "New tabs open
    /// beside the current one" puts it right after the tab in front instead of at the end (#1783).
    fn open_tab_beside(&mut self, loc: Location, select: Option<String>, front: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (from, count) = (self.active, self.tabs.len());
        let me = self.tabs.get(from).map(|t| t.left.entity_id());
        let openers: Vec<Option<EntityId>> = self.tabs.iter().map(|t| t.opener).collect();
        self.open_tab_selecting(loc, select, window, cx);
        // (a page that is open once per window may have come to the front instead)
        let added = self.tabs.len() > count;
        let beside = me.filter(|_| added && cx.global::<crate::settings::Settings>().new_tabs_beside);
        if let Some(me) = beside {
            self.move_tab(count, beside_slot(&self.pinned_flags(), &openers, from, &me), window, cx);
        }
        let opened = self.active;
        if added && !front {
            self.activate(from, window, cx);
            if let Some(t) = self.tabs.get_mut(opened).filter(|_| opened != from) {
                t.opener = beside;
            }
        }
    }

    pub fn open_tab(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        // Settings, the Recycle Bin and HyperDownload's page are one tab per window: a second request goes to the tab that is there
        // (issues 281, 300, 1412). Home is not in this rule: a new tab IS a Home tab.
        // (a new tab the user asked for is never "the tab already there": with new tabs opening the current folder, the tab in front
        // showed it, and Ctrl+T only went back to it, Discord 2026-12-22)
        let reuse = !std::mem::take(&mut self.asked_new_tab) && should_reuse_tab(&loc, cx.global::<crate::settings::Settings>().reuse_existing_tab);
        if reuse
            && let Some(ix) = self.tab_showing(&loc, cx)
        {
            self.activate(ix, window, cx);
            return;
        }
        let view = self.new_view(loc, window, cx);
        self.tabs.push(Tab::new(view.clone()));
        let ix = self.tabs.len() - 1;
        // Settings → Appearance → Animations: a new tab grows into the strip. Purely visual:
        // the tab is already open and usable.
        let animate = crate::settings::animations();
        cx.set_reduce_motion(!animate);
        if animate {
            self.tab_anim_serial += 1;
            let serial = self.tab_anim_serial;
            self.tab_anim = Some((view, serial));
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(TAB_ANIM_MS + PLUS_ANIM_MS + 100)).await;
                let _ = this.update(cx, |ws, cx| {
                    if ws.tab_anim.as_ref().is_some_and(|(_, s)| *s == serial) {
                        ws.tab_anim = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.activate(ix, window, cx);
        // Settings → "Open new tabs in dual pane" (pickers stay single-pane): a folder's tab, and Home's too (discussion 1233: the window's first tab, at Home,
        // stayed a single pane; Home on both sides is the start of picking a source and a destination)
        let dual_kind = {
            let loc = self.tabs[ix].left.read(cx).location();
            loc.path().is_some() || matches!(loc, Location::Home)
        };
        if self.picker.is_none() && cx.global::<crate::settings::Settings>().dual_pane_new_tabs && dual_kind && !self.single_pane_once {
            self.toggle_dual_pane(window, cx);
        }
    }

    /// Files are being dragged; `over` tells whether the pointer is on tab `i`. Held on an
    /// inactive tab for a moment, that tab comes forward so the files can be dropped into it.
    fn drag_over_tab(&mut self, i: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.drag_hover_tab.map(|(t, _)| t);
        if !over {
            if current == Some(i) {
                self.drag_hover_tab = None;
            }
            return;
        }
        if i == self.active || current == Some(i) {
            return;
        }
        self.tab_anim_serial += 1;
        let serial = self.tab_anim_serial;
        self.drag_hover_tab = Some((i, serial));
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(DRAG_HOVER_MS)).await;
            let _ = this.update_in(cx, |ws, window, cx| {
                // still on the same tab and still dragging
                if ws.drag_hover_tab == Some((i, serial)) && cx.has_active_drag() && i < ws.tabs.len() {
                    ws.drag_hover_tab = None;
                    ws.activate(i, window, cx);
                }
            });
        })
        .detach();
    }

    /// Opens/closes the second pane of the current tab (it starts at the same folder).
    fn toggle_dual_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].right.is_some() {
            // the pane that stays: the left one, unless Settings says the left one goes, or the one not in use (discussion 970)
            let close_left = match cx.global::<crate::settings::Settings>().dual_pane_close {
                crate::settings::DualPaneClose::Right => false,
                crate::settings::DualPaneClose::Left => true,
                crate::settings::DualPaneClose::Inactive => self.tabs[ix].right_active,
            };
            if close_left && let Some(right) = self.tabs[ix].right.take() {
                self.tabs[ix].left = right;
            }
            self.tabs[ix].right = None;
            self.tabs[ix].right_active = false;
            self.tabs[ix].left.update(cx, |v, _| v.leave_split());
        } else {
            let loc = self.tabs[ix].left.read(cx).location().clone();
            if !dual_pane_allowed(self.picker.is_some(), matches!(loc, Location::Settings)) {
                return; // Pickers and Settings stay single-pane (issues 281, 1005)
            }
            let view = self.new_view(loc, window, cx);
            view.update(cx, |v, _| v.dual = true);
            self.tabs[ix].left.update(cx, |v, _| v.dual = true);
            self.tabs[ix].right = Some(view);
            self.tabs[ix].right_active = true;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Shift+F2: the two panes' folders are compared, or no longer. Each pane marks what the other folder lacks, what is newer or
    /// older there and what differs (as Total Commander's "Compare directories"). The marks follow the folders as they change. A
    /// tab with one pane gets its second pane first. Nothing is selected, on and off: the user's selection stays theirs ("Farklı
    /// olanları seç" selects what is worth copying when asked).
    fn toggle_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].right.is_none() {
            self.toggle_dual_pane(window, cx);
        }
        let Tab { left, right, .. } = self.tabs[ix].clone();
        // (Settings stays a single pane)
        let Some(right) = right else { return };
        if left.read(cx).is_compared() {
            for v in [&left, &right] {
                v.update(cx, |v, cx| {
                    v.compare = None;
                    cx.notify();
                });
            }
        } else {
            let (first, second) = crate::folder_view::compare::CompareLink::pair(&left, &right);
            for (v, link) in [(&left, first), (&right, second)] {
                v.update(cx, |v, cx| {
                    v.compare = Some(link);
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// "Farklı olanları seç": the active pane selects what is worth copying to the other one, the tab's comparison started first
    /// if it is not on. The other pane's selection is left as it is.
    fn select_compare_differences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs[self.active].left.read(cx).is_compared() {
            self.toggle_compare(window, cx);
        }
        let pane = self.active_tab().clone();
        pane.update(cx, |v, cx| v.select_compare_differences(cx));
    }

    /// "Alt klasörleri de karşılaştır": the subfolders of the two panes compared too, or no longer; the tab's comparison started
    /// first if it is not on (and then the subfolders are switched on).
    fn compare_subfolders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs[self.active].left.read(cx).is_compared() {
            self.toggle_compare(window, cx);
        }
        let Tab { left, right, .. } = self.tabs[self.active].clone();
        let Some(right) = right else { return };
        let on = !left.read(cx).compare_subfolders();
        left.update(cx, |v, cx| {
            v.set_compare_subfolders(on);
            cx.notify();
        });
        right.update(cx, |_, cx| cx.notify());
    }

    /// The files that only their contents can tell apart (same name, size and time in both panes) read and compared, the tab's
    /// comparison started first if it is not on.
    fn compare_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs[self.active].left.read(cx).is_compared() {
            self.toggle_compare(window, cx);
        }
        let Tab { left, right, .. } = self.tabs[self.active].clone();
        if let Some(right) = right {
            crate::folder_view::compare::check_contents(&left, &right, window, cx);
        }
    }

    /// Names the pane that owns the settings page's lens: the focused pane of the shown tab when `owner`, else none.
    fn assign_settings_lens(&self, owner: bool, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let focused = tab.view().clone();
        for v in std::iter::once(&tab.left).chain(tab.right.as_ref()) {
            let on = owner && *v == focused;
            if v.read(cx).lens_owner != on {
                v.update(cx, |v, _| v.lens_owner = on);
            }
        }
    }

    /// The pane next to `view` when its tab is split.
    fn other_pane(&self, view: &Entity<FolderView>) -> Option<Entity<FolderView>> {
        self.tabs.iter().find_map(|t| match &t.right {
            Some(r) if r == view => Some(t.left.clone()),
            Some(r) if &t.left == view => Some(r.clone()),
            _ => None,
        })
    }

    fn set_active_pane(&mut self, right: bool, cx: &mut Context<Self>) {
        let t = &mut self.tabs[self.active];
        if t.right.is_some() && t.right_active != right {
            t.right_active = right;
            self.filter_arrow_used = false;
            cx.notify();
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let other = ix != self.active;
        self.filter_arrow_used = false;
        self.active = ix;
        self.tabs[ix].opener = None;
        if other {
            // a bin shown in the tab that comes to the front is read again (issue 609)
            self.active_tab().update(cx, |v, cx| v.reload_bin(cx));
            if let Some(t) = self.tabs.get(ix) {
                t.left.update(cx, |v, cx| v.play_tab_entrance(cx));
                if let Some(r) = &t.right {
                    r.update(cx, |v, cx| v.play_tab_entrance(cx));
                }
            }
        }
        let q = self.active_tab().read(cx).filter.query.clone();
        self.search.update(cx, |s, cx| s.set_value(q, window, cx));
        self.finish_address_edit();
        self.focus_active(window, cx);
        cx.notify();
    }

    fn select_tab_number(&mut self, num: usize, window: &mut Window, cx: &mut Context<Self>) {
        let s = cx.global::<crate::settings::Settings>();
        if !s.ctrl_number_tabs {
            cx.propagate();
            return;
        }
        if let Some(ix) = tab_index_for_number(num, self.tabs.len(), s.ctrl_number_tabs, s.ctrl_9_last_tab) {
            self.activate(ix, window, cx);
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        // The index comes from the tab strip as it was last drawn: a second quick click on a close button (or a middle click) can arrive
        // before the strip is drawn again, naming a tab that is already gone ("removal index (is 2) should be < len (is 2)", a panic in
        // discussion 1478). Such a click closes nothing.
        if ix >= self.tabs.len() {
            return;
        }
        // a pinned tab is closed only after it is unpinned (Ctrl+W, a middle click and the menu all come through here)
        if self.tabs.get(ix).is_some_and(|t| t.pinned) {
            return;
        }
        // the active index may stay the same while the tab under it changes: re-scroll
        self.tab_scrolled_to = None;
        // the folder the tab ended on goes to Windows' recent items, so Home's Recent list has it (issue 437: only the last one,
        // not every folder the tab passed through)
        if let Some(Location::Path(dir)) = self.tabs.get(ix).map(|t| t.view().read(cx).location().clone())
            && !rf_core::hyperdrive::is_cloud(&dir)
        {
            std::thread::spawn(move || rf_win::shell::note_recent(&dir));
        }
        if self.tabs.len() <= 1 {
            // the window can stay, its tab going Home (issue 456); a Home tab stays as it is
            if cx.global::<crate::settings::Settings>().last_tab_close == crate::settings::LastTabClose::Home {
                if !matches!(self.active_tab().read(cx).location(), Location::Home) {
                    self.navigate(Location::Home, window, cx);
                }
                return;
            }
            // `remove_window` below does not go through `on_window_should_close`, so hide here: closing the last tab of
            // the last window must vanish at once, before the save and the indexer's shutdown (issue 3699).
            Self::hide_window(window);
            self.save_session(window, cx);
            Self::release_preview_host(window);
            window.remove_window();
            return;
        }
        let tab = self.tabs.remove(ix);
        self.closed.push(tab.view().read(cx).location().clone());
        let next = if self.active > ix || self.active >= self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.activate(next.min(self.tabs.len() - 1), window, cx);
    }

    /// A press on tab `ix`: it comes to the front, and with Settings › "Double click closes a tab" on, a second press at once closes
    /// it (issue 2906). A pinned tab is never closed this way, as its x is not shown either. Off by default: a double click is easy to
    /// make by accident.
    fn tab_pressed(&mut self, ix: usize, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closes = click_count == 2 && cx.global::<crate::settings::Settings>().double_click_closes_tab && self.tabs.get(ix).is_some_and(|t| !t.pinned);
        if closes {
            self.close_tab(ix, window, cx);
        } else {
            self.activate(ix, window, cx);
        }
    }

    /// Removes a temporarily-snapped tab when the pointer drags back out of the tab bar or cancels (without recording it in closed-tab history).
    fn remove_snapped_tab(&mut self, ix: usize, restore_active: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() && self.tabs.len() > 1 {
            self.tabs.remove(ix);
            self.tab_scrolled_to = None;
            self.activate(restore_active.min(self.tabs.len() - 1), window, cx);
        }
    }

    /// Opens the saved session `name` in this window: its tabs (with their split panes and its active tab) take the place of the ones
    /// that were open, which go to the closed tabs (Ctrl+Shift+T brings them back).
    fn take_named_session(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(named) = cx.global::<crate::settings::Settings>().saved_sessions.iter().find(|s| s.name == name).cloned() else { return };
        let old = self.tabs.len();
        self.append_session_tabs(&named.tabs, &named.panes, window, cx);
        if self.tabs.len() == old {
            // (a session with no tab leaves the window as it is)
            return;
        }
        for i in (0..old).rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.apply_marks(0, &named.marks);
        self.tab_scrolled_to = None;
        self.session_name = Some(named.name.clone());
        let a = named.active.min(self.tabs.len() - 1);
        self.activate(a, window, cx);
    }

    fn close_other_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keep = self.active;
        let keep_left = self.tabs[keep].left.clone();
        for i in others_to_close(&self.pinned_flags(), keep).into_iter().rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        // (the pinned tabs that stay are in front of it)
        let ix = self.tabs.iter().position(|t| t.left == keep_left).unwrap_or(0);
        self.activate(ix, window, cx);
    }

    /// Each tab's pinned flag, in order.
    fn pinned_flags(&self) -> Vec<bool> {
        self.tabs.iter().map(|t| t.pinned).collect()
    }

    /// A new tab asked for by the user (Ctrl+T, "+", the tab menu): Home, or the folder of the tab in front when the setting says so.
    fn open_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = cx.global::<crate::settings::Settings>();
        let current = s.new_tab_opens == crate::settings::NewTabOpens::Current;
        // a folder of the user's own (while it is there; else Home)
        let own = (s.new_tab_opens == crate::settings::NewTabOpens::Folder && !s.new_tab_folder.is_empty())
            .then(|| PathBuf::from(&s.new_tab_folder))
            .filter(|p| p.is_dir());
        let front = self.tabs.get(self.active).map(|t| t.view().read(cx).location().clone());
        let start = own.map(Location::Path).unwrap_or_else(|| new_tab_start(current, front));
        // (Settings, the Recycle Bin and HyperDownload's page stay one tab per window even so)
        self.asked_new_tab = !one_tab_per_window(&start);
        self.open_tab_beside(start, None, true, window, cx);
        self.asked_new_tab = false;
        if cx.global::<crate::settings::Settings>().new_tab_address {
            // (on the next frame: the new tab's address bar is not drawn yet, and a focus target outside the frame is dropped)
            cx.on_next_frame(window, |this, window, cx| this.begin_address_edit(window, cx));
        }
    }

    /// Closes every tab and leaves one at Home (the closed ones can be reopened, Ctrl+Shift+T).
    fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.tabs.len();
        self.open_tab(Location::Home, window, cx);
        let home = self.tabs.last().map(|t| t.left.clone());
        // (the new tab is the last one; pinned tabs stay)
        for i in (0..old.min(self.tabs.len().saturating_sub(1))).rev() {
            if self.tabs[i].pinned {
                continue;
            }
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        let ix = self.tabs.iter().position(|t| Some(&t.left) == home.as_ref()).unwrap_or(0);
        self.activate(ix, window, cx);
    }

    /// Closes the tabs that show what another tab shows (discussion 853, "Close duplicated tabs"): see [`duplicate_tabs`]. They can be
    /// reopened as any closed tab.
    fn close_duplicate_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = self.duplicates_to_close(cx);
        if gone.is_empty() {
            return;
        }
        let active_left = self.tabs[self.active].left.clone();
        for i in gone.into_iter().rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        let ix = self.tabs.iter().position(|t| t.left == active_left).unwrap_or(0);
        self.activate(ix, window, cx);
    }

    /// The duplicated tabs that "Close duplicated tabs" closes (a pinned one stays).
    fn duplicates_to_close(&self, cx: &App) -> Vec<usize> {
        duplicate_tabs(&self.tab_keys(cx), self.active).into_iter().filter(|i| !self.tabs[*i].pinned).collect()
    }

    /// What each tab shows: its left pane's place and its right pane's, if it has one.
    fn tab_keys(&self, cx: &App) -> Vec<(Location, Option<Location>)> {
        self.tabs.iter().map(|t| (t.left.read(cx).location().clone(), t.right.as_ref().map(|r| r.read(cx).location().clone()))).collect()
    }

    fn close_tabs_to_side(&mut self, ix: usize, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keep_left) = self.tabs.get(ix).map(|t| t.left.clone()) else { return };
        for i in side_to_close(&self.pinned_flags(), ix, right).into_iter().rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        let ix = self.tabs.iter().position(|t| t.left == keep_left).unwrap_or(0);
        self.activate(ix, window, cx);
    }

    fn move_tab(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        // pinned tabs stay at the left end: a tab dropped across that line goes to its own side of it
        let to = drag_destination(&self.pinned_flags(), from, to);
        if from == to {
            return;
        }
        let active_left = self.tabs[self.active].left.clone();
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = self.tabs.iter().position(|t| t.left == active_left).unwrap_or(0);
        let _ = window;
        cx.notify();
    }

    /// Pins tab `ix` (it moves behind the other pinned tabs) or unpins it (it moves in front of the unpinned ones).
    fn set_tab_pinned(&mut self, ix: usize, pin: bool, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() || self.tabs[ix].pinned == pin {
            return;
        }
        let to = pin_destination(&self.pinned_flags(), ix);
        let active_left = self.tabs[self.active].left.clone();
        let mut tab = self.tabs.remove(ix);
        tab.pinned = pin;
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.left == active_left).unwrap_or(0);
        self.tab_scrolled_to = None;
        cx.notify();
    }

    /// Asks for a name for tab `ix`. The name shows in the tab instead of the folder's name (an empty one gives the folder's name back).
    fn rename_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        let folder = tab.view().read(cx).title(cx);
        let left = tab.left.clone();
        let current = tab.name.clone().unwrap_or_default();
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Yeniden adlandır"),
            None,
            Some((current, folder)),
            vec![
                crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| {
                    let name = text.unwrap_or_default().trim().to_string();
                    // (looked up again: the tabs may have moved while the box was open)
                    let _ = me.update(cx, |ws, cx| {
                        if let Some(t) = ws.tabs.iter_mut().find(|t| t.left == left) {
                            t.name = (!name.is_empty()).then_some(name);
                        }
                        cx.notify();
                    });
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// Asks for a name and saves this window's tabs under it (`settings::NamedSession`). The name offered is always the first
    /// "Oturum N" not taken, and a name that is taken - the window's own session's too - is replaced only after a second press of
    /// Kaydet, which the question asks for (issue 742: "Oturum 1" was offered again and the saved one replaced without a word. Twice
    /// the window's own session was let through as "an update"; the reporter read that as the same fault both times, and a save that
    /// replaces something without asking is one, whatever the dialog's small print says).
    fn save_named_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tabs, panes, marks) = self.session_now(cx);
        let active = self.active;
        let taken: Vec<String> = cx.global::<crate::settings::Settings>().saved_sessions.iter().map(|s| s.name.clone()).collect();
        let first = free_session_name(&taken);
        let asked = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Oturumu kaydet"),
            Some(t!("Bu penceredeki sekmeler bu adla kaydedilecek. Kaydedilen bir oturumu açmak için sekme menüsünden Oturum aç'ı seçin; yeni bir pencerede açılır.").to_string()),
            Some((first, String::new())),
            vec![
                crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| {
                    let name = text.unwrap_or_default().trim().to_string();
                    if name.is_empty() {
                        return Err(t!("Bir ad yazın.").to_string());
                    }
                    // a session of this name: replaced only when Kaydet is pressed again for the same name
                    // (compared as the save itself compares names: without regard to case)
                    if taken.iter().any(|t| t.eq_ignore_ascii_case(&name)) && asked.borrow().as_deref() != Some(name.as_str()) {
                        *asked.borrow_mut() = Some(name.clone());
                        return Err(t!("Bu adla kaydedilmiş bir oturum var. Üzerine yazmak için yeniden Kaydet'e basın.").to_string());
                    }
                    let session = crate::settings::NamedSession { name: name.clone(), tabs: tabs.clone(), panes: panes.clone(), active, marks: marks.clone() };
                    crate::settings::update(cx, move |s| remember_named(&mut s.saved_sessions, session));
                    // (the window now holds that session: its name goes beside the tabs)
                    let _ = me.update(cx, |ws, cx| {
                        ws.session_name = Some(name.clone());
                        cx.notify();
                    });
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    fn tab_menu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let act = |f: fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>)| {
            let me = me.clone();
            move |w: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |ws, cx| f(ws, ix, w, cx));
            }
        };
        let n = self.tabs.len();
        let flags = self.pinned_flags();
        let is_pinned = flags.get(ix).copied().unwrap_or(false);
        let items = vec![
            Item::action(t!("Yeni sekme"), MenuIcon::Lucide(L::Plus), act(|ws, _, w, cx| ws.open_new_tab(w, cx))).hint("Ctrl+T"),
            Item::action(t!("Sekmeyi çoğalt"), MenuIcon::Lucide(L::Copy), act(|ws, ix, w, cx| {
                if let Some(loc) = ws.tabs.get(ix).map(|t| t.view().read(cx).location().clone()) {
                    ws.open_tab_beside(loc, None, true, w, cx);
                }
            }))
            .hint("Ctrl+Shift+K"),
            Item::action(t!("Yeni pencereye taşı"), MenuIcon::Lucide(L::AppWindow), act(|ws, ix, w, cx| ws.detach_tab(ix, w, cx))).enabled(n > 1),
            if is_pinned {
                Item::action(t!("Sabitlemeyi kaldır"), MenuIcon::Lucide(L::PinOff), act(|ws, ix, _, cx| ws.set_tab_pinned(ix, false, cx)))
            } else {
                Item::action(t!("Sabitle"), MenuIcon::Lucide(L::Pin), act(|ws, ix, _, cx| ws.set_tab_pinned(ix, true, cx)))
            },
            Item::action(t!("Yeniden adlandır"), MenuIcon::Lucide(L::Pencil), act(|ws, ix, w, cx| ws.rename_tab(ix, w, cx))),
            Item::Separator,
            Item::action(t!("Diğer sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| {
                ws.active = ix;
                ws.close_other_tabs(w, cx)
            }))
            .enabled(!others_to_close(&flags, ix).is_empty()),
            Item::action(t!("Soldaki sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| ws.close_tabs_to_side(ix, false, w, cx)))
                .enabled(!side_to_close(&flags, ix, false).is_empty()),
            Item::action(t!("Sağdaki sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| ws.close_tabs_to_side(ix, true, w, cx)))
                .enabled(!side_to_close(&flags, ix, true).is_empty()),
            Item::action(t!("Yinelenen sekmeleri kapat"), MenuIcon::None, act(|ws, _, w, cx| ws.close_duplicate_tabs(w, cx)))
                .enabled(!self.duplicates_to_close(cx).is_empty()),
            Item::action(t!("Tüm sekmeleri kapat"), MenuIcon::None, act(|ws, _, w, cx| ws.close_all_tabs(w, cx))),
            Item::action(t!("Sekmeyi kapat"), MenuIcon::Lucide(L::X), act(|ws, ix, w, cx| ws.close_tab(ix, w, cx))).hint("Ctrl+W").enabled(!is_pinned),
            Item::Separator,
            Item::action(t!("Kapatılan sekmeyi yeniden aç"), MenuIcon::Lucide(L::RotateCcw), act(|ws, _, w, cx| {
                if let Some(loc) = ws.closed.pop() {
                    ws.open_tab(loc, w, cx);
                }
            }))
            .hint("Ctrl+Shift+T")
            .enabled(!self.closed.is_empty()),
            Item::Separator,
            Item::action(t!("Oturumu kaydet…"), MenuIcon::Lucide(L::Save), act(|ws, _, w, cx| ws.save_named_session(w, cx))),
        ];
        // the saved sessions: each opens in a new window; a second list removes one
        let saved: Vec<String> = cx.global::<crate::settings::Settings>().saved_sessions.iter().map(|s| s.name.clone()).collect();
        let mut items = items;
        // the tab's folder in a terminal, as the tab's own small button does (a Discord request, 2026-12-04: with that button
        // switched off in Settings there was no way to it from the tab)
        if let Some(dir) = self.tabs.get(ix).and_then(|t| tab_terminal_dir(t.view().read(cx).location())) {
            #[cfg(windows)]
            let in_explorer = dir.clone();
            let open = move |_: &mut Window, _: &mut App| {
                let dir = dir.clone();
                // (through the menu's path: it starts inalterm when that is the terminal chosen; this one opened Windows Terminal then)
                crate::ctx_menu::open_terminal(dir);
            };
            items.insert(5, Item::action(t!("Terminalde aç"), MenuIcon::Lucide(L::SquareTerminal), open));
            // the tab's folder in Windows' own File Explorer, for what only Explorer's menus carry, such as an encryption
            // program's right-click entries (issue 2845). Explorer's own "open in new window" verb, so it is not handed back to us
            // when rustyfiles is the default; its window is left alone by the catch of Explorer windows
            #[cfg(windows)]
            items.insert(
                6,
                Item::action(t!("Dosya Gezgini'nde aç"), MenuIcon::Lucide(L::FolderOpen), move |_, cx| {
                    let dir = in_explorer.clone();
                    cx.background_spawn(async move {
                        rf_win::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                        rf_win::default_fm::open_place_in_explorer(&dir.to_string_lossy());
                    })
                    .detach();
                }),
            );
        }
        if !saved.is_empty() {
            let open: Vec<Item> = saved
                .iter()
                .map(|n| {
                    let n = n.clone();
                    let me = me.clone();
                    Item::action(n.clone(), MenuIcon::None, move |w, cx| {
                        // (in this window when the setting says so: issue 41)
                        if cx.global::<crate::settings::Settings>().sessions_in_this_window
                            && let Some(ws) = me.upgrade()
                        {
                            ws.update(cx, |ws, cx| ws.take_named_session(&n, w, cx));
                        } else {
                            open_named_session(&n, cx);
                        }
                    })
                })
                .collect();
            let remove: Vec<Item> = saved
                .iter()
                .map(|n| {
                    let n = n.clone();
                    Item::action(n.clone(), MenuIcon::None, move |_, cx| {
                        let n = n.clone();
                        crate::settings::update(cx, move |s| s.saved_sessions.retain(|x| x.name != n));
                    })
                })
                .collect();
            items.push(Item::sub(t!("Oturum aç"), MenuIcon::Lucide(L::FolderOpen), open));
            items.push(Item::sub(t!("Oturumu sil"), MenuIcon::Lucide(L::Trash), remove));
        }
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// Breadcrumb chevron: pick a subfolder of `dir` (or a drive when `dir` is None).
    fn crumb_menu(&mut self, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let is_drives = dir.is_none();
        let dir_shown = dir.clone();
        // List on a worker (can stall on network/optical drives); the shell thread only shows the menu.
        let listing = cx.background_spawn(async move {
            let mut entries: Vec<(String, PathBuf)> = match &dir {
                None => rf_win::drives::visible_drives().into_iter().map(|d| (crate::places::drive_name(&d), d.root)).collect(),
                Some(d) => {
                    let mut v = Vec::new();
                    let _ = rf_win::list_dir(d, 4096, &|| false, &mut |b| {
                        for e in b {
                            if e.is_dir() && !e.is_hidden() {
                                v.push((e.name.to_string(), d.join(&*e.name)));
                            }
                        }
                    });
                    v.sort_by(|a, b| rf_core::sort::natural_cmp(&a.0, &b.0));
                    v
                }
            };
            entries.truncate(80);
            entries
        });
        let pos = window.mouse_position() + point(px(-12.), px(14.));
        cx.spawn_in(window, async move |this, cx| {
            use crate::fluent_menu::{Item, Menu, MenuIcon};
            let entries = listing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let me = cx.entity().downgrade();
                let folder = MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true));
                let items: Vec<Item> = if entries.is_empty() {
                    vec![Item::action(t!("(alt klasör yok)"), MenuIcon::None, |_, _| {}).enabled(false)]
                } else {
                    entries
                        .into_iter()
                        .map(|(n, path)| {
                            let me = me.clone();
                            let icon = if is_drives { MenuIcon::Lucide(L::HardDrive) } else { folder.clone() };
                            Item::action(n, icon, move |w, cx| {
                                let p = path.clone();
                                let _ = me.update(cx, |ws, cx| ws.navigate(Location::Path(p), w, cx));
                            })
                        })
                        .collect()
                };
                // (the surface of the file list's menu in either look, issue 294: in the Explorer look this list came on the other
                // menus' material while the context menu beside it was Explorer's opaque one)
                let view = crate::fluent_menu::show_context_original_icons(Menu { quick: Vec::new(), items }, pos, window, cx);
                this.crumb_open = Some((dir_shown, view));
            });
        })
        .detach();
    }

    /// The pointer came onto the arrow of `dir`: when the menu of another arrow is open, this arrow's menu takes its place.
    fn crumb_hovered(&mut self, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let other_open = self.crumb_open.as_ref().is_some_and(|(shown, view)| *shown != dir && crate::fluent_menu::is_showing(view, cx));
        if other_open {
            self.crumb_menu(dir, window, cx);
        }
    }

    fn close_direct_look(&mut self, cx: &mut Context<Self>) {
        crate::look::ipc::send(crate::look::ipc::Msg::Close, false);
        crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
        *LOOK_FOLLOWED.lock().unwrap() = None;
        cx.notify();
    }

    /// A key pressed while the preview pane has the keyboard. A click in the pane gives it to what was clicked (a sheet, to copy
    /// and search; selectable Markdown text, to keep its selection), and from there the keys of the file list never reached it:
    /// Space did not open DirectLook and the arrows did not move through the files until the list was clicked again, a click
    /// elsewhere in the pane being no help (a tester, 2026-12-21: "after clicking anywhere in the right pane Space no longer
    /// works"). Space does what it does in the list, and the keys that move through the list (which nothing in the pane uses) go
    /// to it; either way the list gets the keyboard back. A text box in the pane keeps its keys.
    pub(crate) fn preview_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.modified() {
            return;
        }
        let space = k.key == "space" && !k.modifiers.shift;
        let moves = matches!(k.key.as_str(), "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown");
        if !(space || moves) || window.context_stack().iter().any(|c| c.contains("Input")) {
            return;
        }
        cx.stop_propagation();
        let list = self.active_tab().clone();
        window.focus(&list.read(cx).focus.clone(), cx);
        if moves {
            // the key again, now that the list has the keyboard (after this one is done with); a held key repeats in the list
            let key = k.clone();
            window.defer(cx, move |window, cx| {
                window.dispatch_keystroke(key, cx);
            });
            return;
        }
        // holding Space repeats the key: one toggle per press, as in the list
        if ev.is_held {
            return;
        }
        if list.read(cx).can_preview() || crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            self.toggle_quick_look(cx);
        }
    }

    /// Boşluk: DirectLook'a (ayrı süreç) aç/kapat iletisi. DirectLook kapalıyken bir şey yapmaz.
    fn toggle_quick_look(&mut self, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering;
        #[cfg(windows)]
        if self.active_tab().read(cx).cloud_file().is_some() {
            return self.request_cloud_preview(cloud_preview::Action::Space, cx);
        }
        // Settings › DirectLook › "Space opens QuickLook": the file goes to QuickLook. A file
        // inside an archive is extracted first so QuickLook gets a real copy (issue 2998).
        let settings = cx.global::<crate::settings::Settings>();
        if settings.space_quicklook {
            match self.active_tab().read(cx).preview_target() {
                Some((path, _)) => crate::quicklook::space(path, PathBuf::from(&settings.quicklook_path)),
                None => log::info!("quicklook: Space with nothing QuickLook can open"),
            }
            return;
        }
        // Settings › DirectLook › "Space opens Seer": the file goes to Seer (a file inside an archive has no path it can open)
        if cx.global::<crate::settings::Settings>().space_seer {
            match self.active_tab().read(cx).preview_target() {
                Some((path, _)) if crate::archive_view::split_inside(&path).is_none() => crate::seer::space(path),
                target => log::info!("seer: Space with nothing Seer can open ({:?})", target.map(|(p, _)| p)),
            }
            return;
        }
        if !cx.global::<crate::settings::Settings>().directlook_enabled {
            return;
        }
        let open = crate::folder_view::QUICK_LOOK_OPEN.load(Ordering::Relaxed);
        // two files selected: DirectLook shows them side by side
        if !open {
            let tab = self.active_tab().read(cx);
            // (the upper one on the left; a selection of thousands is not walked for this)
            let two = if tab.selected.len() == 2 { tab.selection_shown_with_kind() } else { Vec::new() };
            if let Some((left, right)) = look_pair(&two, |p| crate::archive_view::split_inside(p).is_some()) {
                // the item under the cursor is one of the two: moving off it shows that next item alone, as before
                *LOOK_FOLLOWED.lock().unwrap() = tab.preview_target().map(|(p, _)| p);
                crate::look::ipc::send(crate::look::ipc::Msg::Compare(left, right), true);
                crate::folder_view::QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
                cx.notify();
                return;
            }
            // panes compared (Shift+F2) and the item under the cursor marked as not the same: it is shown beside the other pane's
            // file of the same name (issue 1912). Only when nothing else is selected: a selection of the user's own goes first.
            let alone = tab.selected.len() <= 1 && tab.selected.iter().all(|ei| tab.cursor_entry() == Some(*ei));
            if let Some((left, right)) = alone.then(|| tab.compare_pair_at_cursor(cx)).flatten() {
                *LOOK_FOLLOWED.lock().unwrap() = tab.preview_target().map(|(p, _)| p);
                crate::look::ipc::send(crate::look::ipc::Msg::Compare(left, right), true);
                crate::folder_view::QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
                cx.notify();
                return;
            }
        }
        let target = self.active_tab().read(cx).preview_target().map(|(p, e)| (p, e.size));
        match (open, target) {
            (true, None) => return self.close_direct_look(cx),
            (_, Some((path, size))) => {
                *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
                // an item inside an archive is extracted first; DirectLook decides whether to
                // close a visible preview or raise one buried behind this window / minimized (issue 4764)
                crate::archive_view::look_send(path, size, false);
                if !open {
                    crate::folder_view::QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
                }
            }
            (false, None) => {}
        }
        cx.notify();
    }

    fn release_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        // a pane inside a folder that goes holds its watcher there: it goes to the folder above the one that goes
        let key = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches('\\').to_lowercase();
        let views: Vec<Entity<FolderView>> =
            self.tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
        for v in views {
            let Some(here) = v.read(cx).location().path().map(key) else { continue };
            let gone = paths.iter().find(|p| {
                let r = key(p);
                !r.is_empty() && (here == r || (here.starts_with(&r) && here.as_bytes().get(r.len()) == Some(&b'\\')))
            });
            if let Some(parent) = gone.and_then(|p| p.parent()).map(Path::to_path_buf) {
                v.update(cx, |v, cx| v.navigate(Location::Path(parent), cx));
            }
        }
        if let Some(tree) = self.side_tree.view() {
            tree.update(cx, |t, cx| t.release_paths(paths, cx));
        }
    }

    fn release_drive(&mut self, letter: char, cx: &mut Context<Self>) {
        let views: Vec<Entity<FolderView>> =
            self.tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
        let mut moved = false;
        for v in views {
            let here = v.read(cx).location().path().is_some_and(|p| on_drive(p, letter));
            if here {
                v.update(cx, |v, cx| v.navigate(Location::Home, cx));
                moved = true;
            }
        }
        self.close_quick_look(cx);
        // the sidebar's folder tree lets go of the drive's open folders too: their watchers kept it "in use" (issue 1212)
        if let Some(tree) = self.side_tree.view() {
            tree.update(cx, |t, cx| t.release_drive(letter, cx));
        }
        self.preview.update(cx, |pv, cx| pv.release_drive(letter, cx));
        self.images.update(cx, |c, _| c.cancel_pending());
        if moved {
            log::info!("{letter}: is being removed; its panes went Home");
        }
        cx.notify();
    }

    fn close_quick_look(&mut self, cx: &mut Context<Self>) {
        if let Some(ql) = self.quick_look.take() {
            // release the hosted preview window before the pane takes it back
            ql.update(cx, |pv, _| pv.set_occluded(true));
        }
        crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
    }

    fn open_bulk_rename(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::bulk_rename::{BulkRename, BulkRenameEvent, can_bulk_rename};
        if !can_bulk_rename(&paths) {
            return;
        }
        let br = cx.new(|cx| BulkRename::new(paths, window, cx));
        self._bulk_sub = Some(cx.subscribe_in(&br, window, |this, _, ev: &BulkRenameEvent, window, cx| match ev {
            BulkRenameEvent::Close => {
                this.bulk = None;
                this._bulk_sub = None;
                this.with_tab(cx, |v, cx| v.soft_reload(cx));
                this.focus_active(window, cx);
                cx.notify();
            }
        }));
        self.bulk = Some(br);
        cx.notify();
    }

    /// The command palette (Ctrl+Shift+P), with past folders among the commands unless the setting turned that off.
    fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let with_folders = cx.global::<crate::settings::Settings>().palette_folder_history;
        self.toggle_palette(crate::command_palette::PaletteMode::Commands { with_folders }, window, cx)
    }

    /// Opens the palette listing what `mode` says, or closes it when it is open.
    fn toggle_palette(&mut self, mode: crate::command_palette::PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        use crate::command_palette::{CommandPalette, PaletteEvent, PaletteMode};
        self.quick_jump = None;
        self._quick_jump_sub = None;
        if self.palette.take().is_some() {
            self._palette_sub = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        // a rename box open under the palette ends: it would keep Escape for itself
        if self.active_view().read(cx).renaming.is_some() {
            self.active_view().update(cx, |v, cx| v.cancel_rename(window, cx));
        }
        let folders = match mode {
            PaletteMode::Commands { with_folders: false } => Vec::new(),
            _ => crate::folder_history::snapshot(),
        };
        // the tab search: this window's open tabs, then the closed ones, the last closed first
        let tabs = if mode == PaletteMode::Tabs {
            use crate::command_palette::TabEntry;
            let open = self.tabs.iter().enumerate().map(|(i, t)| {
                let v = t.view().read(cx);
                let detail = v.location().path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                TabEntry { label: v.title(cx), detail, closed: false, id: i }
            });
            // a closed tab's name goes through the translation as an open tab's does (`FolderView::title`): `Location::title` is
            // Turkish, so a closed Home tab read "Ana Sayfa" in the English interface
            let closed = self.closed.iter().enumerate().rev().take(30).map(|(i, loc)| TabEntry {
                label: crate::i18n::td(&loc.title()),
                detail: loc.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                closed: true,
                id: i,
            });
            open.chain(closed).collect()
        } else {
            Vec::new()
        };
        // (the terminal commands are offered only where a terminal can start)
        let terminal = self.active_tab().read(cx).location().path().is_some_and(crate::ctx_menu::can_open_terminal);
        let pal = cx.new(|cx| CommandPalette::new(mode, folders, tabs, terminal, window, cx));
        self._palette_sub = Some(cx.subscribe_in(&pal, window, |this, _, ev: &PaletteEvent, window, cx| {
            this.palette = None;
            this._palette_sub = None;
            this.focus_active(window, cx);
            match ev {
                PaletteEvent::Dismiss => {}
                PaletteEvent::Run(action) => window.dispatch_action(action.boxed_clone(), cx),
                PaletteEvent::Navigate(p) => {
                    if let Some(loc) = parse_location(&p.to_string_lossy()) {
                        this.navigate(loc, window, cx);
                    }
                }
                PaletteEvent::Tab { closed: false, id } => {
                    if *id < this.tabs.len() {
                        this.activate(*id, window, cx);
                    }
                }
                PaletteEvent::Tab { closed: true, id } => {
                    if *id < this.closed.len() {
                        let loc = this.closed.remove(*id);
                        this.open_tab(loc, window, cx);
                    }
                }
            }
            cx.notify();
        }));
        self.palette = Some(pal);
        cx.notify();
    }

    fn handle_parent_backspace(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = cx.global::<crate::settings::Settings>().backspace_to_parent;
        // Check the input before the delete action can change its value. Only the filter
        // and the focused file list may navigate; rename, address and search keep their keys.
        let recording = crate::keymap_editor::capturing(cx).is_some();
        let filter_empty_if_focused = (self.filter_bar && self.filter_input.read(cx).focus_handle(cx).is_focused(window))
            .then(|| self.filter_input.read(cx).value().is_empty());
        let empty_target = self.tabs.get(self.active).is_some_and(|tab| {
            let view = tab.view().read(cx);
            parent_backspace_target(view.location(), recording, filter_empty_if_focused,
                view.focus.is_focused(window), view.renaming.is_some(), view.filter.query.is_empty())
        });
        match self.parent_backspace.press(key, enabled, empty_target) {
            BackspaceDecision::Pass => {}
            BackspaceDecision::Consume => cx.stop_propagation(),
            BackspaceDecision::Navigate => {
                cx.stop_propagation();
                self.with_tab(cx, |v, cx| v.up(cx));
            }
        }
    }

    /// Settings → "tc_keys", Total Commander's keys: F5 copies and F6 moves the selection into the other pane of a split tab, F7
    /// makes a folder, Insert marks the item under the keyboard and steps on. Only while the file list itself has the keyboard (not
    /// a text box, a rename or a shortcut being recorded, nor the Open / Save dialog); otherwise the key goes on to its binding.
    /// In a tab that is not split, F5 and F6 ask for a folder to copy or move to (Windows' folder dialog), as Total Commander asks.
    fn handle_tc_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(k) = tc_key(key) else { return };
        if !cx.global::<crate::settings::Settings>().tc_keys || self.picker.is_some() || crate::keymap_editor::capturing(cx).is_some() {
            return;
        }
        let view = self.active_tab().clone();
        let (focused, renaming, dual, folder) = {
            let v = view.read(cx);
            // (a folder, or search results: not Home, the Recycle Bin or a shell place, whose items are no files to copy or move)
            // (F8 deletes in a phone's folder with one pane as well: nothing is copied there, so no other pane is needed)
            let folder = matches!(v.location(), Location::Path(_) | Location::Search { .. })
                || (is_device_folder(v.location()) && (v.dual || k == TcKey::Delete));
            (v.focus.is_focused(window), v.renaming.is_some(), v.dual, folder)
        };
        if !focused || renaming || !folder {
            return;
        }
        cx.stop_propagation();
        match k {
            TcKey::Copy | TcKey::Move if dual && cx.global::<crate::settings::Settings>().tc_confirm_ops => {
                let kind = if k == TcKey::Copy { rf_win::fileops::Transfer::Copy } else { rf_win::fileops::Transfer::Move };
                let (paths, renaming) = view.update(cx, |v, _| {
                    let paths = if v.location().cloud_address().is_some() { v.transfer_sources() } else { v.selection_paths() };
                    (paths, v.renaming.is_some())
                });
                let target = self.other_pane(&view).and_then(|o| match o.read(cx).location() {
                    loc if loc.cloud_address().is_some() => loc.cloud_address().map(|p| p.to_string_lossy().into_owned()),
                    Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) && !rf_win::ftp::is_remote(p) && rf_win::network::server_root(p).is_none() => Some(p.to_string_lossy().into_owned()),
                    _ => None,
                });
                match target {
                    Some(target) if !paths.is_empty() && !renaming => crate::tc_confirm::show_transfer(kind, paths, target, window, cx),
                    // (a phone's folder or a server in the other pane has no path for the box: copied or moved at once, as without
                    // the question, where F5 and F6 did nothing with the question on)
                    None if !renaming => view.update(cx, |v, cx| v.to_other_pane(kind, cx)),
                    _ => {}
                }
            }
            TcKey::Copy if dual => view.update(cx, |v, cx| v.to_other_pane(rf_win::fileops::Transfer::Copy, cx)),
            TcKey::Move if dual => view.update(cx, |v, cx| v.to_other_pane(rf_win::fileops::Transfer::Move, cx)),
            TcKey::Copy | TcKey::Move => {
                // (where "Move to a folder" is offered: a plain folder, not an archive's inside or an FTP server; told from the names
                // alone, nothing here waits on the disk)
                let (paths, dir) = {
                    let v = view.read(cx);
                    (v.selection_paths(), v.location().path().map(|p| p.to_path_buf()).filter(|_| matches!(v.location(), Location::Path(_))))
                };
                let Some(dir) = dir else { return };
                if paths.is_empty() || rf_win::ftp::is_ftp(&dir) || crate::archive_view::is_browsable_path_by_name(&dir) {
                    return;
                }
                // (one pane: Total Commander's F5 / F6 ask where to; Windows' folder dialog does)
                if k == TcKey::Copy {
                    crate::status_center::copy_pick(cx, paths);
                } else {
                    crate::status_center::move_pick(cx, paths);
                }
            }
            TcKey::NewFolder => view.update(cx, |v, cx| v.create_new(true, window, cx)),
            TcKey::Delete => view.update(cx, |v, cx| v.delete_selected(false, window, cx)),
            TcKey::Mark => view.update(cx, |v, cx| v.mark_and_step(cx)),
        }
    }

    /// Opens or closes Quick Jump (`Ctrl+G`): switch to open rustyfiles / Explorer folders,
    /// bookmarks, recent folders, or fuzzy-search every indexed drive.
    pub(crate) fn toggle_quick_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::quick_jump::{JumpMode, QuickJump, QuickJumpEvent};
        self.palette = None;
        self._palette_sub = None;
        if self.quick_jump.take().is_some() {
            self._quick_jump_sub = None;
            let to_name = std::mem::take(&mut self.quick_jump_return_to_name);
            if to_name && let Some(s) = self.picker() {
                s.name.update(cx, |st, cx| st.focus(window, cx));
            } else {
                self.focus_active(window, cx);
            }
            cx.notify();
            return;
        }
        if self.active_view().read(cx).renaming.is_some() {
            self.active_view().update(cx, |v, cx| v.cancel_rename(window, cx));
        }
        let (mode, return_to_name) = match self.picker() {
            Some(s) => {
                use rustyfiles_dialog::proto::Mode;
                let m = match s.req.mode {
                    Mode::Open => JumpMode::PickerOpen,
                    Mode::Save => JumpMode::PickerSave,
                    Mode::Folder => JumpMode::PickerFolder,
                };
                let focused = s.name.read(cx).focus_handle(cx).is_focused(window);
                (m, focused)
            }
            None => (JumpMode::Workspace, false),
        };
        self.quick_jump_return_to_name = return_to_name;
        let current_dir = self.active_tab().read(cx).current_dir();
        let mut open_rusty = open_folders_active_first(Some(cx.entity_id()), cx);
        if self.picker.is_none() {
            for t in &self.tabs {
                for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                    if let Some(p) = v.read(cx).location().path() {
                        if !open_rusty.iter().any(|o| o.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                            open_rusty.push(p.to_path_buf());
                        }
                    }
                }
            }
        }
        let bookmarks = crate::bookmarks::items(cx);
        let recent = crate::folder_history::snapshot();
        let (index_on, include_hidden) = {
            let st = cx.global::<crate::settings::Settings>();
            (st.name_index, st.show_hidden)
        };
        let qj = cx.new(|cx| QuickJump::new(mode, current_dir, open_rusty, bookmarks, recent, index_on, include_hidden, window, cx));
        self._quick_jump_sub = Some(cx.subscribe_in(&qj, window, |this, _, ev: &QuickJumpEvent, window, cx| {
            this.quick_jump = None;
            this._quick_jump_sub = None;
            let to_name = std::mem::take(&mut this.quick_jump_return_to_name);
            let is_save_picker = this.picker().is_some_and(|s| s.req.mode == rustyfiles_dialog::proto::Mode::Save);
            let restore_focus = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>, prefer_name: bool| {
                if prefer_name && let Some(s) = this.picker() {
                    s.name.update(cx, |st, cx| st.focus(window, cx));
                } else {
                    this.focus_active(window, cx);
                }
            };
            match ev {
                QuickJumpEvent::Dismiss => restore_focus(this, window, cx, to_name),
                QuickJumpEvent::NavigateFolder(dir) => {
                    this.navigate(Location::Path(dir.clone()), window, cx);
                    // In a Save dialog, keep the typed file name untouched and return focus to it so Enter saves right away.
                    restore_focus(this, window, cx, is_save_picker || to_name);
                }
                QuickJumpEvent::PickFile { path, reveal_only } => {
                    let tab = this.active_tab().clone();
                    if this.picker.is_some() && !*reveal_only {
                        crate::picker::pick_address_file(this, tab, path.clone(), window, cx);
                    } else if let Some(parent) = path.parent().map(Path::to_path_buf) {
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let same_dir = tab.read(cx).current_dir().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(parent.as_os_str()));
                        if same_dir {
                            if !name.is_empty() {
                                tab.update(cx, |v, cx| v.select_now(name, cx));
                            }
                        } else {
                            if !name.is_empty() {
                                tab.update(cx, |v, _| v.set_reselect(name));
                            }
                            this.navigate(Location::Path(parent), window, cx);
                        }
                        restore_focus(this, window, cx, false);
                    }
                }
                QuickJumpEvent::TypedPath(raw) => {
                    if let Some(loc) = parse_location(raw) {
                        match loc {
                            #[cfg(windows)]
                            loc if loc.cloud_address().is_some() => {
                                if this.picker.is_none() && crate::hyperdrive::enabled() {
                                    this.navigate(loc, window, cx);
                                }
                                this.focus_active(window, cx);
                            }
                            Location::Path(p) => {
                                let tab = this.active_tab().clone();
                                let probe = p.clone();
                                let work = cx.background_spawn(async move { probe.is_file() });
                                cx.spawn_in(window, async move |this, cx| {
                                    let is_file = work.await;
                                    let _ = this.update_in(cx, |ws, window, cx| {
                                        if is_file && ws.picker.is_some() {
                                            crate::picker::pick_address_file(ws, tab, p, window, cx);
                                        } else if is_file && let Some(parent) = p.parent().map(Path::to_path_buf) {
                                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                            if !name.is_empty() {
                                                tab.update(cx, |v, _| v.set_reselect(name));
                                            }
                                            ws.navigate(Location::Path(parent), window, cx);
                                            ws.focus_active(window, cx);
                                        } else {
                                            ws.navigate(Location::Path(p), window, cx);
                                            if is_save_picker {
                                                if let Some(s) = ws.picker() {
                                                    s.name.update(cx, |st, cx| st.focus(window, cx));
                                                }
                                            } else {
                                                ws.focus_active(window, cx);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }
                            other => {
                                this.navigate(other, window, cx);
                                restore_focus(this, window, cx, is_save_picker || to_name);
                            }
                        }
                    } else {
                        restore_focus(this, window, cx, to_name);
                    }
                }
            }
            cx.notify();
        }));
        self.quick_jump = Some(qj);
        cx.notify();
    }

    /// The "Filter by" strip: typing filters this folder by name; closing clears the filter.
    fn toggle_filter_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_bar = !self.filter_bar;
        self.filter_arrow_used = false;
        if self.filter_bar {
            self.filter_input.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.filter_input.update(cx, |s, cx| s.set_value("", window, cx));
            self.with_tab(cx, |v, cx| v.set_query(String::new(), cx));
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    fn render_filter_bar(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.filter_bar {
            return None;
        }
        // follow the folder: entering another folder clears its filter
        let q = self.active_tab().read(cx).filter.query.clone();
        if self.filter_input.read(cx).value().as_ref() != q.as_str() {
            self.filter_arrow_used = false;
            self.filter_input.update(cx, |s, cx| s.set_value(q, window, cx));
        }
        Some(
            h_flex()
                .px_4()
                .py_2()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(p.divider)
                .child(Icon::new(L::Folder).size(icon::MD).text_color(crate::theme::kind_color(crate::icons::Category::Folder, true)))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Şunlara göre filtrele")))
                .child(
                    div()
                        .w(px(200.))
                        // Only the opt-in typing mode takes vertical arrows from the filter input.
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                            let k = &ev.keystroke;
                            if cx.global::<crate::settings::Settings>().filter_arrow_navigation
                                && !k.modifiers.modified() && !k.modifiers.shift && matches!(k.key.as_str(), "up" | "down") {
                                cx.stop_propagation();
                                this.filter_arrow_used = this.active_tab().clone().update(cx, |v, cx| v.step_filter_selection(k.key == "down", cx));
                            }
                        }))
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" {
                                this.toggle_filter_bar(window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        // (right-to-left text: the selection is drawn where its letters are, as in the rename boxes, issue 2015)
                        .child(crate::text_menu::input(&self.filter_input).form(p.hover)
                            .h(rf_ui::tokens::input::TOOLBAR_HEIGHT).clear_button(t!("Temizle"))),
                )
                .into_any_element(),
        )
    }

    fn navigate(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(loc, Location::Settings) && let Some(ix) = self.settings_tab_elsewhere(cx) {
            self.activate(ix, window, cx);
            return;
        }
        // HyperDownload's page in its own window, when the setting says so (the page's own button does it for one time)
        if matches!(loc, Location::Downloads) && cx.global::<crate::settings::Settings>().hd_own_window {
            crate::downloads_view::open_window(cx);
            return;
        }
        // HyperDownload's page asked for in a tab while another tab shows it: that tab comes to the front (issue 1412)
        if matches!(loc, Location::Downloads)
            && let Some(ix) = self.tab_showing(&loc, cx)
            && ix != self.active
        {
            self.activate(ix, window, cx);
            return;
        }
        // Settings and the Recycle Bin in a tab of their own when the setting says so, unless the tab in front shows nothing to keep:
        // Home, or one of the two pages (issue 386: "prevent the user from losing their current position")
        if matches!(loc, Location::Settings | Location::RecycleBin)
            && cx.global::<crate::settings::Settings>().pages_in_new_tab
            && !matches!(self.active_tab().read(cx).location(), Location::Home | Location::Settings | Location::RecycleBin)
        {
            self.open_tab_beside(loc, None, true, window, cx);
            return;
        }
        // Settings always gets a single pane: asked for from a split tab, it opens in a tab of its own (issue 281).
        if matches!(loc, Location::Settings) && self.tabs[self.active].right.is_some() {
            self.open_tab_beside(loc, None, true, window, cx);
            return;
        }
        self.active_tab().clone().update(cx, |v, cx| v.navigate(loc, cx));
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_active(window, cx);
    }

    /// A click on a folder of the address bar: a folder above the one shown is gone up to as Up goes, keeping one's place in it
    /// (`FolderView::go_up_to`, issue 1003); any other is an ordinary visit.
    fn go_by_crumb(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        if rf_core::history::child_toward(self.active_tab().read(cx).location(), &loc).is_none() {
            self.navigate(loc, window, cx);
            return;
        }
        self.active_tab().clone().update(cx, |v, cx| v.go_up_to(loc, cx));
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_active(window, cx);
    }

    fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        self.shelf_open = !self.shelf_open;
        if self.shelf_open {
            self.shelf.update(cx, |s, cx| s.prune(cx));
        }
        cx.notify();
    }

    fn on_shelf_event(&mut self, ev: &crate::shelf_view::ShelfEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shelf_view::ShelfEvent;
        match ev {
            ShelfEvent::Transfer(kind, items) => {
                let dest = match self.active_tab().read(cx).location() {
                    Location::Path(p)
                        if !rf_core::hyperdrive::is_cloud(p) && !rf_win::ftp::is_remote(p) && rf_win::network::server_root(p).is_none() =>
                    {
                        Some(p.clone())
                    }
                    _ => None,
                };
                if let Some(dest) = dest {
                    crate::status_center::transfer(cx, *kind, items.clone(), dest);
                    if *kind == rf_win::fileops::Transfer::Move {
                        // moved items leave their old place; the shelf is done with them
                        self.shelf.update(cx, |s, cx| s.clear(cx));
                    }
                }
            }
            ShelfEvent::Reveal(p) => {
                if let Some(parent) = p.parent() {
                    self.navigate(Location::Path(parent.to_path_buf()), window, cx);
                }
            }
            ShelfEvent::Close => {
                self.shelf_open = false;
                cx.notify();
            }
        }
    }

    /// The corner button's menu, like Files' "Tab actions": new window, compact overlay,
    /// split / arrange / close panes — plus the sidebar toggle that used to live there.
    fn tab_actions_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let with = |f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let me = me.clone();
            move |w: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |ws, cx| f(ws, w, cx));
            }
        };
        let split = self.tabs[self.active].right.is_some();
        let vertical = cx.global::<crate::settings::Settings>().dual_pane_vertical;
        let mut items = vec![
            Item::action(t!("Yeni pencere"), MenuIcon::Lucide(L::AppWindow), |w, cx| w.dispatch_action(Box::new(NewWindow), cx)).hint("Ctrl+N"),
            if self.compact.is_some() {
                Item::action(t!("Kompakt görünümden çık"), MenuIcon::Lucide(L::Maximize2), with(|ws, w, cx| ws.toggle_compact(w, cx)))
            } else {
                Item::action(t!("Kompakt görünüme geç"), MenuIcon::Lucide(L::PictureInPicture2), with(|ws, w, cx| ws.toggle_compact(w, cx)))
            },
        ];
        if self.picker.is_none() {
            if split {
                items.push(Item::sub(
                    t!("Bölmeleri düzenle"),
                    MenuIcon::Lucide(L::LayoutPanelLeft),
                    vec![
                        Item::action(t!("Yan yana"), MenuIcon::Lucide(L::Columns2), with(|ws, w, cx| ws.arrange_panes(true, w, cx))).checked(vertical),
                        Item::action(t!("Üst üste"), MenuIcon::Lucide(L::Rows2), with(|ws, w, cx| ws.arrange_panes(false, w, cx))).checked(!vertical),
                    ],
                ));
                items.push(Item::action(t!("Etkin bölmeyi kapat"), MenuIcon::Lucide(L::X), with(|ws, w, cx| ws.close_active_pane(w, cx))));
            } else {
                items.push(Item::sub(
                    t!("Bölmeyi ayır"),
                    MenuIcon::Lucide(L::LayoutPanelLeft),
                    vec![
                        Item::action(t!("Yan yana"), MenuIcon::Lucide(L::Columns2), with(|ws, w, cx| ws.split_pane(true, w, cx))).hint("Ctrl+Shift+D"),
                        Item::action(t!("Üst üste"), MenuIcon::Lucide(L::Rows2), with(|ws, w, cx| ws.split_pane(false, w, cx))),
                    ],
                ));
            }
        }
        items.push(Item::Separator);
        items.push(
            Item::action(t!("Kenar çubuğu"), MenuIcon::Lucide(L::PanelLeft), |w, cx| w.dispatch_action(Box::new(ToggleSidebar), cx))
                .checked(self.sidebar_open)
                .hint("Ctrl+B"),
        );
        let tree_on = cx.global::<crate::settings::Settings>().sidebar_tree;
        items.push(Item::action(t!("Klasör ağacı"), MenuIcon::Lucide(L::FolderTree), |_, cx| crate::settings::update(cx, |s| s.sidebar_tree = !s.sidebar_tree)).checked(tree_on));
        // where the preview pane sits (Alt+P shows and hides it); a file dialog's window keeps it at the right, so it has no choice to offer
        if self.picker.is_none() {
            let preview_pos = cx.global::<crate::settings::Settings>().preview_position;
            for (pos, label, icon) in [(rf_core::previewpane::PreviewPos::Right, t!("Önizleme sağda"), L::PanelRight), (rf_core::previewpane::PreviewPos::Bottom, t!("Önizleme altta"), L::PanelBottom)] {
                items.push(Item::action(label, MenuIcon::Lucide(icon), move |_, cx| preview_dock::set_preview_position(cx, pos)).checked(preview_pos == pos));
            }
        }
        let pos = point(px(6.), theme::titlebar_h());
        crate::fluent_menu::show_context(
            Menu {
                quick: Vec::new(),
                items,
            },
            pos,
            window,
            cx,
        );
    }

    fn split_pane(&mut self, side_by_side: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        crate::settings::update(cx, |s| s.dual_pane_vertical = side_by_side);
        if self.tabs[self.active].right.is_none() {
            self.toggle_dual_pane(window, cx);
        }
    }

    fn arrange_panes(&mut self, side_by_side: bool, _: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.dual_pane_vertical = side_by_side);
        cx.notify();
    }

    /// Closes the focused pane of a split tab; the other one stays.
    fn close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = &mut self.tabs[self.active];
        let Some(right) = t.right.take() else { return };
        if !t.right_active {
            t.left = right;
        }
        t.right_active = false;
        t.left.update(cx, |v, _| v.leave_split());
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The preview pane shows documents in a window of the shell thread that this window owns. Destroying this window would wait
    /// for that thread to destroy it: the picker of an app's Open dialog hung on the screen with the PDF it previewed (issue 146).
    /// So the host is let go first, whenever this window is about to close.
    pub(crate) fn release_preview_host(window: &Window) {
        if let Some(owner) = Self::hwnd(window) {
            // (without waiting for the shell thread: it may be the one that is busy, see `detach_from`)
            rf_win::preview_host::detach_from(owner);
        }
    }

    /// Takes a closing window off the screen before anything slow runs (issue 3699): the native
    /// frame stays alive until the caller destroys it, so a synchronous save or the indexer's
    /// shutdown never leaves the window standing as if the click had not been taken.
    pub(crate) fn hide_window(window: &Window) {
        if let Some(h) = Self::hwnd(window) {
            rf_win::window::hide(h);
        }
    }

    fn hwnd(window: &Window) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        }
    }

    /// Files' "compact overlay": a small always-on-top window with just the file list (sidebar
    /// and preview hidden); leaving restores the previous size, position and z-order.
    fn toggle_compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hwnd) = Self::hwnd(window) else { return };
        // The window is moved and resized from a TASK, never from inside this update. These calls deliver the new size and place at
        // once, while the app is still borrowed, and GPUI then drops them ("handling resize ...: RefCell already borrowed" in the
        // log): the window changes, but the content, and with it every place a click is tested against, stays at the old size
        // until the next resize. That is one way a click on the close button could land on something else (issue 31: "after ...
        // toggling window states ... the first click forces it to exit fullscreen / resize down"). `look/window.rs` found the same
        // with its own window.
        if let Some(r) = self.compact.take() {
            let (rect, maximized, topmost) = (r.rect, r.maximized, r.topmost);
            cx.spawn(async move |_, _| {
                rf_win::window::set_min_size(hwnd, None);
                rf_win::window::place(hwnd, rect);
                if maximized {
                    rf_win::window::maximize(hwnd);
                }
                if !topmost {
                    let _ = rf_win::window::set_topmost(hwnd, false);
                }
            })
            .detach();
        } else {
            let Some((rect, maximized)) = rf_win::window::rect(hwnd) else { return };
            // restore to the normal (not maximized) rectangle later
            let normal = if maximized { None } else { Some(rect) };
            let topmost = rf_win::window::is_topmost(hwnd);
            let scale = window.scale_factor();
            let (w, h) = ((COMPACT_W * scale) as i32, (COMPACT_H * scale) as i32);
            // keep the top-right corner where it was: the overlay hugs the side it came from
            let (right, top) = (rect[2], rect[1].max(0));
            let restore = normal.unwrap_or_else(|| {
                let b = window.bounds();
                let o = |v: Pixels| (f32::from(v) * scale) as i32;
                [o(b.origin.x), o(b.origin.y), o(b.origin.x + b.size.width), o(b.origin.y + b.size.height)]
            });
            let small = [right - w, top, right, top + h];
            cx.spawn(async move |_, _| {
                rf_win::window::set_min_size(hwnd, Some((COMPACT_MIN.0, COMPACT_MIN.1)));
                rf_win::window::place(hwnd, small);
                let _ = rf_win::window::set_topmost(hwnd, true);
            })
            .detach();
            self.compact = Some(CompactRestore { rect: restore, maximized, topmost });
        }
        cx.notify();
    }

    fn toggle_always_on_top(&mut self, window: &mut Window) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = window.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                let hwnd = w.hwnd.get();
                let on = !rf_win::window::is_topmost(hwnd);
                if let Err(e) = rf_win::window::set_topmost(hwnd, on) {
                    log::warn!("always on top: {e}");
                }
            }
        }
    }

    fn with_tab(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut FolderView, &mut Context<FolderView>)) {
        self.active_tab().clone().update(cx, f);
    }

    fn finish_address_edit(&mut self) {
        self.editing_address = false;
        self.address_edit_loc = None;
        self.clear_suggestions();
    }

    fn nav_history(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut FolderView, &mut Context<FolderView>)) {
        let before = self.active_tab().read(cx).location().clone();
        self.with_tab(cx, f);
        if self.editing_address && *self.active_tab().read(cx).location() != before {
            self.finish_address_edit();
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    fn clear_suggestions(&mut self) {
        self.addr_suggest.clear();
        self.addr_sel = None;
        self._addr_task = None;
    }

    /// Folder completions for the address text, computed off the UI thread (network paths can
    /// be slow); stale answers are dropped with the task.
    fn update_suggestions(&mut self, text: String, cx: &mut Context<Self>) {
        // "@pro": the matching folder aliases
        if text.trim_start().starts_with(crate::aliases::PREFIX) && !text.contains(['\\', '/']) {
            self._addr_task = None;
            self.addr_suggest = crate::aliases::matches(&text).into_iter().map(|(_, p)| p).take(8).collect();
            self.addr_sel = None;
            cx.notify();
            return;
        }
        let expanded = expand_env(text.trim());
        if rf_core::hyperdrive::is_cloud(Path::new(&expanded)) || !rf_win::complete::completable(&expanded) {
            self.clear_suggestions();
            cx.notify();
            return;
        }
        let hidden = cx.global::<crate::settings::Settings>().show_hidden;
        let work = cx.background_spawn(async move { rf_win::complete::complete_dirs(&expanded, 8, hidden) });
        self._addr_task = Some(cx.spawn(async move |this, cx| {
            let list = work.await;
            let _ = this.update(cx, |ws, cx| {
                if ws.editing_address {
                    ws.addr_suggest = list;
                    ws.addr_sel = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Tab (arrives as the input's unhandled `IndentInline`): takes the highlighted (or first)
    /// completion into the text and lists its children.
    fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_address && self.addr_suggest.is_empty() {
            // no suggestion to take: Tab goes on to the next pane, as it does from the list (issue 38)
            self.cycle_focus(true, window, cx);
            return;
        }
        if !self.editing_address || self.addr_suggest.is_empty() {
            cx.propagate();
            return;
        }
        let pick = self.addr_sel.unwrap_or(0);
        if let Some(p) = self.addr_suggest.get(pick).cloned() {
            let text = format!("{}\\", p.to_string_lossy().trim_end_matches('\\'));
            self.address.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
            self.update_suggestions(text, cx);
        }
    }

    /// Up/Down move the highlight; Escape closes the list, and with no list open leaves the box: the path shows again and the
    /// keyboard goes back to the page (issue 440: on Home nothing let the box go).
    fn address_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_address {
            return;
        }
        if self.addr_suggest.is_empty() {
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                self.finish_address_edit();
                self.focus_active(window, cx);
                cx.notify();
            }
            return;
        }
        let n = self.addr_suggest.len();
        match ev.keystroke.key.as_str() {
            "down" | "up" => {
                self.addr_sel = Some(match (ev.keystroke.key.as_str(), self.addr_sel) {
                    ("down", s) => s.map_or(0, |i| (i + 1) % n),
                    (_, s) => s.map_or(n - 1, |i| (i + n - 1) % n),
                });
                // the highlighted folder goes into the box too, as in Explorer (issue 2196), so
                // typing "\" next goes on into it; set_value sends no Change, so the list stays
                if let Some(p) = self.addr_sel.and_then(|i| self.addr_suggest.get(i)) {
                    let text = p.to_string_lossy().into_owned();
                    self.address.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                cx.stop_propagation();
                cx.notify();
            }
            "escape" => {
                self.clear_suggestions();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Up/Down walk the previous-searches list under the empty search box (the clear row is its
    /// last row); Enter then takes the highlighted row. The list answered clicks only, so after
    /// opening search the arrows did nothing in it.
    fn search_history_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.search_mode || !self.search.read(cx).value().trim().is_empty() {
            return;
        }
        let down = match ev.keystroke.key.as_str() {
            "down" => true,
            "up" => false,
            _ => return,
        };
        // a modified arrow is the input's (or a shortcut's), not the list's
        if ev.keystroke.modifiers.modified() || ev.keystroke.modifiers.shift {
            return;
        }
        let history = cx.global::<crate::settings::Settings>().search_history.len();
        if history == 0 {
            return;
        }
        self.search_hist_sel = search_history_step(self.search_hist_sel, history + 1, down);
        cx.stop_propagation();
        cx.notify();
    }

    /// Searches the active tab's folder and its subfolders for `q`, and remembers the search.
    fn run_search(&mut self, q: String, window: &mut Window, cx: &mut Context<Self>) {
        // (a page that is no folder, Home: every indexed drive, the empty root; it searched nothing at all before, issue 377)
        // the globe button (or an everywhere-search being edited) widens the scope to every indexed drive, issue 736
        let root = if self.search_everywhere {
            PathBuf::new()
        } else {
            match self.active_tab().read(cx).location() {
                Location::Search { root, .. } => root.clone(),
                l => l.path().map(Path::to_path_buf).unwrap_or_default(),
            }
        };
        if q.is_empty() {
            return;
        }
        crate::settings::update(cx, |s| remember_search(&mut s.search_history, &q));
        self.active_tab().clone().update(cx, |v, cx| v.navigate(Location::Search { root, query: q }, cx));
        self.focus_active(window, cx);
    }

    /// Under the empty search box: the searches run before (a click, or the arrows and Enter, run one again).
    fn render_search_history(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_mode || !self.search.read(cx).value().trim().is_empty() {
            return None;
        }
        let history = cx.global::<crate::settings::Settings>().search_history.clone();
        if history.is_empty() {
            return None;
        }
        let clear_sel = self.search_hist_sel == Some(history.len());
        let mut list = rf_ui::tokens::raised(v_flex()).absolute().top(px(38.)).left_0().right_0().py_1().bg(p.card_bg).border_color(p.border);
        let row = |id: ElementId| h_flex().id(id).mx_1().px_2().h(px(28.)).gap_2().items_center().rounded(theme::RADIUS_SM).text_sm().hover(|s| s.bg(p.hover)).cursor_pointer();
        for (i, q) in history.into_iter().enumerate() {
            let query = q.clone();
            list = list.child(
                row(("search-hist", i).into())
                    .when(self.search_hist_sel == Some(i), |d| d.bg(p.selection))
                    .child(Icon::new(L::Clock).size(icon::SM).text_color(p.text_secondary))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(q))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.search.update(cx, |s, cx| s.set_value(query.clone(), window, cx));
                            this.run_search(query.clone(), window, cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        list = list.child(
            row("search-hist-clear".into())
                .when(clear_sel, |d| d.bg(p.selection))
                .text_color(p.text_secondary)
                .child(Icon::new(L::Trash).size(icon::SM))
                .child(t!("Önceki aramaları temizle"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.search_hist_sel = None;
                        crate::settings::update(cx, |s| s.search_history.clear());
                        cx.notify();
                    }),
                ),
        );
        Some(deferred(list).with_priority(2).into_any_element())
    }

    fn render_suggestions(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.editing_address || self.addr_suggest.is_empty() {
            return None;
        }
        let alias_mode = self.address.read(cx).value().trim_start().starts_with(crate::aliases::PREFIX);
        let mut list = v_flex()
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .py_1()
            .rounded(theme::RADIUS)
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .shadow_lg();
        for (i, path) in self.addr_suggest.iter().enumerate() {
            let sel = self.addr_sel == Some(i);
            let target = path.clone();
            list = list.child(
                h_flex()
                    .id(("addr-sug", i))
                    .mx_1()
                    .px_2()
                    .h(px(28.))
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .when(sel, |d| d.bg(p.selection))
                    .hover(|s| s.bg(p.hover))
                    .cursor_pointer()
                    .child(Icon::new(L::Folder).size(icon::SM).text_color(p.accent))
                    .children(alias_mode.then(|| crate::aliases::name_of(path)).flatten().map(|n| {
                        div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).child(format!("@{n}"))
                    }))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().when(alias_mode, |d| d.text_color(p.text_secondary)).child(path.to_string_lossy().into_owned()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.finish_address_edit();
                            this.navigate(Location::Path(target.clone()), window, cx);
                            this.focus_active(window, cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        Some(deferred(list).with_priority(2).into_any_element())
    }

    fn begin_address_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.active_tab().read(cx).location().clone();
        let text = match &loc {
            Location::Path(p) => p.to_string_lossy().into_owned(),
            Location::Search { root, .. } => root.to_string_lossy().into_owned(),
            _ => String::new(),
        };
        self.editing_address = true;
        self.address_edit_loc = Some(loc);
        self.address.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    // ---------- rendering ----------

    /// A menu, flyout or the Status Center is open: buttons under it show no tooltips (one
    /// would be painted over the popup).
    fn popups_open(&self, cx: &App) -> bool {
        crate::fluent_menu::is_open(cx) || crate::flyout::is_open(cx) || self.ops.read(cx).open
    }

    /// The strip of tabs across the title bar (issue 1790: not built while the tabs stand in the column at the left).
    fn render_top_tab_strip(
        &mut self,
        p: &Palette,
        tab_strip_w: f32,
        control_margin: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement) {
        let popups_open = self.popups_open(cx);
        let mut tabs = h_flex()
            .id("tabs")
            // (a screen reader reads the strip as a tab list, its tabs as tabs, the active one selected)
            .role(Role::TabList)
            .aria_label(t!("Sekmeler"))
            // content-sized, shrinks (and scrolls) only when there is not enough room
            .flex_shrink(1.)
            .min_w_0()
            .h_full()
            .items_end()
            .gap(px(control_margin))
            .pl(px(control_margin))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            // Keep TitleBar's WindowControlArea::Drag from making tabs HTCAPTION on Windows (which skips SetCapture and breaks tab drag-out).
            .occlude();
        if should_scroll_active_tab(self.tab_scrolled_to, self.active, self.tab_strip_w, tab_strip_w) {
            self.tab_scrolled_to = Some(self.active);
            self.tab_scroll.scroll_to_item(self.active);
        }
        self.tab_strip_w = tab_strip_w;
        // Equal-width tabs that share the strip (like Files / WinUI TabView "Equal"): wide
        // while there are few, shrinking as more open, scrolling only below the minimum.
        // (pinned tabs are narrow and take their own width off the strip first)
        let pinned_n = self.tabs.iter().filter(|t| t.pinned).count();
        // A pinned tab the user named shows that name beside its icon (issue 1724: the name was set and then never seen), as wide as
        // the name within a limit; an unnamed pinned tab stays the icon alone, as in browsers.
        let (name_px, name_style) = (rems(0.875).to_pixels(window.rem_size()), window.text_style());
        let pinned_ws: Vec<f32> = self
            .tabs
            .iter()
            .map(|t| match t.name.as_deref().filter(|_| t.pinned) {
                Some(n) => {
                    let w = window.text_system().layout_line(n, name_px, &[name_style.to_run(n.len())], None).width;
                    (f32::from(w) + TAB_PINNED_NAMED_CHROME_W).clamp(TAB_PINNED_W, TAB_PINNED_NAMED_MAX_W)
                }
                None => TAB_PINNED_W,
            })
            .collect();
        let pinned_total: f32 = self.tabs.iter().zip(&pinned_ws).filter(|(t, _)| t.pinned).map(|(_, w)| w + control_margin).sum();
        let tab_w = equal_tab_width((tab_strip_w - pinned_total).max(0.), self.tabs.len().saturating_sub(pinned_n), control_margin);
        // Settings > Appearance > "Tabs as wide as their names" (issue 119): each tab its measured name plus its icon and buttons, within
        // the same limits; the buttons are in that width, so they always show
        let fit_names = cx.global::<crate::settings::Settings>().tabs_fit_names;
        // Settings > Appearance > "Terminal button on tabs" (issue 119: off, nothing is in the way of a click on a narrow tab)
        let tab_terminal = cx.global::<crate::settings::Settings>().tab_terminal_button;
        // Settings > Appearance > "The folder's path on tabs" (issue 162: "show whatever number of characters it can on the tab")
        let tab_path = cx.global::<crate::settings::Settings>().tab_shows_path;
        // Settings > Appearance > "Dual pane: both panes' folders on the tab" (issue 915)
        let dual_tab_titles = cx.global::<crate::settings::Settings>().dual_pane_tab_titles;
        // Settings > Dual pane > "Other pane's folder when pointing at a dual-pane tab"
        let pane_card_on = cx.global::<crate::settings::Settings>().dual_pane_tab_card;
        let roomy = fit_names || tab_w >= 110.;
        let close_buttons = cx.global::<crate::settings::Settings>().tab_close_buttons;
        let mut tab_claimed = false;
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        // Windows' pictures on the tabs whenever the sidebar shows them, so a tab matches its folder there (issue 1211)
        let windows_icons = windows_theme || cx.global::<crate::settings::Settings>().sidebar_windows_icons;
        // (the tab bar has the keyboard in Tab's round: the tab its Left and Right came to wears a ring)
        let ringed = (cx.global::<crate::settings::Settings>().tab_focus_cycle && self.tabbar_focus.is_focused(window))
            .then(|| self.tabbar_cursor.min(self.tabs.len().saturating_sub(1)));
        // Maximized: the strip above the tabs is theirs (Settings > "Tabs reach the top of the screen"), so the pointer thrown to the top
        // edge lands on a tab, as in browsers. How high that strip is: the row's height less the tab and the 2 px under it.
        let reach_top = window.is_maximized() && cx.global::<crate::settings::Settings>().tabs_reach_top;
        let row_h = f32::from(theme::titlebar_h());
        // tabs of folders with the same name: each gets a folder above it that tells them apart (issue 243)
        let hints = tab_hints(&self.tabs.iter().map(|t| t.view().read(cx).location().path().map(Path::to_path_buf)).collect::<Vec<_>>());
        let mut rendered_tab_widths = Vec::with_capacity(self.tabs.len());
        for (i, tab) in self.tabs.iter().enumerate() {
            let (title, icon, location) = {
                let view = tab.view().read(cx);
                (view.title(cx), view.tab_icon(), view.location().clone())
            };
            let pinned = tab.pinned;
            // the user's own name replaces the folder's name (and the path and the other pane's folder) in the tab
            let custom = tab.name.clone();
            let named_pin = pinned && custom.is_some();
            let title = custom.clone().unwrap_or(title);
            let tab_dir = location.path().map(Path::to_path_buf);
            let pack_tab_icon = self.tab_pack_icon(tab_dir.as_deref(), cx);
            let shell_tab_icon = if pack_tab_icon.is_some() {
                pack_tab_icon
            } else if windows_icons && matches!(&location, Location::Path(_)) {
                tab_dir.as_ref().and_then(|path| {
                    self.images.update(cx, |images, cx| {
                        images.tab_icon(path.clone(), 16, cx)
                    })
                })
            } else {
                None
            };
            let windows_home_tab = windows_icons && matches!(&location, Location::Home);
            let term_dir = tab_terminal.then(|| tab_terminal_dir(&location)).flatten().filter(|_| !pinned);
            // A path on a tab is shortened from the front by hand (issue 3323): the text layout only cuts at the end, which hid
            // the folder the tab is in and left tabs under one parent reading the same.
            let outer_w = if pinned { pinned_ws[i] } else if fit_names { TAB_MAX_W } else { tab_w };
            let chrome_w = TAB_CHROME_W - if close_buttons && !pinned { 0. } else { TAB_CLOSE_W } - if roomy { 0. } else { 22. } + if term_dir.is_some() && roomy { TAB_TERMINAL_W } else { 0. };
            let path_w = (outer_w - chrome_w).max(0.);
            let path_px = rems(0.75).to_pixels(window.rem_size());
            let measure_path = |text: &str| f32::from(window.text_system().layout_line(text, path_px, &[name_style.to_run(text.len())], None).width);
            let path_title: Option<SharedString> = tab_dir.as_ref().filter(|_| tab_path && custom.is_none()).map(|d| tab_path_shown(&d.display().to_string(), path_w, &measure_path).into());
            // A dual-pane tab shows both panes' folders, left pane first ("ebooks | Children of Time"), instead of only the focused
            // pane's (issue 915). With "the folder's path on tabs" on, both panes' paths are shown, shortened from the front.
            let dual_parts: Option<(SharedString, SharedString, bool)> = tab.right.as_ref().filter(|_| dual_tab_titles && custom.is_none()).map(|right| {
                let pane_title = |v: &FolderView| -> SharedString {
                    if let Some(dir) = v.location().path().filter(|_| tab_path) {
                        return tab_path_shown(&dir.display().to_string(), ((path_w - 12.) / 2.).max(0.), &measure_path).into();
                    }
                    v.title(cx).into()
                };
                (pane_title(tab.left.read(cx)), pane_title(right.read(cx)), tab.right_active)
            });
            let hint: Option<SharedString> = hints.get(i).cloned().flatten().filter(|_| path_title.is_none() && dual_parts.is_none() && custom.is_none()).map(|h| format!("@{h}").into());
            // A dual-pane tab whose title names one pane only: the other pane's folder, for the card under the tab (see `tab_hovered`)
            let other_pane: Option<SharedString> = tab.right.as_ref().filter(|_| pane_card_on && dual_parts.is_none()).map(|right| {
                let other = if tab.right_active { &tab.left } else { right };
                other.read(cx).title(cx).into()
            });
            let card_key = tab.left.entity_id().as_u64();
            let pane_card = self.tab_pane_card.filter(|c| c.tab == card_key && other_pane.is_some());
            let shown: SharedString = match &dual_parts {
                Some((l, r, _)) => format!("{l} | {r}").into(),
                None => path_title.clone().unwrap_or_else(|| title.clone().into()),
            };
            let tab_w = if pinned {
                pinned_ws[i]
            } else if fit_names {
                let measured = match &hint {
                    Some(h) => format!("{shown}  {h}"),
                    None => shown.to_string(),
                };
                let name = window.text_system().layout_line(measured.as_str(), name_px, &[name_style.to_run(measured.len())], None).width;
                let close = if close_buttons { 0. } else { TAB_CLOSE_W };
                (f32::from(name) + TAB_CHROME_W - close + if term_dir.is_some() { TAB_TERMINAL_W } else { 0. }).clamp(TAB_MIN_W, TAB_MAX_W)
            } else {
                tab_w
            };
            rendered_tab_widths.push(tab_w);
            let active = i == self.active;
            let tab_h = if self.tab_lens { 32. } else { 28. };
            let drag = TabDrag {
                ix: i,
                title: shown.clone(),
                location: location.clone(),
                icon,
                windows_home: windows_home_tab,
                pinned,
                pill: size(px(tab_w), px(tab_h)),
            };
            let accent = p.accent;
            let drop_bg = p.selection;
            // Over glass the selected tab is a lens the engine draws behind the scene (the tab's rectangle made taller downwards by its
            // corner, cut flat by the strip) instead of the Fluent fill. A stable key per tab, so another selection slides the lens.
            let tab_lens = (active && self.tab_lens && !tab_claimed).then(|| crate::glass::key_of(&tab.left.entity_id().as_u64()));
            tab_claimed |= tab_lens.is_some();
            let lens_tab = tab_lens.is_some();
            let anim = self.tab_anim.as_ref().filter(|(v, _)| *v == tab.left).map(|(_, s)| *s);
            let el = h_flex()
                    .id(("tab", i))
                    .role(Role::Tab)
                    .aria_label(shown.clone())
                    .aria_selected(active)
                    .group("tab")
                    .flex_shrink_0()
                    // (the closed shape is 28 px and stands 2 px above the strip's bottom: its icon and title are then level with the
                    // tab actions button on its left, issue 168: "the tabs should have some more space to the top, so the icons ... align")
                    .h(px(tab_h))
                    .w(px(tab_w))
                    .pl_3()
                    .pr_1()
                    .gap_2()
                    .items_center()
                    .when(pinned && !named_pin, |d| d.px(px(0.)).justify_center())
                    .when(named_pin, |d| d.px_2())
                    // A closed shape that stands a little above the strip's bottom (issue 168: "since the base of the tab shape doesn't
                    // rest on anything, it looks strange"): nothing under the strip continues the tab, so a tab open at the bottom
                    // looked cut off. Over glass the selected tab is the engine's lens, whose shape is drawn standing on the strip.
                    .when(self.tab_lens, |d| d.rounded_t(theme::RADIUS))
                    .when(!self.tab_lens, |d| d.rounded(theme::RADIUS).mb(px(2.)))
                    .text_sm()
                    // while the tab moves (tabs open or close beside it, the window is resized) the scene paints the fill itself: the
                    // engine's lens would trail the tab (see glass::LensPhase)
                    .when(active && (tab_lens.is_none() || crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_TAB) != crate::glass::LensPhase::Rest), |d| d.bg(p.tab_active))
                    .when_some(tab_lens, |d, key| {
                        d.relative().child(crate::glass::lens_probe_shaped(
                            crate::glass::SLOT_TAB,
                            key,
                            crate::glass::LensShape::Tab { radius: f32::from(theme::RADIUS) },
                        ))
                    })
                    // the active tab names its colour too: an inherited one is the platform's default, white on Linux (the title
                    // of the active tab was not seen there)
                    .when(active, |d| d.text_color(p.text))
                    // the reach strip above the tab shares this group so hovering the top edge fills the tab too (issue 4216)
                    .when(!active, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)).group_hover("tab", |s| s.bg(p.hover)))
                    // the ring of Tab's round on the tab bar: laid over the tab, not a border of it, so nothing in it moves
                    .when(ringed == Some(i), |d| {
                        d.child(div().absolute().inset_0().rounded(theme::RADIUS).border_2().border_color(p.accent))
                    })
                    // a narrow tab gives its icon's room to its name (issue 279: at the narrowest a tab showed only its icon and "…";
                    // the path is in its tip)
                    .when(roomy, |d| {
                        d.child(match shell_tab_icon {
                            // an animated pack icon plays only with an element id (scoped to this tab's id)
                            Some(image) if image.frame_count() > 1 => img(image).size(icon::SM).flex_shrink_0().id("anim-icon").into_any_element(),
                            Some(image) => img(image).size(icon::SM).flex_shrink_0().into_any_element(),
                            None if windows_home_tab => crate::icons::windows_home_icon(icon::SM),
                            None => Icon::new(icon).size(icon::SM).text_color(if active { p.accent } else { p.text_secondary }).into_any_element(),
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(pinned && !named_pin, |d| d.hidden())
                            .when(path_title.is_some(), |d| d.text_xs())
                            .map(|d| match hint.clone() {
                                // the name first, the telling folder after it in a lighter colour; the name gives way last
                                Some(h) => d.child(
                                    h_flex()
                                        .min_w_0()
                                        .gap_1()
                                        .child(div().min_w_0().flex_shrink_0().max_w(relative(0.7)).overflow_hidden().text_ellipsis().child(shown.clone()))
                                        .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(p.text_tertiary).child(h)),
                                ),
                                // both panes' folders, left pane first (issue 915): the focused pane's part keeps the tab's own colour,
                                // the other one is lighter, so the title still tells which pane is active
                                None => match dual_parts.clone() {
                                    Some((l, r, right_active)) => d.child(
                                        h_flex()
                                            .min_w_0()
                                            .flex_1()
                                            .gap_1()
                                            .child(div().min_w_0().flex_1().overflow_hidden().text_ellipsis().when(right_active, |d| d.text_color(p.text_tertiary)).child(l))
                                            .child(div().flex_shrink_0().text_color(p.text_tertiary).child("|"))
                                            .child(div().min_w_0().flex_1().overflow_hidden().text_ellipsis().when(!right_active, |d| d.text_color(p.text_tertiary)).child(r)),
                                    ),
                                    None => d.child(shown.clone()),
                                },
                            }),
                    )
                    // the folder's whole path on hover (issue 162: "I am unable to see a way to see the full path on tabs")
                    // (a pinned tab shows no name, so its tooltip is the name, and the folder when the name is not the folder's)
                    // (the card under a dual-pane tab takes the place of the tooltip, which would stand over it)
                    .when(!popups_open && other_pane.is_none() && (pinned || tab_dir.is_some()), |d| {
                        d.tooltip(move |_, cx| rf_ui::tooltip::text(tab_tip(location.path(), pinned, custom.as_deref(), &shown), cx))
                    })
                    .when(other_pane.is_some(), |d| d.on_hover(cx.listener(move |this, on: &bool, _, cx| this.tab_hovered(card_key, *on, cx))))
                    .when_some(pane_card.zip(other_pane.clone()), |d, (card, name)| d.child(tab_pane_card(card, name, tab_w, tab_h, &p)))
                    .when_some(term_dir, |d, dir| {
                        d.child(
                            div()
                                .id(("tab-term", i))
                                .size(px(22.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme::RADIUS_SM)
                                .text_color(if active { p.text_secondary } else { p.text_tertiary })
                                .when(!active, |d| d.invisible())
                                .when(!roomy, |d| d.hidden())
                                .group_hover("tab", |s| s.visible())
                                .hover(|s| s.bg(p.pressed).text_color(p.text))
                                .when(!popups_open, |d| {
                                    d.tooltip(|_, cx| {
                                        rf_ui::tooltip::label(t!("Terminalde aç"), cx)
                                    })
                                })
                                .child(Icon::new(L::SquareTerminal).size(icon::XS))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_this, ev: &ClickEvent, _, cx| {
                                    let dir = dir.clone();
                                    // (inalterm when it is the terminal chosen, as the menu's row; a Discord report, 2026-12-19;
                                    // Ctrl+Shift+click as administrator, issue 4619)
                                    crate::ctx_menu::open_terminal_on_click(dir, &ev.modifiers());
                                })),
                        )
                    })
                    .when(close_buttons && !pinned, |d| d.child(
                        div()
                            .id(("tab-close", i))
                            .size(px(22.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(theme::RADIUS_SM)
                            // like Files: every tab shows its close button while there is room
                            .when(!roomy && !active, |d| d.invisible())
                            .group_hover("tab", |s| s.visible())
                            .hover(|s| s.bg(p.pressed))
                            .child(Icon::new(L::X).size(icon::XS))
                            // the press stays with the x: the tab's own press would bring the tab forward first, so closing a tab in the
                            // back showed it for a moment (#145)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(i, window, cx);
                            })),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            // Keep the title bar from turning a tab drag into a window move.
                            cx.stop_propagation();
                            this.tab_pressed(i, ev.click_count, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.close_tab(i, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.tab_menu(i, window, cx)),
                    )
                    // files dragged over a tab and held there switch to it (Explorer / Files)
                    .on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        let over = ev.bounds.contains(&ev.event.position);
                        this.drag_over_tab(i, over, window, cx);
                    }))
                    .on_drag(drag, |d: &TabDrag, cursor_offset, window, cx| {
                        TAB_DRAGGED.store(d.ix as isize, std::sync::atomic::Ordering::Relaxed);
                        let dark = Palette::for_window(window).dark;
                        let owner_hwnd = crate::look::window::hwnd_of(window);
                        let owner_handle = window.window_handle();
                        let display_id = window.display(cx).map(|disp| disp.id());
                        show_tab_drag_popup(d.clone(), cursor_offset, owner_hwnd, owner_handle, display_id, dark, cx);
                        cx.new(|_| d.clone())
                    })
                    // The drop marker of a tab that carries the glass lens must not change its box: the lens is measured from the box, and a
                    // 2 px left border made the pill jump and narrow while a dragged tab hovered the selected one. It gets a tint instead.
                    .drag_over::<TabDrag>(move |s, _, _, _| if lens_tab { s.bg(accent.opacity(0.22)) } else { s.border_l_2().border_color(accent) })
                    .on_drop(cx.listener(move |this, d: &TabDrag, window, cx| {
                        hide_tab_drag_popup(cx);
                        this.move_tab(d.ix, i, window, cx)
                    }))
                    .when_some(tab_dir, |d, dir| {
                        d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                            .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                            .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
                    });
            let item: AnyElement = match anim {
                // grows from a compact width to its full size, contents fading in
                Some(serial) => el
                    .overflow_hidden()
                    .with_animation(
                        ("tab-open", serial),
                        Animation::new(std::time::Duration::from_millis(TAB_ANIM_MS)).with_easing(ease_out_quint()),
                        move |el, d| el.w(px(28. + (tab_w - 28.) * d)).h(px(28. + (tab_h - 28.) * d)).opacity(0.25 + 0.75 * d),
                    )
                    .into_any_element(),
                None => el.into_any_element(),
            };
            // (the strip above the tab: a press there is a press on the tab; the tab's own presses never reach it, it stops them or
            // they are below the strip's line)
            let strip_bottom = px((row_h - if self.tab_lens { tab_h } else { tab_h + 2. }).max(0.));
            tabs = if reach_top && strip_bottom > px(0.) {
                tabs.child(
                    v_flex()
                        .id(("tab-reach", i))
                        .group("tab")
                        .flex_shrink_0()
                        .h_full()
                        .justify_end()
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                if ev.position.y < strip_bottom {
                                    cx.stop_propagation();
                                    this.tab_pressed(i, ev.click_count, window, cx)
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                if ev.position.y < strip_bottom {
                                    this.close_tab(i, window, cx)
                                }
                            }),
                        )
                        .child(item),
                )
            } else {
                tabs.child(item)
            };
        }
        self.tab_widths = rendered_tab_widths;
        self.tab_lens_claimed = tab_claimed;
        // over glass the "+" sits in a round lens (a constant key: it never slides)
        let plus_lens = self.tab_lens;
        self.plus_lens_claimed = plus_lens;
        // outside the scrolling strip: always reachable
        let fluent_plus = || {
            div()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .child("+")
                .into_any_element()
        };
        let new_tab_icon = if windows_theme {
            #[cfg(target_os = "windows")]
            {
                crate::icons::windows_theme_icon_glyph(L::Plus)
                    .map(|glyph| crate::icons::windows_theme_glyph(glyph, icon::SM))
                    .unwrap_or_else(fluent_plus)
            }
            #[cfg(not(target_os = "windows"))]
            {
                fluent_plus()
            }
        } else {
            Icon::new(L::Plus).size(icon::SM).into_any_element()
        };
        let new_tab = div()
            .id("new-tab")
            .role(Role::Button)
            .aria_label(t!("Yeni sekme"))
            .flex_shrink_0()
            .ml(px(control_margin))
            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yeni sekme  (Ctrl+T) · sağ tık: tüm sekmeler"), cx))
            .size(px(TITLEBAR_NEW_TAB_SIZE))
            // (level with the tabs and the tab actions button in both looks: issue 168)
            .mb(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .when(!plus_lens, |d| d.rounded(theme::RADIUS_SM))
            .when(plus_lens, |d| {
                d.relative().rounded_full().child(crate::glass::lens_probe_shaped(
                    crate::glass::SLOT_NEW_TAB,
                    crate::glass::key_of("new-tab"),
                    crate::glass::LensShape::Circle,
                ))
            })
            .when(
                plus_lens && crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_NEW_TAB) != crate::glass::LensPhase::Rest,
                |d| d.bg(p.tab_active),
            )
            .text_color(p.text_secondary)
            .hover(|s| s.bg(p.hover))
            .child(new_tab_icon)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_new_tab(window, cx)))
            // a right click lists every tab, to find one among many (discussion 1101): the tab search of Ctrl+Shift+A
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| this.toggle_palette(crate::command_palette::PaletteMode::Tabs, window, cx)),
            );
        // after the new tab has grown, the next "+" slides out from behind it
        let new_tab: AnyElement = match self.tab_anim.as_ref().map(|(_, s)| *s) {
            Some(serial) => {
                let total = (TAB_ANIM_MS + PLUS_ANIM_MS) as f32;
                let start = TAB_ANIM_MS as f32 / total;
                new_tab
                    .relative()
                    .with_animation(
                        ("plus-in", serial),
                        Animation::new(std::time::Duration::from_millis(TAB_ANIM_MS + PLUS_ANIM_MS)),
                        move |el, d| {
                            let t = ((d - start) / (1. - start)).clamp(0., 1.);
                            let e = ease_out_quint()(t);
                            el.left(px(-26. * (1. - e))).opacity(e)
                        },
                    )
                    .into_any_element()
            }
            None => new_tab.into_any_element(),
        };
        (tabs.into_any_element(), new_tab)
    }

    fn render_titlebar(&mut self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let popups_open = self.popups_open(cx);
        let vertical_tabs = cx.global::<crate::settings::Settings>().vertical_tabs && self.compact.is_none();
        let vtab_w = if vertical_tabs {
            let s = cx.global::<crate::settings::Settings>();
            vertical_tabs_layout(s.vertical_tabs_width, s.vertical_tabs_collapsed, self.viewport_w).0
        } else {
            0.
        };
        let session_label_name = self
            .session_name
            .clone()
            .filter(|name| cx.global::<crate::settings::Settings>().saved_sessions.iter().any(|session| &session.name == name));
        let control_margin = f32::from(rems(0.25).to_pixels(window.rem_size()));
        let label_padding = rems(0.5).to_pixels(window.rem_size());
        let label_gap = rems(0.375).to_pixels(window.rem_size());
        let session_label_max_w = titlebar_session_label_max_width(self.viewport_w, vtab_w, vertical_tabs, control_margin);
        let session_label_width = session_label_name.as_ref().map(|name| {
            let font_size = rems(0.75).to_pixels(window.rem_size());
            let run = window.text_style().to_run(name.len());
            let width = session_text_width(&mut self.session_label_cache, name, &run.font, font_size, || {
                f32::from(window.text_system().layout_line(name, font_size, std::slice::from_ref(&run), None).width)
            });
            session_label_natural_width(width, f32::from(label_padding), f32::from(label_gap)).min(session_label_max_w)
        });
        let session_label = (session_label_max_w > 0.).then(|| {
            session_label_name.map(|name| {
                h_flex()
                    .id("session-name")
                    .flex_shrink_0()
                    .max_w(px(session_label_max_w))
                    .overflow_hidden()
                    .h(px(26.))
                    .mb(px(3.))
                    .ml(px(control_margin))
                    .px(label_padding)
                    .gap(label_gap)
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .border_1()
                    .border_color(p.border)
                    .text_xs()
                    .text_color(p.text_secondary)
                    .when(!popups_open, |d| d.tooltip(|_, cx| rf_ui::tooltip::label(t!("Kayıtlı oturum"), cx)))
                    .child(Icon::new(L::Layers).size(px(SESSION_ICON_SIZE)).text_color(p.accent))
                    .child(div().min_w_0().truncate().child(name))
            })
        }).flatten();
        let (tabs, new_tab): (Option<AnyElement>, Option<AnyElement>) = if vertical_tabs {
            (None, None)
        } else {
            let tab_strip_w = titlebar_tabs_width(self.viewport_w, session_label_width, control_margin);
            let (tabs, plus) = self.render_top_tab_strip(p, tab_strip_w, control_margin, window, cx);
            (Some(tabs), Some(plus))
        };

        p.title_bar(
            theme::titlebar_h(),
            h_flex()
                    .h_full()
                    .w(px(titlebar_content_width(self.viewport_w, vtab_w)))
                    .min_w_0()
                    .overflow_hidden()
                    .items_end()
                    .child(
                        // sidebar toggle in the corner (Files has the pane button here, no app name)
                        // centered over the Back button below (title bar pads 12 px, the nav row 8 px)
                        h_flex().flex_shrink_0().w(px(TITLEBAR_LEAD)).h_full().items_end().child(
                            div()
                                .id("tab-actions")
                                .role(Role::Button)
                                .aria_label(t!("Sekme eylemleri"))
                                .ml(px(-2.))
                                .mb(px(2.))
                                .size(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme::RADIUS_SM)
                                .text_color(p.text_secondary)
                                .hover(|s| s.bg(p.hover))
                                .when(!popups_open, |d| d.tooltip(|_, cx| rf_ui::tooltip::label(t!("Sekme eylemleri"), cx)))
                                .child(Icon::new(if self.compact.is_some() { L::PictureInPicture2 } else { L::PanelLeft }).size(icon::MD))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, window, cx| this.tab_actions_menu(window, cx))),
                        ),
                    )
                    .children(session_label)
                    .children(tabs)
                    .children(new_tab),
        )
    }

    /// How wide the column of tabs stood in this window's last frame (issue 1790), or `None` when its tabs are on the strip at the
    /// top: a tab dragged from another window snaps in where this window's tabs are (`show_tab_drag_popup`).
    fn tab_column_w(&self, cx: &App) -> Option<f32> {
        self.tabs_vertical.then(|| {
            let s = cx.global::<crate::settings::Settings>();
            vertical_tabs_layout(s.vertical_tabs_width, s.vertical_tabs_collapsed, self.viewport_w).0
        })
    }

    /// The tabs in a column down the left of the window (issue 1790, "vertical tabs"), as browsers' vertical tabs: a header with
    /// the tab search and the collapse button, the "+" that opens a tab, then the tabs, each a row of the column's width. Its
    /// edge is dragged to widen it; collapsed, it is a narrow strip of icons.
    fn render_vertical_tabs(&mut self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let popups_open = self.popups_open(cx);
        let (setting_w, setting_collapsed) = {
            let s = cx.global::<crate::settings::Settings>();
            (s.vertical_tabs_width, s.vertical_tabs_collapsed)
        };
        let (width, collapsed, room_for_full) = vertical_tabs_layout(setting_w, setting_collapsed, self.viewport_w);
        self.tab_lens = false;
        if self.tab_scrolled_to != Some(self.active) {
            // only when the active tab changes, so manual scrolling is not fought every frame
            self.tab_scrolled_to = Some(self.active);
            self.tab_scroll.scroll_to_item(self.active);
        }
        let hints = tab_hints(&self.tabs.iter().map(|t| t.view().read(cx).location().path().map(Path::to_path_buf)).collect::<Vec<_>>());
        // pinned tabs stand first, and a line keeps them apart from the others, as on the strip at the top
        let pinned_n = self.tabs.iter().filter(|t| t.pinned).count();
        let mut list = v_flex()
            .id("vtab-list")
            .flex_1()
            .min_h_0()
            .px_1()
            .pb_1()
            .gap_1()
            .overflow_y_scroll()
            .track_scroll(&self.tab_scroll);
        for i in 0..self.tabs.len() {
            if i == pinned_n && pinned_n > 0 && pinned_n < self.tabs.len() {
                list = list.child(div().flex_shrink_0().h(px(1.)).mx_1().my_1().bg(p.divider));
            }
            list = list.child(self.vertical_tab(i, width - 8., collapsed, hints.get(i).cloned().flatten(), popups_open, p, window, cx));
        }
        let icon_button = |id: &'static str, icon: L, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex_shrink_0()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .text_color(p.text_secondary)
                .hover(|s| s.bg(p.hover))
                .when(!popups_open, |d| d.tooltip(move |_, cx| rf_ui::tooltip::label(label, cx)))
                .child(Icon::new(icon).size(icon::SM))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let search = icon_button("vtab-search", L::Search, t!("Sekmelerde ara"))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(crate::command_palette::PaletteMode::Tabs, window, cx)));
        let collapse = room_for_full.then(|| {
            icon_button(
                "vtab-collapse",
                if collapsed { L::PanelLeftOpen } else { L::PanelLeftClose },
                if collapsed { t!("Sekme sütununu aç") } else { t!("Sekme sütununu daralt") },
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                crate::settings::update(cx, |s| s.vertical_tabs_collapsed = !setting_collapsed);
            }))
        });
        let header = h_flex()
            .flex_shrink_0()
            .h(theme::titlebar_h())
            .px_1()
            .gap_1()
            .items_center()
            .when(!room_for_full, |d| d.justify_center())
            .child(search)
            .when(room_for_full, |d| d.child(div().flex_1()))
            .children(collapse);
        let new_tab = h_flex()
            .id("vtab-new")
            .role(Role::Button)
            .aria_label(t!("Yeni sekme"))
            .flex_shrink_0()
            .h(px(VTAB_ROW_H))
            .w(px(width - 8.))
            .mx_1()
            .mb_1()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_color(p.text_secondary)
            .hover(|s| s.bg(p.hover))
            .when(!popups_open, |d| {
                d.tooltip(|_, cx| rf_ui::tooltip::label(t!("Yeni sekme  (Ctrl+T) · sağ tık: tüm sekmeler"), cx))
            })
            .when(collapsed, |d| d.justify_center())
            .when(!collapsed, |d| d.px_2().gap_2())
            .child(Icon::new(L::Plus).size(icon::SM))
            .when(!collapsed, |d| d.child(t!("Yeni sekme")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_new_tab(window, cx)))
            // a right click lists every tab, to find one among many (discussion 1101), as the strip's "+" does
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| this.toggle_palette(crate::command_palette::PaletteMode::Tabs, window, cx)),
            );
        v_flex()
            .id("vtab-rail")
            .role(Role::TabList)
            .aria_label(t!("Sekmeler"))
            .flex_shrink_0()
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .bg(p.titlebar_bg)
            .border_r_1()
            .border_color(p.divider)
            .child(header)
            .child(new_tab)
            .child(list)
            .when(self.viewport_w >= VTAB_MIN_W + rf_core::previewpane::LIST_MIN_W, |d| {
                d.child(resize_handle("vtab-resize", ResizeVtabs, false))
            })
            .into_any_element()
    }

    /// One row of the vertical strip: the tab the strip at the top draws (its name, path, hint, buttons, menus and drops), laid
    /// out in the column's width; collapsed, only its icon stands (its name is still in the tooltip).
    #[allow(clippy::too_many_arguments)]
    fn vertical_tab(&mut self, i: usize, width: f32, collapsed: bool, hint: Option<String>, popups_open: bool, p: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(i).cloned() else { return div().into_any_element() };
        let (title, icon, location) = {
            let view = tab.view().read(cx);
            (view.title(cx), view.tab_icon(), view.location().clone())
        };
        let pinned = tab.pinned;
        let custom = tab.name.clone();
        let title = custom.clone().unwrap_or(title);
        let tab_dir = location.path().map(Path::to_path_buf);
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let pack_tab_icon = self.tab_pack_icon(tab_dir.as_deref(), cx);
        let shell_tab_icon = if pack_tab_icon.is_some() {
            pack_tab_icon
        } else if windows_theme && matches!(&location, Location::Path(_)) {
            tab_dir.as_ref().and_then(|path| {
                self.images.update(cx, |images, cx| images.tab_icon(path.clone(), 16, cx))
            })
        } else {
            None
        };
        let windows_home_tab = windows_theme && matches!(&location, Location::Home);
        let tab_terminal = cx.global::<crate::settings::Settings>().tab_terminal_button;
        let tab_path = cx.global::<crate::settings::Settings>().tab_shows_path;
        let dual_tab_titles = cx.global::<crate::settings::Settings>().dual_pane_tab_titles;
        let close_buttons = cx.global::<crate::settings::Settings>().tab_close_buttons;
        let term_dir = tab_terminal.then(|| tab_terminal_dir(&location)).flatten().filter(|_| !pinned);
        // The same front shortening as the strip at the top (issue 3323), in the room this row leaves for its title.
        let chrome_w = 8. + 14. + 8. + 8. + 8. + if term_dir.is_some() { TAB_TERMINAL_W } else { 0. } + if close_buttons && !pinned { TAB_CLOSE_W } else { 0. };
        let path_w = (width - chrome_w).max(0.);
        let path_px = rems(0.75).to_pixels(window.rem_size());
        let path_style = window.text_style();
        let measure_path = |text: &str| f32::from(window.text_system().layout_line(text, path_px, &[path_style.to_run(text.len())], None).width);
        let path_title: Option<SharedString> = tab_dir.as_ref().filter(|_| tab_path && custom.is_none()).map(|d| tab_path_shown(&d.display().to_string(), path_w, &measure_path).into());
        let dual_parts: Option<(SharedString, SharedString, bool)> = tab.right.as_ref().filter(|_| dual_tab_titles && custom.is_none()).map(|right| {
            let pane_title = |v: &FolderView| -> SharedString {
                if let Some(dir) = v.location().path().filter(|_| tab_path) {
                    return tab_path_shown(&dir.display().to_string(), ((path_w - 12.) / 2.).max(0.), &measure_path).into();
                }
                v.title(cx).into()
            };
            (pane_title(tab.left.read(cx)), pane_title(right.read(cx)), tab.right_active)
        });
        let hint: Option<SharedString> = hint.filter(|_| path_title.is_none() && dual_parts.is_none() && custom.is_none()).map(|h| format!("@{h}").into());
        let shown: SharedString = match &dual_parts {
            Some((l, r, _)) => format!("{l} | {r}").into(),
            None => path_title.clone().unwrap_or_else(|| title.clone().into()),
        };
        let active = i == self.active;
        let drag = TabDrag {
            ix: i,
            title: shown.clone(),
            location: location.clone(),
            icon,
            windows_home: windows_home_tab,
            // The drag pill draws a "pinned" tab as its icon alone, centred. In the column that is what a collapsed row shows, while a
            // pinned row of the open column shows its name too, so the pill follows the row's look rather than the pin.
            pinned: collapsed,
            pill: size(px(width), px(VTAB_ROW_H)),
        };
        let accent = p.accent;
        let drop_bg = p.selection;
        h_flex()
            .id(("vtab", i))
            .role(Role::Tab)
            .aria_label(shown.clone())
            .aria_selected(active)
            .group("vtab")
            .flex_shrink_0()
            .h(px(VTAB_ROW_H))
            .w(px(width))
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .when(collapsed, |d| d.justify_center())
            .when(!collapsed, |d| d.px_2().gap_2())
            .when(active, |d| d.bg(p.tab_active))
            .when(!active, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
            .child(match shell_tab_icon {
                // an animated pack icon plays only with an element id (scoped to this tab's id)
                Some(image) if image.frame_count() > 1 => img(image).size(icon::SM).flex_shrink_0().id("anim-icon").into_any_element(),
                Some(image) => img(image).size(icon::SM).flex_shrink_0().into_any_element(),
                None if windows_home_tab => crate::icons::windows_home_icon(icon::SM),
                None => Icon::new(icon).size(icon::SM).text_color(if active { p.accent } else { p.text_secondary }).into_any_element(),
            })
            .when(!collapsed, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .when(path_title.is_some(), |d| d.text_xs())
                        .map(|d| match hint.clone() {
                            // the name first, the telling folder after it in a lighter colour; the name gives way last
                            Some(h) => d.child(
                                h_flex()
                                    .min_w_0()
                                    .gap_1()
                                    .child(div().min_w_0().flex_shrink_0().max_w(relative(0.7)).overflow_hidden().text_ellipsis().child(shown.clone()))
                                    .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(p.text_tertiary).child(h)),
                            ),
                            None => match dual_parts.clone() {
                                Some((l, r, right_active)) => d.child(
                                    h_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .gap_1()
                                        .child(div().min_w_0().flex_1().overflow_hidden().text_ellipsis().when(right_active, |d| d.text_color(p.text_tertiary)).child(l))
                                        .child(div().flex_shrink_0().text_color(p.text_tertiary).child("|"))
                                        .child(div().min_w_0().flex_1().overflow_hidden().text_ellipsis().when(!right_active, |d| d.text_color(p.text_tertiary)).child(r)),
                                ),
                                None => d.child(shown.clone()),
                            },
                        }),
                )
            })
            // the folder's whole path on hover (issue 162), as on the strip at the top
            .when(!popups_open && (pinned || tab_dir.is_some()), |d| {
                d.tooltip(move |_, cx| rf_ui::tooltip::text(tab_tip(location.path(), pinned, custom.as_deref(), &shown), cx))
            })
            .when_some(term_dir.filter(|_| !collapsed), |d, dir| {
                d.child(
                    div()
                        .id(("vtab-term", i))
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .text_color(if active { p.text_secondary } else { p.text_tertiary })
                        .when(!active, |d| d.invisible())
                        .group_hover("vtab", |s| s.visible())
                        .hover(|s| s.bg(p.pressed).text_color(p.text))
                        .when(!popups_open, |d| {
                            d.tooltip(|_, cx| rf_ui::tooltip::label(t!("Terminalde aç"), cx))
                        })
                        .child(Icon::new(L::SquareTerminal).size(icon::XS))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |_this, ev: &ClickEvent, _, cx| {
                            let dir = dir.clone();
                            // (inalterm when it is the terminal chosen, as the menu's row; a Discord report, 2026-12-19;
                            // Ctrl+Shift+click as administrator, issue 4619)
                            crate::ctx_menu::open_terminal_on_click(dir, &ev.modifiers());
                        })),
                )
            })
            .when(close_buttons && !pinned && !collapsed, |d| {
                d.child(
                    div()
                        .id(("vtab-close", i))
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .when(!active, |d| d.invisible())
                        .group_hover("vtab", |s| s.visible())
                        .hover(|s| s.bg(p.pressed))
                        .child(Icon::new(L::X).size(icon::XS))
                        // the press stays with the x: the tab's own press would bring the tab forward first (#145)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(i, window, cx);
                        })),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.tab_pressed(i, ev.click_count, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| this.close_tab(i, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| this.tab_menu(i, window, cx)),
            )
            // files dragged over a tab and held there switch to it (Explorer / Files)
            .on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                let over = ev.bounds.contains(&ev.event.position);
                this.drag_over_tab(i, over, window, cx);
            }))
            // The dragged tab is drawn only by the floating popup (`TabDrag`'s own view is empty), so a column tab opens it as the strip's
            // tabs do: without it nothing at all followed the pointer while a tab of the column was dragged.
            .on_drag(drag, |d: &TabDrag, cursor_offset, window, cx| {
                TAB_DRAGGED.store(d.ix as isize, std::sync::atomic::Ordering::Relaxed);
                let dark = Palette::for_window(window).dark;
                let owner_hwnd = crate::look::window::hwnd_of(window);
                let owner_handle = window.window_handle();
                let display_id = window.display(cx).map(|disp| disp.id());
                show_tab_drag_popup(d.clone(), cursor_offset, owner_hwnd, owner_handle, display_id, dark, cx);
                cx.new(|_| d.clone())
            })
            // a tab dragged onto another takes its place; in a column the line goes above the tab
            .drag_over::<TabDrag>(move |s, _, _, _| s.border_t_2().border_color(accent))
            .on_drop(cx.listener(move |this, d: &TabDrag, window, cx| {
                hide_tab_drag_popup(cx);
                this.move_tab(d.ix, i, window, cx)
            }))
            .when_some(tab_dir, |d, dir| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                    .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                    .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
            })
            .into_any_element()
    }

    /// Live drag of the tabs column's edge (issue 1790); the width is kept in settings, written once the drag settles.
    fn set_vertical_tabs_width(&mut self, w: f32, cx: &mut Context<Self>) {
        let max_w = (self.viewport_w - rf_core::previewpane::LIST_MIN_W).clamp(VTAB_MIN_W, VTAB_MAX_W);
        let w = w.clamp(VTAB_MIN_W, max_w);
        let (width, collapsed) = {
            let s = cx.global::<crate::settings::Settings>();
            (s.vertical_tabs_width, s.vertical_tabs_collapsed)
        };
        if !collapsed && (width - w).abs() < 0.5 {
            return;
        }
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.vertical_tabs_collapsed = false;
            s.vertical_tabs_width = w;
        });
        self._width_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = cx.update(|cx| {
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                std::thread::spawn(move || snapshot.save());
            });
        }));
        cx.notify();
    }

    /// Live pane resize; the width is kept in settings (written with the next session save).
    fn set_pane_width(&mut self, sidebar: bool, w: f32, cx: &mut Context<Self>) {
        if sidebar {
            let rail = if self.sidebar_rail { w < RAIL_SNAP + 30. } else { w < RAIL_SNAP };
            if rail != self.sidebar_rail {
                self.sidebar_rail = rail;
                if self.picker.is_none() {
                    cx.update_global::<crate::settings::Settings, _>(|s, _| s.sidebar_rail = rail);
                } else {
                    // (a dialog keeps its own: the next Open/Save dialog starts the same way, issue 473)
                    crate::settings::update(cx, |s| s.picker_sidebar_rail = rail);
                }
                cx.notify();
            }
            if rail {
                return;
            }
        }
        let w = if sidebar {
            // (the file list keeps its minimum width beside the sidebar, as it does beside the pane: 420 px used to be the end, a user
            // asked for no limit, issue 3177)
            w.clamp(SIDEBAR_MIN, sidebar_drag_max(self.viewport_w))
        } else {
            // (the list keeps its minimum width beside the pane and the sidebar)
            let side = if !self.sidebar_open { 0. } else if self.sidebar_rail { RAIL_W } else { self.sidebar_w };
            let room = (self.viewport_w - side - rf_core::previewpane::LIST_MIN_W).max(PREVIEW_MIN);
            w.clamp(PREVIEW_MIN, room.min(PREVIEW_MAX))
        };
        let cur = if sidebar { &mut self.sidebar_w } else { &mut self.preview_w };
        if (*cur - w).abs() < 0.5 {
            return;
        }
        *cur = w;
        let explorer_width = self.sidebar_width_explorer_mode;
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            if sidebar {
                if explorer_width {
                    s.explorer_sidebar_width = Some(w);
                } else {
                    s.sidebar_width = w;
                }
            } else {
                s.preview_width = w;
            }
        });
        // write once the drag has settled
        self._width_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = cx.update(|cx| {
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                std::thread::spawn(move || snapshot.save());
            });
        }));
        cx.notify();
    }

    /// The pin list as it is right now: the user's list from settings (updated synchronously),
    /// else the defaults shown by `Places`. `Places` itself refreshes asynchronously, so reading it
    /// right after a change would undo that change.
    fn current_pins(&self, cx: &App) -> Vec<PathBuf> {
        cx.global::<crate::settings::Settings>()
            .pinned
            .clone()
            .unwrap_or_else(|| self.places.read(cx).pinned.iter().map(|f| f.path.clone()).collect())
    }

    /// Reorders pinned entries (drag & drop in the sidebar); persisted as the user's pin list.
    /// By path, not index: the drawn list may still show the order from before a previous drag.
    fn move_sidebar_pin(&mut self, from: Option<&Path>, to: Option<&Path>, cx: &mut Context<Self>) {
        let list = self.current_pins(cx);
        let settings = cx.global::<crate::settings::Settings>();
        let bin = settings.sidebar_recycle_place == crate::settings::SidebarRecyclePlace::Pinned
            && !settings.sidebar_hidden.iter().any(|s| s == "recycle");
        let Some((list, position)) = reordered_sidebar_pins(&list, bin, settings.recycle_pin_position, from, to) else { return };
        crate::settings::update(cx, |s| {
            s.pinned = Some(list);
            if bin { s.recycle_pin_position = position; }
        });
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    fn confirm_unpin(
        &mut self,
        path: PathBuf,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let me = cx.entity().downgrade();
        let message = format!("{title}\n\n{}", t!("Bu öğeyi sabitlenenlerden kaldırmak istiyor musunuz?"));
        crate::prompt::show(
            t!("Emin misiniz?"),
            Some(message),
            None,
            vec![
                crate::prompt::Button::new(
                    t!("Tamam"),
                    crate::prompt::Kind::Primary,
                    move |_, _, cx| {
                        let _ = me.update(cx, |ws, cx| ws.set_pinned(path.clone(), false, cx));
                        Ok(())
                    },
                ),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// Right-click on HyperDownload's sidebar row (it is a page of the add-on, not a folder): pin it to the top, or put it back.
    fn hd_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let top = cx.global::<crate::settings::Settings>().hd_pinned_top;
        let me = cx.entity().downgrade();
        let items = vec![
            Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), {
                let me = me.clone();
                move |w: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |ws, cx| ws.navigate(Location::Downloads, w, cx));
                }
            }),
            Item::action(t!("Ayrı pencerede aç"), MenuIcon::Lucide(L::PictureInPicture2), |_: &mut Window, cx: &mut App| crate::downloads_view::open_window(cx)),
            Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), {
                let me = me.clone();
                move |w: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |ws, cx| ws.open_tab_as_set(Location::Downloads, false, w, cx));
                }
            }),
            Item::Separator,
            if top {
                Item::action(t!("Kenar çubuğundan kaldır"), MenuIcon::Lucide(L::PinOff), |_, cx: &mut App| crate::settings::update(cx, |s| s.hd_pinned_top = false))
            } else {
                Item::action(t!("Kenar çubuğuna sabitle"), MenuIcon::Lucide(L::Pin), |_, cx: &mut App| crate::settings::update(cx, |s| s.hd_pinned_top = true))
            },
        ];
        crate::fluent_menu::show_context(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// Right-click on the sidebar's Recycle Bin (discussion 1257): open it, bring the last deleted item back, or empty it, without
    /// opening it first. Both run on a background thread; emptying is asked by Windows, as from the bin's own button.
    fn recycle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let pinned = cx.global::<crate::settings::Settings>().sidebar_recycle_place == crate::settings::SidebarRecyclePlace::Pinned;
        let me = cx.entity().downgrade();
        let items = vec![
            Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), {
                let me = me.clone();
                move |w: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |ws, cx| ws.navigate(Location::RecycleBin, w, cx));
                }
            }),
            if pinned {
                Item::action(t!("Kenar çubuğundan kaldır"), MenuIcon::Lucide(L::PinOff), |_, cx: &mut App| {
                    crate::settings::update(cx, |s| s.sidebar_recycle_place = crate::settings::SidebarRecyclePlace::Bottom);
                })
            } else {
                Item::action(t!("Kenar çubuğuna sabitle"), MenuIcon::Lucide(L::Pin), |_, cx: &mut App| {
                    crate::settings::update(cx, |s| s.sidebar_recycle_place = crate::settings::SidebarRecyclePlace::Pinned);
                })
            },
            Item::Separator,
            Item::action(t!("Son silineni geri yükle"), MenuIcon::Lucide(L::Undo2), |_, cx: &mut App| {
                cx.spawn(async move |cx| {
                    let restored = cx
                        .background_spawn(async {
                            rf_win::shell::ensure_com();
                            let last = rf_win::recycle::latest_item();
                            match last {
                                Ok(Some(it)) => match rf_win::recycle::restore(std::slice::from_ref(&it)) {
                                    Ok(_) => true,
                                    Err(e) => {
                                        log::warn!("recycle bin: restore the last item: {e:#}");
                                        false
                                    }
                                },
                                Ok(None) => false,
                                Err(e) => {
                                    log::warn!("recycle bin: list: {e:#}");
                                    false
                                }
                            }
                        })
                        .await;
                    // an open Recycle Bin no longer lists what came back (discussion 1257: the restored item stayed in the view, as
                    // the Status Center's restore already reloads it)
                    if restored {
                        let _ = cx.update(|cx| reload_bins(cx));
                    }
                })
                .detach();
            }),
            Item::action(t!("Geri Dönüşüm Kutusunu boşalt"), MenuIcon::Lucide(L::Trash), |window, cx: &mut App| {
                // (our own question, as the bin's button asks it; Windows' window froze, issue 870)
                crate::recycle_view::confirm_empty(window, cx, |cx| {
                    cx.spawn(async move |cx| {
                        cx.background_spawn(async {
                            rf_win::shell::ensure_com();
                            if let Err(e) = rf_win::recycle::empty(false) {
                                log::warn!("recycle bin: empty: {e:#}");
                            }
                        })
                        .await;
                        // an open Recycle Bin shows it empty (discussion 1257)
                        let _ = cx.update(|cx| reload_bins(cx));
                    })
                    .detach();
                });
            }),
        ];
        crate::fluent_menu::show_context(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// Right-click on a sidebar folder/drive: the Explorer menu (eject, properties, format…)
    /// plus open in new tab/window and pin/unpin.
    fn sidebar_menu(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        let shift = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) < 0
        };
        #[cfg(not(windows))]
        let shift = false;
        self.sidebar_menu_at(path, shift, window.mouse_position(), window, cx);
    }

    /// The sidebar's folder menu at `at`; `classic`: Windows' own menu (extended verbs) instead of ours.
    fn sidebar_menu_at(&mut self, path: PathBuf, classic: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon, Sub};
        // Settings › Context menu › "Always the classic Windows menu" holds here as in the file list: the sidebar's items and Home's
        // cards (Quick access, drives) come through this menu and kept opening ours (Discord report, Windows 10 LTSC, 1.3.1). Every
        // place here is a path, so there is no virtual entry that has to keep our menu.
        let classic = classic || cx.global::<crate::settings::Settings>().menu.always_classic;
        if classic {
            // the classic Explorer menu, extended verbs included, with our terminal rows as in the file list's Shift menu; none
            // where no terminal can start. (Made here, on the interface's thread, as `show_native_menu` makes its rows.)
            const TERMINAL: u32 = 1;
            const TERMINAL_ADMIN: u32 = 2;
            let row = |id: u32, label: &str| rf_win::ctxmenu::ExtraItem { id, label: label.to_string(), enabled: true };
            let extra = if crate::ctx_menu::can_open_terminal(&path) {
                let (open, admin) = crate::ctx_menu::terminal_labels();
                vec![row(TERMINAL, open), row(TERMINAL_ADMIN, admin)]
            } else {
                Vec::new()
            };
            let p2 = path.clone();
            rf_win::sta::run(move |owner| {
                #[cfg(windows)]
                let pos = {
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                    }
                    (pt.x, pt.y)
                };
                #[cfg(not(windows))]
                let pos = (0, 0);
                match rf_win::ctxmenu::show_for_one(owner, &p2, pos, true, &extra) {
                    Ok(rf_win::ctxmenu::MenuOutcome::Custom(TERMINAL)) => crate::ctx_menu::open_terminal(p2.clone()),
                    Ok(rf_win::ctxmenu::MenuOutcome::Custom(TERMINAL_ADMIN)) => crate::ctx_menu::open_terminal_admin(p2.clone()),
                    Ok(_) => {}
                    Err(e) => log::warn!("sidebar menu: {e:#}"),
                }
            });
            return;
        }
        let me = cx.entity().downgrade();
        let is_pinned = self.current_pins(cx).contains(&path);
        let root = path.parent().is_none();
        let with = |f: fn(&mut Workspace, PathBuf, &mut Window, &mut Context<Workspace>)| {
            let (me, path) = (me.clone(), path.clone());
            move |w: &mut Window, cx: &mut App| {
                let p = path.clone();
                let _ = me.update(cx, |ws, cx| f(ws, p, w, cx));
            }
        };
        let mut items = vec![
            Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), with(|ws, p, w, cx| ws.navigate(Location::Path(p), w, cx))),
            Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), with(|ws, p, w, cx| ws.open_tab_as_set(Location::Path(p), false, w, cx))),
            Item::action(t!("Yeni pencerede aç"), MenuIcon::Lucide(L::AppWindow), with(|_, p, w, cx| {
                let mut b = w.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                cx.defer(move |cx| {
                    crate::open_main_window_in_front_at(Some(Location::Path(p)), Some(WindowBounds::Windowed(b)), cx);
                });
            })),
            Item::Separator,
            if is_pinned {
                Item::action(t!("Kenar çubuğundan kaldır"), MenuIcon::Lucide(L::PinOff), with(|ws, p, _, cx| ws.set_pinned(p, false, cx)))
            } else {
                Item::action(t!("Kenar çubuğuna sabitle"), MenuIcon::Lucide(L::Pin), with(|ws, p, _, cx| ws.set_pinned(p, true, cx)))
            },
        ];
        if cx.global::<crate::settings::Settings>().sidebar_recent > 0 && crate::folder_history::is_listed(&path) {
            items.push(Item::action(t!("Son klasörlerden kaldır"), MenuIcon::Lucide(L::ListX), with(|_, p, _, cx| {
                crate::folder_history::forget(Some(&p));
                cx.notify();
            })));
        }
        // a folder of the user's own in the Drives section (issue 408); a drive is there already
        if !root {
            let listed = cx.global::<crate::settings::Settings>().drive_places.contains(&path);
            let label = if listed { t!("Sürücüler bölümünden kaldır") } else { t!("Sürücüler bölümüne ekle") };
            items.push(Item::action(label, MenuIcon::Lucide(L::HardDrive), with(|_, p, _, cx| crate::places::toggle_drive_place(p, cx))));
            // its picture there (issue 408)
            if listed {
                let now = crate::places::drive_place_icon(&path, cx);
                let choices: Vec<Item> = crate::places::DRIVE_PLACE_ICONS
                    .iter()
                    .map(|&(key, icon, name)| {
                        let p = path.clone();
                        let chosen = now.map_or(key == "folder", |n| n == icon);
                        Item::action(crate::i18n::t(name), MenuIcon::Lucide(icon), move |_, cx| crate::places::set_drive_place_icon(p.clone(), key, cx)).checked(chosen)
                    })
                    .collect();
                items.push(Item::sub(t!("Simge"), MenuIcon::Lucide(now.unwrap_or(L::Folder)), choices));
            }
        }
        // the sidebar's folder groups, while they are on: Add to group, Remove from group
        if !root {
            items.extend(crate::sidebar_groups::menu_items(&path, cx));
        }
        if !root && cx.global::<crate::settings::Settings>().menu.tags && !cx.global::<crate::tags::Tags>().0.defs.is_empty() {
            items.push(Item::sub(t!("Etiketler"), MenuIcon::Lucide(L::Tag), crate::tags::menu_items(std::slice::from_ref(&path), cx)));
        }
        items.extend([
            Item::action(t!("Yolu kopyala"), MenuIcon::Lucide(L::ClipboardCopy), with(|_, p, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(p.display().to_string()))
            })),
        ]);
        // Linux: a network place GVfs connected (the sidebar's Network section) is disconnected from here
        #[cfg(target_os = "linux")]
        if rf_win::gvfs::mount_label(&path).is_some() {
            items.push(Item::action(t!("Disconnect"), MenuIcon::Lucide(L::Eject), with(|ws, p, w, cx| ws.disconnect_network_place(p, w, cx))));
        }
        // (a folder pinned from inside an archive, a pinned FTP folder: no terminal can start there)
        if crate::ctx_menu::can_open_terminal(&path) {
            // (the file list's rows: named for the terminal chosen, "as administrator" as the row's side button)
            items.extend(crate::ctx_menu::terminal_rows(&path));
        }
        // a drive's disk usage, in a tab of its own (it was offered only on Home: a Discord report)
        if path.parent().is_none() && !rf_win::localized::is_network(&path) {
            items.push(Item::action(t!("Disk kullanımını göster"), MenuIcon::Lucide(L::ChartPie), with(|ws, p, w, cx| ws.open_tab_beside(Location::DiskUsage(p), None, true, w, cx))));
        }
        // Windows' own Map / Disconnect network drive, on a drive's row (discussion 1063: they were in the command palette only, and
        // were looked for here, as in File Explorer's This PC)
        if path.parent().is_none() {
            items.push(Item::action(t!("Ağ sürücüsüne bağlan…"), MenuIcon::Lucide(L::Network), with(|_, _, w, _| {
                let owner = Self::hwnd(w).unwrap_or(0);
                std::thread::spawn(move || rf_win::network::map_drive_dialog(owner));
            })));
            if rf_win::localized::is_network(&path) {
                items.push(Item::action(t!("Ağ sürücüsü bağlantısını kes…"), MenuIcon::Lucide(L::Network), with(|_, _, w, _| {
                    let owner = Self::hwnd(w).unwrap_or(0);
                    std::thread::spawn(move || rf_win::network::disconnect_drive_dialog(owner));
                })));
            }
        }
        // Flatten folder, as in the file list's menu (Discord: looked for in the folder tree too); not for a drive's root
        if cx.global::<crate::settings::Settings>().show_flatten && path.parent().is_some() {
            items.push(Item::action(
                t!("Klasörü düzleştir"),
                MenuIcon::Lucide(L::FolderTree),
                with(|ws, p, w, cx| {
                    let view = ws.active_view();
                    view.update(cx, |v, cx| v.flatten_folder(p, w, cx));
                }),
            ));
        }
        // the folder tree's open folders, all closed at once (issue 790)
        if let Some(tree) = self.side_tree.view().filter(|t| t.read(cx).any_open()) {
            items.push(Item::action(t!("Tüm klasörleri daralt"), MenuIcon::Lucide(L::ChevronsDownUp), move |_, cx| {
                tree.update(cx, |t, cx| t.collapse_all(cx));
            }));
        }
        items.extend([
            // our Properties window (a drive gets its own page there)
            Item::action(t!("Özellikler"), MenuIcon::Lucide(L::Wrench), with(|ws, p, _, cx| {
                crate::properties_view::open(vec![p], ws.images.clone(), cx);
            }))
            .hint(crate::keymap_editor::menu_keys("Alt+Enter", cx)),
        ]);
        // Windows' own property sheet (General, Sharing, Security, Location, Previous versions, Customize). A known folder (Downloads,
        // Pictures, Music, Videos...) is opened by the shell's item for it, so its Location tab is there. Not for a server's folder or
        // the inside of an archive: Windows has nothing to show for them. Not on Linux, which has no such sheet.
        if !cfg!(target_os = "linux") && !rf_win::ftp::is_remote(&path) && crate::archive_view::split_inside(&path).is_none() {
            items.push(Item::action(t!("Windows özellikleri…"), MenuIcon::Lucide(L::ExternalLink), with(|_, p, _, _| {
                std::thread::spawn(move || {
                    if let Err(e) = rf_win::shell::properties(&p) {
                        log::warn!("Windows properties of {}: {e:#}", p.display());
                    }
                });
            })));
        }
        items.extend([
            Item::Separator,
            Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: MenuIcon::Lucide(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None },
        ]);
        // a cloud or WSL place can be taken off the sidebar on its own (it comes back from Settings > Files and folders)
        if self.places.read(cx).cloud.iter().any(|c| c.path == path) {
            let at = items.len() - 2;
            let key = path.to_string_lossy().into_owned();
            items.insert(
                at,
                Item::action(t!("Bu konumu gizle"), MenuIcon::Lucide(L::EyeOff), move |_, cx| {
                    let key = key.clone();
                    crate::settings::update(cx, move |s| {
                        if !s.hidden_places.iter().any(|h| h.eq_ignore_ascii_case(&key)) {
                            s.hidden_places.push(key);
                        }
                    })
                }),
            );
        }
        // a drive can be taken off the lists of places (it comes back from Settings > Files and folders)
        if let Some(letter) = crate::settings_view::drive_letter(&path) {
            let at = items.len() - 2;
            items.insert(
                at,
                Item::action(t!("Bu sürücüyü gizle"), MenuIcon::Lucide(L::EyeOff), move |_, cx| crate::settings::update(cx, move |s| crate::settings_view::set_drive_hidden(s, letter, true))),
            );
            // only from the sidebar: Home and the folder lists keep it (it comes back from the same Settings card as the hidden places)
            let key = path.to_string_lossy().into_owned();
            items.insert(
                at + 1,
                Item::action(t!("Yalnızca kenar çubuğunda gizle"), MenuIcon::Lucide(L::PanelLeftClose), move |_, cx| {
                    let key = key.clone();
                    crate::settings::update(cx, move |s| {
                        if !s.hidden_places.iter().any(|h| h.eq_ignore_ascii_case(&key)) {
                            s.hidden_places.push(key);
                        }
                    })
                }),
            );
        }
        // the row of quick buttons the file list's menu has (issue 53: "Can't do basic functions like copy, cut, delete, rename for
        // the folders at the left pane"). A drive's root can be pasted into, not cut, renamed or deleted.
        let quick = {
            use crate::fluent_menu::Quick;
            let clip = |kind: rf_win::fileops::Transfer| {
                let p = path.clone();
                move |_: &mut Window, _: &mut App| {
                    let p = p.clone();
                    rf_win::sta::run(move |owner| {
                        if let Err(e) = rf_win::clipboard::set_files(owner, &[p], kind) {
                            log::warn!("clipboard: {e:#}");
                        }
                    });
                }
            };
            let mut quick = vec![
                Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), !root, clip(rf_win::fileops::Transfer::Move)),
                Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, clip(rf_win::fileops::Transfer::Copy)),
                Quick::new(L::ClipboardPaste, t!("Yapıştır  (Ctrl+V)"), rf_win::clipboard::can_paste(), with(|ws, p, w, cx| {
                    ws.active_tab().clone().update(cx, |v, cx| v.paste_to(p, w, cx))
                })),
                Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), !root, with(|ws, p, w, cx| ws.rename_place(p, w, cx))),
                // (not a drive's root: Windows' share sheet takes files and folders, and a drive failed with an error, issue 4320)
                Quick::new(
                    L::Share2,
                    t!("Paylaş"),
                    !root,
                    with(|_, p, w, cx| {
                        crate::share::open(crate::look::window::hwnd_of(w), vec![p], cx);
                    }),
                ),
                Quick::new(L::Trash, t!("Sil  (Del)"), !root, with(|ws, p, w, cx| {
                    ws.active_tab().clone().update(cx, |v, cx| v.delete_paths(vec![p], false, w, cx))
                })),
                Quick::new(
                    L::Wrench,
                    t!("Özellikler  (Alt+Enter)"),
                    true,
                    with(|ws, p, _, cx| {
                        crate::properties_view::open(vec![p], ws.images.clone(), cx)
                    }),
                ),
            ];
            // (Share is Windows' share sheet: Linux has none, and the button did nothing there)
            if cfg!(target_os = "linux") {
                quick.retain(|q| q.icon != L::Share2);
            }
            quick
        };
        // Explorer's access keys, as the file list's menu has them (issue 1456: R for Properties did nothing on a drive)
        crate::ctx_menu::own_access_keys(&mut items);
        let menu = if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
            crate::fluent_menu::show_context_original_icons(Menu { quick, items }, at, window, cx)
        } else {
            crate::fluent_menu::show(Menu { quick, items }, at, window, cx)
        };
        let view = self.active_tab().downgrade();
        crate::ctx_menu::load_shell_more(menu.downgrade(), rf_win::ctxmenu::ShellTarget::One(path), view, cx);
    }

    /// Renames a folder of the sidebar or the folder tree (its menu's Rename, issue 53): asks the new name, renames it off the
    /// interface's thread, and keeps what pointed at it (a pin, its tags, a tab inside it) pointing at it.
    fn rename_place(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // (a pin on a server is renamed by the server, as F2 in its list does: handed to Windows' rename, an SFTP address was taken
        // for a web page and Windows answered with its own "a file with the same name" dialog, Discord 2026-12-13)
        let remote = rf_win::ftp::is_remote(&path);
        let Some(old) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Yeniden adlandır"),
            None,
            Some((old.clone(), String::new())),
            vec![
                crate::prompt::Button::new(t!("Yeniden adlandır"), crate::prompt::Kind::Primary, move |text, _, cx| {
                    let name = text.unwrap_or_default().trim().to_string();
                    // (as in the list's own rename: tidied when the setting is on, issue 370)
                    let name = if cx.global::<crate::settings::Settings>().fix_name_characters { rf_core::rename::tidy_name(&name) } else { name };
                    const INVALID: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
                    if name.is_empty() || name.contains(INVALID) || name.ends_with('.') {
                        return Err(t!("Dosya adı şu karakterleri içeremez: \\ / : * ? \" < > | ve nokta ile bitemez.").to_string());
                    }
                    if name == old {
                        return Ok(());
                    }
                    let to = path.with_file_name(&name);
                    let case_only = name.to_lowercase() == old.to_lowercase();
                    if !case_only && std::fs::symlink_metadata(&to).is_ok() {
                        return Err(t!("Bu adda bir öğe zaten var. Başka bir ad deneyin.").to_string());
                    }
                    let (from, me) = (path.clone(), me.clone());
                    let done = cx.background_spawn({
                        let (from, name) = (from.clone(), name.clone());
                        async move {
                            if remote {
                                rf_win::remote::rename(&from.to_string_lossy(), &name).map(|()| true).map_err(Into::into)
                            } else {
                                rf_win::fileops::rename(&from, &name)
                            }
                        }
                    });
                    cx.spawn(async move |cx| match done.await {
                        Ok(true) => {
                            let _ = cx.update(|cx| {
                                // (Ctrl+Z renames on this PC: a server's rename is not undone, as F2 in its list)
                                if !remote {
                                    crate::undo::push(crate::undo::UndoOp::Renamed { from: from.clone(), to: to.clone() });
                                }
                                crate::tags::update(cx, |t| t.moved(&from, &to));
                                let _ = me.update(cx, |ws, cx| ws.place_renamed(&from, &to, cx));
                            });
                        }
                        Ok(false) => {}
                        Err(e) => log::warn!("rename: {e:#}"),
                    })
                    .detach();
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// After a sidebar folder was renamed: its pin follows it, and so does every tab that showed it or a folder inside it.
    fn place_renamed(&mut self, from: &std::path::Path, to: &std::path::Path, cx: &mut Context<Self>) {
        let pins = self.current_pins(cx);
        if let Some(list) = crate::places::pins_after(&pins, from, Some(to)) {
            crate::settings::update(cx, |s| s.pinned = Some(list));
        }
        crate::sidebar_groups::follow(cx, from, Some(to));
        self.places.update(cx, |p, cx| p.refresh(cx));
        for t in &self.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                let moved = match v.read(cx).location() {
                    Location::Path(p) => p.strip_prefix(from).ok().map(|rest| to.join(rest)),
                    _ => None,
                };
                if let Some(now) = moved {
                    v.update(cx, |v, cx| v.navigate(Location::Path(now), cx));
                }
            }
        }
    }

    /// Folders dropped on the sidebar's pin area get pinned (files are ignored, as in Explorer).
    fn pin_dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.sidebar_ext_drag = false;
        let dirs: Vec<PathBuf> = paths.paths().iter().filter(|p| p.is_dir()).cloned().collect();
        if dirs.is_empty() {
            return;
        }
        let mut list = self.current_pins(cx);
        for d in dirs {
            if !list.contains(&d) {
                list.push(d);
            }
        }
        crate::settings::update(cx, |s| s.pinned = Some(list));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    /// Files dragged over a pinned place (`row`): at its top or bottom quarter, when they hold a folder, the folders would be pinned
    /// before or after it; the row keeps that in `pin_insert` (drawn as a line) and Windows' pointer says Link. Elsewhere on the
    /// row the drop goes into the folder, as before.
    fn pin_insert_over(&mut self, row: &Path, ev: &DragMoveEvent<ExternalPaths>, cx: &mut Context<Self>) {
        let at = ev.event.position;
        let mut want = None;
        if ev.bounds.contains(&at) && self.drag_has_dir(ev.drag(cx).paths()) {
            want = pin_insert_zone(f32::from(ev.bounds.top()), f32::from(ev.bounds.bottom()), f32::from(at.y)).map(|after| (row.to_path_buf(), after));
            if want.is_some() {
                gpui_platform_windows::dnd_hint::set(gpui_platform_windows::dnd_hint::LINK);
            }
        }
        // (each row changes only its own place: the row the pointer is over sets it, the one it left clears it)
        let mine = self.pin_insert.as_ref().is_some_and(|(p, _)| p == row);
        if (want.is_some() || mine) && self.pin_insert != want {
            self.pin_insert = want;
            cx.notify();
        }
    }

    /// Whether the dragged items hold a folder, asked once a drag (a share that has to wake up is not asked on every move).
    fn drag_has_dir(&mut self, paths: &[PathBuf]) -> bool {
        let Some(first) = paths.first() else { return false };
        if let Some((key, has)) = &self.pin_drag_dirs
            && key == first
        {
            return *has;
        }
        let has = paths
            .iter()
            .any(|p| !rf_win::ftp::is_remote(p) && crate::is_dir_bounded(p.clone(), std::time::Duration::from_millis(300)).unwrap_or(false));
        self.pin_drag_dirs = Some((first.clone(), has));
        has
    }

    /// Folders dropped at a pin's edge: pinned before or after it (files are ignored, as on the pin header). A folder that is pinned
    /// already moves there.
    fn pin_dropped_at(&mut self, paths: &ExternalPaths, at: &Path, after: bool, cx: &mut Context<Self>) {
        self.sidebar_ext_drag = false;
        let dirs: Vec<PathBuf> = paths.paths().iter().filter(|p| p.is_dir()).cloned().collect();
        let list = self.current_pins(cx);
        let Some(new) = pins_with_inserted(&list, &dirs, at, after) else { return };
        crate::settings::update(cx, |s| s.pinned = Some(new));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    fn set_pinned(&mut self, path: PathBuf, pin: bool, cx: &mut Context<Self>) {
        let mut list = self.current_pins(cx);
        if !pin {
            list.retain(|p| *p != path);
        } else if !list.contains(&path) {
            list.push(path);
        }
        crate::settings::update(cx, |s| s.pinned = Some(list));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    /// The button came up while a tab was dragged. Inside the window the drop targets take it as before; outside, the tab moves into the
    /// rustyfiles window under the pointer (it becomes that window's last tab, and a window left with no tab closes), or, over anything
    /// else, into a new window where it was let go of (issue 305: "dragging a tab into another existing window does not snap"). Over the
    /// window, a release where another rustyfiles window lies on top of it, or while the tab shows snapped into one, counts as outside.
    fn tab_released_outside(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (popup_hwnd, snapped) = take_tab_drag_state(cx);
        let ix = TAB_DRAGGED.swap(-1, std::sync::atomic::Ordering::Relaxed);
        if ix < 0 || ev.button != MouseButton::Left || !cx.has_active_drag() {
            if let Some(snap) = snapped {
                revert_snapped_tab(snap, cx);
            }
            if let Some(hwnd) = popup_hwnd {
                cx.spawn(async move |_, _| rf_win::dock::panel::hide(hwnd)).detach();
            }
            return;
        }
        let ix = ix as usize;
        let v = window.viewport_size();
        let inside = ev.position.x >= px(0.) && ev.position.y >= px(0.) && ev.position.x <= v.width && ev.position.y <= v.height;
        // Over this window the release can still be another window's (issue 4266). The window under the pointer is found as the drag's
        // pill finds it (`show_tab_drag_popup`): at the pointer, leaving the pill out, without a message to any window.
        let on_top = if inside {
            rf_win::dock::panel::cursor().map_or(0, |c| rf_win::window::root_window_at_screen_excluding(c.0, c.1, popup_hwnd.unwrap_or(0)))
        } else {
            0
        };
        let elsewhere = inside && {
            let own = crate::look::window::hwnd_of(window);
            let me = cx.entity();
            let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
            let others: Vec<isize> = list
                .into_iter()
                .filter_map(|(handle, ws)| {
                    ws.upgrade().filter(|w| *w != me && w.read(cx).picker.is_none())?;
                    handle.update(cx, |_, w, _| crate::look::window::hwnd_of(w)).ok()
                })
                .collect();
            tab_release_goes_elsewhere(snapped.is_some(), on_top, own, &others)
        };
        if (inside && !elsewhere) || ix >= self.tabs.len() {
            if let Some(snap) = snapped {
                revert_snapped_tab(snap, cx);
            }
            if let Some(hwnd) = popup_hwnd {
                cx.spawn(async move |_, _| rf_win::dock::panel::hide(hwnd)).detach();
            }
            return;
        }
        if inside {
            // the release is the other window's: nothing of this one under the pointer takes it too
            cx.stop_propagation();
        }
        cx.stop_active_drag(window);
        // If the tab already snapped live into another window's tab bar, keep it there and just remove it from this window.
        if let Some(snap) = snapped {
            if let Some(hwnd) = popup_hwnd {
                cx.spawn(async move |_, _| rf_win::dock::panel::hide(hwnd)).detach();
            }
            if self.tabs.len() <= 1 {
                Self::hide_window(window);
                self.save_session(window, cx);
                Self::release_preview_host(window);
                window.remove_window();
            } else {
                self.release_tab(ix, window, cx);
            }
            let _ = snap.handle.update(cx, |_, w, _| w.activate_window());
            return;
        }
        let own = crate::look::window::hwnd_of(window);
        let scale = window.scale_factor().max(0.01);
        let (x, y) = ((f32::from(ev.position.x) * scale).round() as i32, (f32::from(ev.position.y) * scale).round() as i32);
        // Hide the drag popup and query WindowFromPoint outside the App borrow: both send synchronous Win32 messages to GPUI windows.
        cx.spawn_in(window, async move |this, cx| {
            if let Some(hwnd) = popup_hwnd {
                rf_win::dock::panel::hide(hwnd);
            }
            let Some((under, at)) = rf_win::window::root_window_at(own, x, y) else { return };
            // over this window, the tab goes to the window found on top of it above, the one its pill was over: WindowFromPoint can find
            // another there, such as a cloaked window, which that search leaves out (issue 4266)
            let under = if on_top != 0 { on_top } else { under };
            if under == own {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if ix >= this.tabs.len() {
                    return;
                }
                let loc = this.tabs[ix].left.read(cx).location().clone();
                // the rustyfiles window under the pointer, if it is one (an Open / Save dialog's is not)
                let me = cx.entity();
                let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
                let target = list.into_iter().find_map(|(handle, ws)| {
                    let ws = ws.upgrade().filter(|w| *w != me && w.read(cx).picker.is_none())?;
                    (handle.update(cx, |_, w, _| crate::look::window::hwnd_of(w)).ok()? == under).then_some((handle, ws))
                });
                match target {
                    Some((handle, ws)) => {
                        if this.tabs.len() <= 1 {
                            // the window's only tab went into another window: this one closes, whatever "When the last tab is closed" says
                            // (set to Home it stayed open on Home, issue 1294)
                            // `remove_window` below does not go through `on_window_should_close`, so hide here (issue 3699).
                            Self::hide_window(window);
                            this.save_session(window, cx);
                            Self::release_preview_host(window);
                            window.remove_window();
                        } else {
                            this.release_tab(ix, window, cx);
                        }
                        let _ = handle.update(cx, |_, w, cx| {
                            ws.update(cx, |t, cx| t.open_tab(loc, w, cx));
                            w.activate_window();
                        });
                    }
                    None if this.tabs.len() >= 2 => {
                        this.release_tab(ix, window, cx);
                        // the new window's corner where the pointer is, a little up and left so the tab strip is under it
                        let mut b = window.bounds();
                        b.origin = point(px(at.0 as f32 / scale - 60.), px(at.1 as f32 / scale - 16.));
                        cx.defer(move |cx| {
                            crate::open_main_window_in_front_at(Some(loc), Some(WindowBounds::Windowed(b)), cx);
                        });
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    /// Moves tab `ix` into a new window (tab dragged onto the content area).
    /// Takes tab `ix` out of this window because it goes to another one: a pinned tab comes unpinned (the pin is this window's).
    fn release_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(ix) {
            t.pinned = false;
        }
        self.close_tab(ix, window, cx);
    }

    fn detach_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || ix >= self.tabs.len() {
            return;
        }
        let loc = self.tabs[ix].left.read(cx).location().clone();
        self.release_tab(ix, window, cx);
        let mut b = window.bounds();
        b.origin.x += px(48.);
        b.origin.y += px(48.);
        cx.defer(move |cx| {
            crate::open_main_window_in_front_at(Some(loc), Some(WindowBounds::Windowed(b)), cx);
        });
    }

    /// Right-click on Back/Forward: the history as a menu.
    fn show_history_menu(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().clone();
        let titles: Vec<String> = {
            let v = tab.read(cx);
            let it: Box<dyn Iterator<Item = &Location>> =
                if back { Box::new(v.history.back_entries()) } else { Box::new(v.history.forward_entries()) };
            it.take(16)
                .map(|l| match l {
                    Location::Path(p) => p.to_string_lossy().into_owned(),
                    Location::DiskUsage(p) => crate::disk_usage::title(p),
                    other => crate::i18n::td(&other.title()),
                })
                .collect()
        };
        if titles.is_empty() {
            return;
        }
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let weak = tab.downgrade();
        let items: Vec<Item> = titles
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let weak = weak.clone();
                Item::action(t, MenuIcon::Lucide(L::Folder), move |_, cx| {
                    let _ = weak.update(cx, |v, cx| v.jump(back, i + 1, cx));
                })
            })
            .collect();
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    fn nav_button(
        &self,
        id: &'static str,
        icon: L,
        button_px: f32,
        enabled: bool,
        p: &Palette,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        #[cfg(target_os = "windows")]
        let windows_nav_icon = cx
            .global::<crate::settings::Settings>()
            .windows_file_explorer_theme
            .then(|| crate::icons::windows_theme_icon_glyph(icon))
            .flatten()
            .map(|glyph| crate::icons::windows_theme_glyph(glyph, icon::MD));
        #[cfg(not(target_os = "windows"))]
        let windows_nav_icon = None;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(accessible_name(tooltip_text(id)))
            .tooltip(move |_, cx| rf_ui::tooltip::label(tooltip_text(id), cx))
            .size(px(button_px))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_color(if enabled { p.text } else { p.text_tertiary })
            .when(enabled, |d| {
                d.hover(|s| s.bg(p.hover))
                    .active(|s| s.bg(p.pressed))
                    .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
            })
            .child(windows_nav_icon.unwrap_or_else(|| Icon::new(icon).size(icon::MD).into_any_element()))
            .into_any_element()
    }

    /// Navigation row: back / forward / up / refresh, the Omnibar (one box for path, search and
    /// commands, like Files) and the Status Center button.
    fn render_toolbar(&mut self, available_width: f32, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let popups_open = self.popups_open(cx);
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let has_settings_button = cx.global::<crate::settings::Settings>().toolbar_extra.iter().any(|k| k == "settings");
        let chrome = toolbar_chrome(available_width, explorer_look, has_settings_button);
        let tab = self.active_tab().read(cx);
        let can_back = tab.can_back(cx);
        let can_fwd = tab.can_forward(cx);
        let loc = tab.location().clone();
        let can_up = loc.parent().is_some();
        // The Omnibar shows the search box only while it is being typed in; afterwards the path
        // comes back and a small chip keeps the active query visible (and clearable).
        let searching = self.search_mode;
        let active_query: Option<SharedString> = match &loc {
            _ if searching => None,
            Location::Search { query, .. } => Some(query.as_str().into()),
            _ => {
                let text = self.search.read(cx).value();
                (!text.is_empty()).then_some(text)
            }
        };

        let suggestions = if self.search_mode { self.render_search_history(p, cx) } else { self.render_suggestions(p, cx) };
        let field: AnyElement = if searching {
            // (Arabic or Persian typed here: Ctrl+A lit one letter, issue 2015; the rename boxes' way draws the whole selection)
            crate::text_menu::input(&self.search).appearance(false).clear_button(crate::t!("Temizle")).into_any_element()
        } else if self.editing_address {
            crate::text_menu::input(&self.address).appearance(false).into_any_element()
        } else {
            self.render_breadcrumb(&loc, p, window, cx).into_any_element()
        };
        let focused = self.editing_address || searching;
        let chip = active_query.map(|q| {
            h_flex()
                .id("search-chip")
                .when(!chrome.compact, |d| d.flex_shrink_0())
                .when(chrome.compact, |d| d.flex_shrink(1.).min_w(px(44.)))
                .max_w(px(220.))
                .h(px(24.))
                .pl_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .bg(p.selection)
                .text_xs()
                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Aramayı düzenle"), cx))
                .child(Icon::new(L::Search).size(icon::XS).text_color(p.accent))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(q))
                .child(
                    div()
                        .id("search-chip-x")
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .child(Icon::new(L::X).size(px(11.)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| this.exit_search(window, cx))),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| this.enter_search(window, cx)))
        });
        let modes = p.toggle_colors(p.text_secondary);
        let mode_btn = |id: &'static str, icon: L, on: bool, tip: &'static str, cx: &mut Context<Self>, f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let icon = Icon::new(icon).size(toolbar::MODE_ICON).into_any_element();
            modes.button(id, button_name(tip), on, true, Some(icon), cx.listener(move |this, _, window, cx| f(this, window, cx)))
                .size(chrome.mode_button_px)
                .flex_shrink_0()
                .when(!popups_open, |d| d.tooltip(move |_, cx| rf_ui::tooltip::label(tip, cx)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let omnibar = h_flex()
            .id("omnibar")
            // a press anywhere else (the title bar, the toolbar, the tabs: they take no focus) ends the address's editing, as Explorer's does
            // (a Discord report, 2026-12-10: only a click in the file list ended it). The suggestions stop their own presses first.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if this.editing_address && !crate::fluent_menu::is_open(cx) {
                    this.finish_address_edit();
                    this.focus_active(window, cx);
                    cx.notify();
                }
            }))
            // (one group named for what it is now: the address, whose path is its description, or the search box)
            .role(Role::Group)
            .aria_label(if searching { accessible_name(t!("Ara  (Ctrl+F)")) } else { t!("Adres").into() })
            .when(!searching, |d| d.aria_description(loc.path().map(|p| p.display().to_string()).unwrap_or_else(|| crate::i18n::td(&loc.title()).to_string())))
            .flex_1()
            .min_w(px(chrome.omnibar_min_w_px))
            .h(px(if explorer_look { 40. } else { 36. }))
            .mx(px(chrome.omnibar_margin_x_px))
            .pl(px(if chrome.compact { 6. } else { 8. }))
            .pr_1()
            .gap_1()
            .items_center()
            .when(explorer_look, |d| d.rounded(theme::RADIUS))
            .when(!explorer_look, |d| d.rounded_full())
            .bg({
                let base = p.address_bar_fill();
                if cx.global::<crate::settings::Settings>().accent_address_bar { theme::wash(base, p.accent, theme::accent_wash_amount(p)) } else { base }
            })
            .border_1()
            .border_color(if focused { p.accent } else { p.border })
            .relative()
            // the New Year's frost (seasonal.rs)
            .when(crate::seasonal::on(cx), |d| d.child(crate::seasonal::frost(if explorer_look { f32::from(theme::RADIUS) } else { 18. }, p.dark)))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.search_mode && ev.keystroke.key == "escape" {
                    this.exit_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.search_mode {
                    this.search_history_key(ev, cx);
                } else {
                    this.address_key(ev, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &rf_ui::input::NextField, window, cx| this.accept_suggestion(window, cx)))
            .on_action(cx.listener(|this, _: &rf_ui::input::PreviousField, window, cx| {
                if this.editing_address {
                    this.cycle_focus(false, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .when(searching && !chrome.compact, |d| d.child(Icon::new(L::Search).size(icon::SM).text_color(p.text_secondary)))
            .child(div().flex_1().min_w_0().overflow_hidden().child(field))
            .children(suggestions)
            .children(chip)
            .when(!chrome.compact, |d| d.child(div().w(px(1.)).h(px(18.)).mx_1().bg(p.divider)))
            // (issue 736: while searching, the globe widens the scope to every indexed drive —
            // the scope a search on Home already has; the chip of a live everywhere-search is the same thing)
            .when(searching, |d| {
                d.child(mode_btn("omni-scope", L::Network, self.search_everywhere, t!("Her yerde ara"), cx, |this, _, cx| {
                    this.search_everywhere = !this.search_everywhere;
                    if this.picker().is_some() {
                        let on = this.search_everywhere;
                        crate::settings::update(cx, |s| s.picker_search_everywhere = on);
                    }
                    cx.notify();
                }))
            })
            .when(!chrome.compact, |d| {
                d.child(mode_btn("omni-cmd", L::SquareChevronRight, self.palette.is_some(), t!("Komut paleti  (Ctrl+Shift+P)"), cx, |this, window, cx| {
                    this.toggle_command_palette(window, cx)
                }))
            })
            .when(!chrome.compact || !searching, |d| {
                d.child(mode_btn("omni-search", L::Search, searching, t!("Ara  (Ctrl+F)"), cx, |this, window, cx| this.enter_search(window, cx)))
            })
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.editing_address && !this.search_mode {
                    this.begin_address_edit(window, cx);
                }
            }));

        let nav_px = chrome.nav_button_px;
        h_flex()
            .w_full()
            .min_w_0()
            .h(px(theme::address_row_h(explorer_look)))
            .when(explorer_look, |d| d.bg(p.address_bg))
            .px(px(chrome.pad_x_px))
            .gap(px(chrome.gap_px))
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(true, window, cx)))
                    .child(self.nav_button("back", L::ArrowLeft, nav_px, can_back, p, cx, |this, window, cx| this.nav_history(window, cx, |v, cx| v.back(cx)))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(false, window, cx)))
                    .child(self.nav_button("fwd", L::ArrowRight, nav_px, can_fwd, p, cx, |this, window, cx| this.nav_history(window, cx, |v, cx| v.forward(cx)))),
            )
            .child(self.nav_button("up", L::ArrowUp, nav_px, can_up, p, cx, |this, window, cx| this.nav_history(window, cx, |v, cx| v.up(cx))))
            .child(self.nav_button("refresh", L::RotateCw, nav_px, true, p, cx, |this, _, cx| this.with_tab(cx, |v, cx| v.refresh(cx))))
            .child(omnibar)
            .child(crate::status_center::render_button(&self.ops, p, cx))
            // Settings as a button of its own (in place of the sidebar's row, when asked for): beside the Status Center, in the row
            // that every page has. On the command bar it was gone wherever the bar is not drawn (Home, the Recycle Bin, Settings
            // itself) and with the bar switched off, and the sidebar's row was gone too (issue 399).
            .when(has_settings_button, |d| {
                // (a middle click opens it in a tab of its own, as the sidebar's row and a folder do: issue 1286)
                d.child(
                    div()
                        .flex_shrink_0()
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| this.open_tab_as_set(Location::Settings, ev.modifiers.shift, window, cx)),
                        )
                        .child(self.nav_button("settings", L::Settings, nav_px, true, p, cx, |this, w, cx| this.navigate(Location::Settings, w, cx))),
                )
            })
    }

    fn enter_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A cloud folder has no index root. An empty root would search every local drive.
        if self.active_tab().read(cx).location().cloud_address().is_some() {
            self.finish_address_edit();
            if self.filter_bar {
                self.filter_input.update(cx, |s, cx| s.focus(window, cx));
            } else {
                self.toggle_filter_bar(window, cx);
            }
            return;
        }
        self.search_mode = true;
        self.search_hist_sel = None;
        self.finish_address_edit();
        // an active search keeps its scope: a search that runs everywhere searches everywhere until it says otherwise
        self.search_everywhere = matches!(self.active_tab().read(cx).location(), Location::Search { root, .. } if root.as_os_str().is_empty())
            // an Open/Save dialog remembers the globe from one dialog to the next (discussion 1231: a search there is mostly for a file
            // somewhere else, as Listary's)
            || (self.picker().is_some() && cx.global::<crate::settings::Settings>().picker_search_everywhere);
        self.clear_suggestions();
        self.search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn exit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_mode = false;
        self.search_hist_sel = None;
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(tab) = self.tabs.get(self.active).map(|t| t.view().clone()) {
            tab.update(cx, |v, cx| {
                v.set_query(String::new(), cx);
                // leave a recursive search result back to its folder
                // (a search started on Home has no folder: back to Home)
                if let Location::Search { root, .. } = v.location().clone() {
                    v.navigate(if root.as_os_str().is_empty() { Location::Home } else { Location::Path(root) }, cx);
                }
            });
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Command bar above the file list (Files' toolbar): create, clipboard and item commands on
    /// the left; sort, view and the preview pane on the right.
    /// The line under and over the command bar: with the Windows look in light, Explorer's own grey (`DDE2E6`), else the divider.
    /// The bookmarks bar's line is the same.
    pub(super) fn bar_border(&self, p: &Palette, windows_theme: bool) -> Hsla {
        if !windows_theme || p.dark || self.glass_shown || theme::light_explorer_uses_material() { p.divider } else { gpui::rgb(0xDDE2E6).into() }
    }

    fn render_commandbar(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::fluent_menu::{Item, Menu, MenuIcon};

        // the bin's list has commands of its own and no folder ones: its bar stands in place of the page's header
        if matches!(self.active_tab().read(cx).location(), Location::RecycleBin) {
            return self.render_bin_commandbar(p, window, cx);
        }

        let tab = self.active_tab().read(cx);
        let in_folder = tab.location().path().is_some();
        // only the count is wanted here: selection_summary walks every selected entry (100,000 after Ctrl+A) on every frame
        let sel = tab.selected.len();
        let has_sel = sel > 0 && tab.location().cloud_address().is_none();
        // inside an archive opened like a folder the Extract button stands on the bar even when it is not turned on, and extracts that
        // archive whatever is selected in it: a ZIP opened by a double click had no way out but the right click on the file outside it
        let in_archive = tab.location().path().is_some_and(|p| crate::archive_view::open_archive_by_name(p).is_some());
        // the Extract button (discussion 677) is for a selection of archives only; worked out only while the button is on, and only for a
        // selection a glance can take in
        let archives_sel = in_archive || has_sel
            && sel <= 200
            && cx.global::<crate::settings::Settings>().toolbar_extra.iter().any(|k| k == "extract")
            && tab.selection_paths().iter().all(|p| rf_archive::is_supported(p));
        // a phone's folder takes a cut, a delete and a paste through Windows' engine (issue 221); its items are not renamed here
        let in_shell = matches!(tab.location(), Location::Shell { .. });
        let can_organize = can_sort_or_filter(tab.location());
        let writable_sel = has_sel;
        // Ferry sends files from the disk: not a phone's items, nor an archive's (by the name alone: nothing is asked of the disk here)
        let ferry_sel = has_sel && in_folder && !in_shell && !tab.location().path().is_some_and(crate::archive_view::is_browsable_path_by_name);
        let preview_open = self.preview_open && !self.preview_no_room;
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let command_width = if windows_theme && self.viewport_w >= 1200. { toolbar::WIDE_COMMAND_WIDTH } else { toolbar::COMMAND_WIDTH };
        let sort_label = (windows_theme && self.viewport_w >= 1200.).then(|| crate::i18n::tx("Sırala", "Sort"));
        let view_label = (windows_theme && self.viewport_w >= 1200.).then(|| crate::i18n::tx("Görünüm", "View"));
        let filter_on = self.filter_bar;
        let can_filter = filter_button_enabled(filter_on, tab.location());
        let cloud = tab.location().cloud_address().is_some() && !tab.loading && tab.error.is_none();
        let renamable_sel = has_sel && !in_shell || cloud && sel == 1;
        let transfer_sel = has_sel || cloud && sel > 0;
        let paste_ok = if cloud {
            crate::ops::cloud_clipboard() || rf_win::clipboard::has_files()
        } else {
            in_folder && crate::ops::cloud_clipboard() || (in_folder || in_shell) && rf_win::clipboard::can_paste()
        };
        // (Settings > Appearance > Toolbar buttons: the pictures' size, issue 248)
        let icon_px = px(crate::toolbar_layout::icon_px(cx.global::<crate::settings::Settings>().toolbar_icon_size));
        // (Windows' own pictures in the Explorer look, and in the other one when asked for: issue 382)
        let windows_icons = windows_theme || cx.global::<crate::settings::Settings>().toolbar_windows_icons;
        let toolbar_icon = |icon: L| {
            #[cfg(target_os = "windows")]
            if windows_icons {
                if let Some(glyph) = crate::icons::windows_theme_icon_glyph(icon) {
                    return crate::icons::windows_theme_glyph(glyph, icon_px);
                }
            }
            Icon::new(icon).size(icon_px).into_any_element()
        };
        // how each button is shown (picture, word or both: issue 374)
        let looks = cx.global::<crate::settings::Settings>().toolbar_look.clone();
        let look = |name: &str| crate::toolbar_layout::look_of(&looks, name);

        // (the pictures in the accent colour, as Files has them: issue 413)
        let accent_icons = cx.global::<crate::settings::Settings>().toolbar_accent_icons;
        // only while the folder is shown in groups (issue 181)
        let (has_groups, all_folded) = (tab.has_groups(), tab.all_groups_folded());

        let cmd = |id: &'static str, icon: L, tip: &'static str, enabled: bool, look: crate::toolbar_layout::Look, cx: &mut Context<Self>, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            // (the word is the tooltip's, without its key: "Kes  (Ctrl+X)" is "Kes")
            let word = look.word_shown(false).then(|| crate::i18n::t_tip(tip).split("  ").next().unwrap_or_default().to_string());
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(accessible_name(&crate::i18n::t_tip(tip)))
                .h(px(theme::command_button_px()))
                .when(word.is_none(), |d| d.w(command_width).justify_center())
                .when(word.is_some(), |d| d.px_2().gap_1p5().text_sm())
                .flex_shrink_0()
                .flex()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_color(if enabled { p.text } else { p.text_tertiary })
                .tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::text(crate::i18n::t_tip(tip), cx), cx))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(p.hover))
                        .active(|s| s.bg(p.pressed))
                        .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
                })
                .when(look.icon(), |d| d.child(div().flex().when(accent_icons && enabled, |d| d.text_color(p.accent)).child(toolbar_icon(icon))))
                .children(word.map(|w| div().whitespace_nowrap().child(w)))
        };
        let hidden_shown = self.active_tab().read(cx).filter.show_hidden;
        let (can_undo, can_redo) = {
            let (u, r) = crate::undo::next_labels();
            (u.is_some(), r.is_some())
        };
        let (ext_shown, dual_on, shelf_on) = (cx.global::<crate::settings::Settings>().show_extensions, self.tabs[self.active].right.is_some(), self.shelf_open);
        let popups_open = self.popups_open(cx);
        let toggles = p.toggle_colors(if accent_icons { p.accent } else { p.text });
        let rem = window.rem_size();
        let toggle = |id: &'static str, icon: L, tip: &'static str, selected: bool, enabled: bool, look: crate::toolbar_layout::Look,
                      cx: &mut Context<Self>, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let name = button_name(tip);
            let icon = look.icon().then(|| toolbar_icon(icon));
            let button = toggles.button(id, name, selected, enabled, icon, cx.listener(move |this, _, window, cx| run(this, window, cx)))
                .h(px(theme::command_button_px()))
                .when(!popups_open, |d| d.tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::label(tip, cx), cx)));
            if look.word_shown(false) {
                rf_ui::toggle::labelled(button, name, if enabled { p.text } else { p.text_tertiary }, rem)
            } else {
                button.w(command_width)
            }
        };
        let drop = |id: &'static str, icon: L, label: Option<&'static str>, tip: &'static str, enabled: bool, look: crate::toolbar_layout::Look, cx: &mut Context<Self>, which: fn(&Self, &App) -> crate::ctx_menu::BarMenu| {
            // (a word of its own, or the tooltip's: "Sırala ve gruplandır")
            let label: Option<SharedString> = look.word_shown(label.is_some()).then(|| label.map(SharedString::from).unwrap_or_else(|| crate::i18n::t(tip).into()));
            // (where the button stands, so its menu can open on its left edge: a click carries no bounds, issue 1876)
            let spot = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
            let reported = spot.clone();
            h_flex()
                .id(id)
                .relative()
                .role(Role::Button)
                .aria_label(accessible_name(crate::i18n::t(tip)))
                .h(px(theme::command_button_px()))
                .px_2()
                .gap_1()
                .flex_shrink_0()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .text_color(if enabled { p.text } else { p.text_tertiary })
                .when(!popups_open, |d| d.tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::label(crate::i18n::t(tip), cx), cx)))
                .when(look.icon(), |d| d.child(div().flex().when(accent_icons && enabled, |d| d.text_color(p.accent)).child(toolbar_icon(icon))))
                .children(label.map(|l| div().whitespace_nowrap().child(l)))
                // (Explorer's "See more" has no arrow, issue 229; nor with Windows' pictures in the other look, issue 403)
                .when(!(windows_icons && id == "cb-more"), |d| d.child(div().text_color(p.text_secondary).child(toolbar_icon(L::ChevronDown))))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)).on_click(cx.listener(move |this, _ev: &ClickEvent, window, cx| {
                        let menu = which(this, cx);
                        // drop down from under the button (the bar's bottom edge), its left edge under the button's
                        let pos = bar_menu_pos(spot.get(), windows_theme);
                        this.active_tab().clone().update(cx, |v, cx| v.show_bar_menu(menu, pos, window, cx));
                    }))
                })
                .child(canvas(move |b, _, _| reported.set(b), |_, _, _, _| ()).absolute().top_0().left_0().size_full())
        };
        let sep = || div().w(px(1.)).h(px(20.)).mx_1().bg(p.divider);
        // which buttons the user wants (Settings > Appearance > Toolbar buttons)
        let (hidden, extras, commands) = {
            let st = cx.global::<crate::settings::Settings>();
            (st.toolbar_hidden.clone(), st.toolbar_extra.clone(), st.toolbar_commands.clone())
        };
        let on = |k: &str| !hidden.iter().any(|h| h == k);
        let extra = |k: &str| extras.iter().any(|h| h == k);
        let mut inline_commands = Vec::new();
        let mut menu_commands = Vec::new();
        for (i, command) in commands.into_iter().enumerate() {
            let picture = command.icon_path()
                .and_then(|path| self.images.update(cx, |cache, cx| cache.shell_icon(&path, 32, cx)));
            if command.in_menu {
                let label = command.menu_label().to_owned();
                let icon = picture.map_or(MenuIcon::Lucide(L::SquareTerminal), MenuIcon::Image);
                let view = self.active_tab().downgrade();
                menu_commands.push(Item::action(label, icon, move |window, cx| {
                    if let Some(view) = view.upgrade() {
                        let view = view.read(cx);
                        crate::quick_commands::run(command.clone(), view.current_dir(), view.selection_paths(), window, cx);
                    }
                }));
            } else {
                inline_commands.push((i, command, picture));
            }
        }
        // The left group, in the saved order ("sep" a line; `toolbar_layout`). Each button as it always was, with the look the user
        // chose for it; a button that is off gives nothing, and the lines next to it are tidied away.
        let order = crate::toolbar_layout::order(&cx.global::<crate::settings::Settings>().toolbar_order, windows_theme);
        let mut slots: Vec<Option<AnyElement>> = Vec::with_capacity(order.len());
        // the buttons after the gap stand at the right (issue 405)
        let mut slots_right: Vec<Option<AnyElement>> = Vec::new();
        let mut right_side = false;
        for name in &order {
            let slots = if right_side { &mut slots_right } else { &mut slots };
            let el: Option<AnyElement> = match name.as_str() {
                crate::toolbar_layout::SEP => {
                    slots.push(None);
                    continue;
                }
                crate::toolbar_layout::GAP => {
                    right_side = true;
                    continue;
                }
                "new" => on("new").then(|| {
                    let label = if windows_theme { crate::i18n::tx("Yeni", "New") } else { crate::i18n::t("Yeni") };
                    drop("cb-new", L::CirclePlus, Some(label), "Yeni öğe", in_folder || cloud, look("new"), cx, |_, _| crate::ctx_menu::BarMenu::New).into_any_element()
                }),
                "newfolder" => extra("newfolder").then(|| {
                    cmd("cb-newfolder", L::FolderPlus, "Yeni klasör  (Ctrl+Shift+N)", in_folder || cloud, look("newfolder"), cx, |_, w, cx| w.dispatch_action(Box::new(NewFolder), cx)).into_any_element()
                }),
                "cut" => on("cut").then(|| {
                    cmd("cb-cut", L::Scissors, "Kes  (Ctrl+X)", transfer_sel, look("cut"), cx, |this, w, cx| {
                        this.with_tab(cx, |v, cx| v.copy_to_clipboard(rf_win::fileops::Transfer::Move, w, cx))
                    })
                    .into_any_element()
                }),
                "copy" => on("copy").then(|| {
                    cmd("cb-copy", L::Copy, "Kopyala  (Ctrl+C)", transfer_sel, look("copy"), cx, |this, w, cx| {
                        this.with_tab(cx, |v, cx| v.copy_to_clipboard(rf_win::fileops::Transfer::Copy, w, cx))
                    })
                    .into_any_element()
                }),
                "paste" => on("paste").then(|| cmd("cb-paste", L::ClipboardPaste, "Yapıştır  (Ctrl+V)", paste_ok, look("paste"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.paste(w, cx))).into_any_element()),
                "rename" => on("rename").then(|| {
                    cmd("cb-rename", L::TextCursorInput, "Yeniden adlandır  (F2)", renamable_sel, look("rename"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.rename_selection(w, cx))).into_any_element()
                }),
                // (Windows' share sheet: Linux has none, and the button did nothing there)
                "share" => (on("share") && !cfg!(target_os = "linux")).then(|| cmd("cb-share", L::Share2, "Paylaş", writable_sel, look("share"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.share(w, cx))).into_any_element()),
                // the devices nearby in one click, as the right-click menu's "Ferry ile gönder" (off unless asked for)
                "ferry" => extra("ferry").then(|| drop("cb-ferry", L::Send, None, "Ferry ile gönder", ferry_sel, look("ferry"), cx, |_, _| crate::ctx_menu::BarMenu::Ferry).into_any_element()),
                "delete" => on("delete").then(|| {
                    cmd("cb-delete", L::Trash, "Sil  (Del)", transfer_sel, look("delete"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.delete_selected(false, w, cx))).into_any_element()
                }),
                "props" => on("props").then(|| {
                    cmd("cb-props", L::Wrench, "Özellikler  (Alt+Enter)", in_folder, look("props"), cx, |this, _, cx| {
                        this.with_tab(cx, |v, cx| if v.selection_paths().is_empty() { v.folder_properties(cx) } else { v.properties(cx) })
                    })
                    .into_any_element()
                }),
                "edit" => extra("edit").then(|| {
                    cmd("cb-edit", L::FilePen, "Metin düzenleyicide düzenle  (F4)", has_sel, look("edit"), cx, |_, w, cx| w.dispatch_action(Box::new(EditFiles), cx)).into_any_element()
                }),
                "terminal" => extra("terminal").then(|| {
                    // (Ctrl+Shift+click: as administrator, as in Explorer, issue 4619)
                    cmd("cb-terminal", L::SquareTerminal, "Terminalde aç  (Ctrl+Shift+`)", in_folder, look("terminal"), cx, |_, w, cx| {
                        if crate::ctx_menu::wants_admin_terminal(&w.modifiers()) {
                            w.dispatch_action(Box::new(OpenTerminalAdmin), cx)
                        } else {
                            w.dispatch_action(Box::new(OpenTerminal), cx)
                        }
                    })
                    .into_any_element()
                }),
                // (off unless asked for: a discussion of 2026-11-30)
                "terminaladmin" => extra("terminaladmin").then(|| {
                    cmd("cb-terminaladmin", L::ShieldCheck, "Terminalde yönetici olarak aç", in_folder, look("terminaladmin"), cx, |_, w, cx| {
                        w.dispatch_action(Box::new(OpenTerminalAdmin), cx)
                    })
                    .into_any_element()
                }),
                // the button shows whether hidden items are shown: an open eye on the selected fill while they are, a struck-out one
                // while they are not (issue 277: it looked switched on either way)
                "hidden" => extra("hidden").then(|| {
                    toggle("cb-hidden", if hidden_shown { L::Eye } else { L::EyeOff }, t!("Gizli öğeleri göster/gizle  (Ctrl+H)"),
                        hidden_shown && in_folder, in_folder, look("hidden"), cx, |_, w, cx| w.dispatch_action(Box::new(ToggleHidden), cx))
                        .flex_shrink_0().into_any_element()
                }),
                // the View menu's switches as buttons of their own, on the selected fill while on (off unless asked for: issue 405)
                "extensions" => extra("extensions").then(|| {
                    // (the picture says which: a file with its type while extensions show, a plain one while they do not, issue 443)
                    toggle("cb-extensions", if ext_shown { L::FileType } else { L::File }, t!("Dosya uzantıları"), ext_shown, true, look("extensions"), cx, |_, w, cx| {
                        let v = !cx.global::<crate::settings::Settings>().show_extensions;
                        crate::settings::update(cx, |s| s.show_extensions = v);
                        w.refresh();
                    })
                    .flex_shrink_0()
                    .into_any_element()
                }),
                "dual" => (self.picker.is_none() && extra("dual")).then(|| {
                    toggle("cb-dual", L::Columns2, t!("Çift panel  (Ctrl+Shift+D)"), dual_on, true, look("dual"), cx, |_, w, cx| {
                        w.dispatch_action(Box::new(ToggleDualPane), cx)
                    }).flex_shrink_0().into_any_element()
                }),
                "shelf" => extra("shelf").then(|| {
                    toggle("cb-shelf", L::Inbox, t!("Raf"), shelf_on, true, look("shelf"), cx, |_, w, cx| w.dispatch_action(Box::new(ToggleShelf), cx))
                        .flex_shrink_0().into_any_element()
                }),
                "refresh" => extra("refresh").then(|| cmd("cb-refresh", L::RotateCw, "Yenile  (F5)", true, look("refresh"), cx, |_, w, cx| w.dispatch_action(Box::new(Refresh), cx)).into_any_element()),
                // (off unless asked for; issue 258: "keep the Repeat/Undo button visible in the navigation bar")
                // (greyed while there is nothing to undo or redo, as the "..." menu's rows are: issue 414)
                "undo" => extra("undo").then(|| cmd("cb-undo", L::Undo2, "Geri al  (Ctrl+Z)", can_undo, look("undo"), cx, |_, w, cx| w.dispatch_action(Box::new(Undo), cx)).into_any_element()),
                "redo" => extra("redo").then(|| cmd("cb-redo", L::Redo2, "Yinele  (Ctrl+Y)", can_redo, look("redo"), cx, |_, w, cx| w.dispatch_action(Box::new(Redo), cx)).into_any_element()),
                // (off unless asked for; issue 406: the "..." menu's selection commands on the bar)
                "selectall" => extra("selectall").then(|| {
                    cmd("cb-selectall", L::SquareCheck, "Tümünü seç", in_folder, look("selectall"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.select_all_items(cx))
                    })
                    .into_any_element()
                }),
                "selectnone" => extra("selectnone").then(|| {
                    cmd("cb-selectnone", L::Square, "Hiçbirini seçme", in_folder && has_sel, look("selectnone"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.select_no_items(cx))
                    })
                    .into_any_element()
                }),
                "invertsel" => extra("invertsel").then(|| {
                    cmd("cb-invertsel", L::ArrowLeftRight, "Seçimi tersine çevir", in_folder, look("invertsel"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.invert_selected_items(cx))
                    })
                    .into_any_element()
                }),
                "selectsame" => extra("selectsame").then(|| {
                    cmd("cb-selectsame", L::Files, "Aynı türdekileri seç", in_folder && has_sel, look("selectsame"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.select_same_type(cx))
                    })
                    .into_any_element()
                }),
                // (with nothing to offer, no button: issue 443)
                // (off unless asked for: discussion 677) the archive submenus of the right-click menu, for the selection
                "compress" => extra("compress").then(|| drop("cb-compress", L::Archive, None, "Sıkıştır", has_sel && in_folder, look("compress"), cx, |_, _| crate::ctx_menu::BarMenu::Compress).into_any_element()),
                "extract" => (extra("extract") || in_archive).then(|| drop("cb-extract", L::FolderOutput, None, "Çıkar", archives_sel, look("extract"), cx, |_, _| crate::ctx_menu::BarMenu::Extract).into_any_element()),
                "more" => (on("more") && {
                    let (undo, redo) = crate::undo::next_labels();
                    !crate::ctx_menu::more_all_disabled(cx.global::<crate::settings::Settings>(), undo.is_some(), redo.is_some(), has_sel)
                })
                .then(|| drop("cb-more", L::Ellipsis, None, "Diğer", in_folder, look("more"), cx, |_, _| crate::ctx_menu::BarMenu::More).into_any_element()),
                // (in the Explorer look only: in the other one they stand in the right group)
                "sort" => on("sort").then(|| drop("cb-sort", L::ArrowUpDown, sort_label, "Sırala ve gruplandır", can_organize, look("sort"), cx, |_, _| crate::ctx_menu::BarMenu::Sort).into_any_element()),
                "view" => on("view").then(|| {
                    drop("cb-view", L::LayoutGrid, view_label, "Görünüm", true, look("view"), cx, move |this, _| crate::ctx_menu::BarMenu::View { dual: this.tabs[this.active].right.is_some(), shelf: this.shelf_open }).into_any_element()
                }),
                _ => None,
            };
            if let Some(el) = el {
                slots.push(Some(el));
            }
        }
        let left_group: Vec<AnyElement> = crate::toolbar_layout::tidy(slots).into_iter().map(|el| el.unwrap_or_else(|| sep().into_any_element())).collect();
        let moved_right: Vec<AnyElement> = crate::toolbar_layout::tidy(slots_right).into_iter().map(|el| el.unwrap_or_else(|| sep().into_any_element())).collect();
        let menu_name = crate::i18n::tx("Özel komutlar", "Custom commands");
        let bar_border = self.bar_border(p, windows_theme);
        // under the bookmarks bar its line is the bar's top edge (two lines made the top a pixel thicker)
        let bookmarks_above = self.picker.is_none() && cx.global::<crate::settings::Settings>().bookmarks_bar;

        let accent_bar = cx.global::<crate::settings::Settings>().accent_commandbar;
        h_flex()
            .h(px(theme::command_bar_h(windows_theme)))
            .when(windows_theme, |d| d.bg(p.toolbar_bg))
            // the accent wash (Settings › Appearance › Theme), over the Explorer look's bar colour or over nothing
            .when(accent_bar, |d| d.bg(theme::wash(if windows_theme { p.toolbar_bg } else { gpui::transparent_black() }, p.accent, theme::accent_wash_amount(p))))
            .when(windows_theme, |d| d.px_1())
            .when(!windows_theme, |d| d.px_2())
            .gap_0p5()
            .items_center()
            .when(windows_theme && !bookmarks_above, |d| d.border_t_1())
            .border_b_1()
            .border_color(bar_border)
            // the left group, in the order the user put it (Settings > Appearance > Toolbar buttons; issues 373, 248), with their lines
            .children(left_group)
            .children((!inline_commands.is_empty() || !menu_commands.is_empty()).then(sep))
            .when(!inline_commands.is_empty(), |d| {
                d.child(
                    h_flex().id("cb-quick-commands").min_w_0().overflow_x_scroll().gap_1().children(
                        inline_commands.into_iter().map(|(i, command, picture)| {
                            let tip = SharedString::from(command.tooltip_text());
                            let label = command.button_label().map(str::to_owned);
                            let icon = if let Some(picture) = picture {
                                img(picture).size(px(18.)).object_fit(ObjectFit::Contain).flex_shrink_0().into_any_element()
                            } else {
                                Icon::new(L::SquareTerminal).size(icon::LG).into_any_element()
                            };
                            div()
                                .id(("cb-command", i))
                                .role(Role::Button)
                                .aria_label(tip.clone())
                                .h(px(theme::command_button_px()))
                                .max_w(px(160.))
                                .flex_shrink_0()
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .rounded(theme::RADIUS_SM)
                                .text_sm()
                                .tab_index(0)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .active(|s| s.bg(p.pressed))
                                .tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::text(&tip, cx), cx))
                                .when(label.is_none(), |d| d.w(command_width).justify_center())
                                .child(icon)
                                .children(label.map(|label| div().truncate().child(label)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let view = this.active_tab().read(cx);
                                    crate::quick_commands::run(command.clone(), view.current_dir(), view.selection_paths(), window, cx);
                                }))
                        }),
                    ),
                )
            })
            .when(!menu_commands.is_empty(), |d| {
                // (the same as the buttons above: the menu opens on this button's left edge, issue 1876)
                let spot = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
                let reported = spot.clone();
                d.child(
                    h_flex().id("cb-quick-menu")
                        .relative()
                        .role(Role::Button).aria_label(menu_name)
                        .h(px(theme::command_button_px())).px_2().gap_1().flex_shrink_0().items_center()
                        .rounded(theme::RADIUS_SM).tab_index(0).cursor_pointer()
                        .hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed))
                        .when(!popups_open, |d| d.tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::label(menu_name, cx), cx)))
                        .child(Icon::new(L::Layers).size(icon::MD))
                        .child(Icon::new(L::ChevronDown).size(icon::XS).text_color(p.text_secondary))
                        .child(canvas(move |b, _, _| reported.set(b), |_, _, _, _| ()).absolute().top_0().left_0().size_full())
                        .on_click(move |_ev, window, cx| {
                            let pos = bar_menu_pos(spot.get(), windows_theme);
                            crate::fluent_menu::show(Menu { quick: Vec::new(), items: menu_commands.clone() }, pos, window, cx);
                        }),
                )
            })
            .child(div().flex_1())
            .children(moved_right)
            // (it can be hidden like the other buttons: in the Photos layout every list is in groups, issue 4637)
            .when(has_groups && on("groups"), |d| {
                let tip = if all_folded { t!("Tüm grupları genişlet") } else { t!("Tüm grupları daralt") };
                d.child(
                    div()
                        .id("cb-groups")
                        .role(Role::Button)
                        .aria_label(tip)
                        .h(px(theme::command_button_px()))
                        .w(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::text(format!("{tip}  (Ctrl+Shift+G)"), cx), cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let tab = this.active_tab().clone();
                            tab.update(cx, |v, cx| v.toggle_all_groups(cx));
                        }))
                        .child(Icon::new(if all_folded { L::ChevronsUpDown } else { L::ChevronsDownUp }).size(icon::MD)),
                )
            })
            .children({
                // the right group in the user's order (issue 405); Sort and View stand in the left group of the Explorer look
                let order = crate::toolbar_layout::right_order(&cx.global::<crate::settings::Settings>().toolbar_right_order, windows_theme);
                let mut els: Vec<AnyElement> = Vec::new();
                for key in order {
                    let el: Option<AnyElement> = match key.as_str() {
                        "filter" => on("filter").then(|| {
                            toggle("cb-filter", L::ListFilter, t!("Filtrele"), filter_on, can_filter, crate::toolbar_layout::Look::Icon, cx, Self::toggle_filter_bar)
                                .into_any_element()
                        }),
                        "sort" => (!windows_theme && on("sort")).then(|| drop("cb-sort", L::ArrowUpDown, None, "Sırala ve gruplandır", can_organize, look("sort"), cx, |_, _| crate::ctx_menu::BarMenu::Sort).into_any_element()),
                        "view" => (!windows_theme && on("view")).then(|| {
                            drop("cb-view", L::LayoutGrid, None, "Görünüm", true, look("view"), cx, move |this, _| crate::ctx_menu::BarMenu::View { dual: this.tabs[this.active].right.is_some(), shelf: this.shelf_open }).into_any_element()
                        }),
                        // (the line before it stays with it, wherever it stands)
                        "preview" => on("preview").then(|| {
                            let button = toggle("cb-preview", L::PanelRight, t!("Önizleme bölmesi  (Alt+P)"), preview_open, true,
                                crate::toolbar_layout::Look::Icon, cx, |this, _, cx| this.toggle_preview(cx));
                            h_flex().child(sep()).child(button).into_any_element()
                        }),
                        _ => None,
                    };
                    els.extend(el);
                }
                els
            })
            // (Settings, when it is a button of its own, stands in the address row: issue 399)
            .into_any_element()
    }

    /// The command bar over the Recycle Bin page: what the bin does (restore, delete for good, empty it), how much it holds, the last
    /// command's answer, its search box and its settings. The page keeps no header of its own while this is up, so the bin's list starts
    /// where a folder's does and the page stops jumping when a tab goes between the two.
    fn render_bin_commandbar(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        // (Settings > Appearance > Toolbar buttons: the pictures' size)
        let icon_px = px(crate::toolbar_layout::icon_px(cx.global::<crate::settings::Settings>().toolbar_icon_size));
        let windows_icons = windows_theme || cx.global::<crate::settings::Settings>().toolbar_windows_icons;
        let accent_icons = cx.global::<crate::settings::Settings>().toolbar_accent_icons;
        let toolbar_icon = |icon: L| {
            #[cfg(target_os = "windows")]
            if windows_icons {
                if let Some(glyph) = crate::icons::windows_theme_icon_glyph(icon) {
                    return crate::icons::windows_theme_glyph(glyph, icon_px);
                }
            }
            Icon::new(icon).size(icon_px).into_any_element()
        };
        // (the bin's buttons always carry their word, as the page's own header had them: three of these names mean nothing as a picture
        // alone, and Settings would not say which settings it opens)
        let cmd = |id: &'static str, icon: L, tip: &'static str, enabled: bool| {
            // (the word is the tooltip's, without its key: "Kes  (Ctrl+X)" is "Kes")
            let word = crate::i18n::t_tip(tip).split("  ").next().unwrap_or_default().to_string();
            div()
                .id(id)
                // (the bin's buttons are read out like the folder bar's, whose words a screen reader names the same way)
                .role(Role::Button)
                .aria_label(accessible_name(&crate::i18n::t_tip(tip)))
                .h(px(theme::command_button_px()))
                .px_2()
                .gap_1p5()
                .text_sm()
                .flex_shrink_0()
                .flex()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_color(if enabled { p.text } else { p.text_tertiary })
                .tooltip(move |_, cx| crate::preview::clear_of_preview(rf_ui::tooltip::text(crate::i18n::t_tip(tip), cx), cx))
                .when(enabled, |d| d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)))
                .child(div().flex().when(accent_icons && enabled, |d| d.text_color(p.accent)).child(toolbar_icon(icon)))
                .child(div().whitespace_nowrap().child(word))
        };

        // the page is built on demand (this bar can be asked for before the tab has ever drawn the bin)
        let tab = self.active_tab().clone();
        let bin = tab.update(cx, |v, cx| v.bin_view(cx));
        let st = bin.read(cx).bar();
        // (the box lives in the page: it is made once and drawn here, so the search survives the bar and the page taking turns)
        let search = bin.update(cx, |v, cx| v.search_box(window, cx));
        let can_act = st.has_sel && !st.busy;
        let can_empty = !st.empty && !st.busy;
        let count = if st.loading {
            // (the bin is still being read: the count is what has been read so far)
            format!("{} · {}", t!("Yükleniyor…"), crate::i18n::items(st.count))
        } else if st.shown == st.count {
            format!("{} · {}", crate::i18n::items(st.count), rf_core::format::size(st.total))
        } else {
            format!("{} / {} · {}", st.shown, crate::i18n::items(st.count), rf_core::format::size(st.total))
        };
        let bar_border = self.bar_border(p, windows_theme);
        // under the bookmarks bar its line is the bar's top edge (two lines made the top a pixel thicker)
        let bookmarks_above = self.picker.is_none() && cx.global::<crate::settings::Settings>().bookmarks_bar;

        let accent_bar = cx.global::<crate::settings::Settings>().accent_commandbar;
        h_flex()
            .h(px(theme::command_bar_h(windows_theme)))
            .when(windows_theme, |d| d.bg(p.toolbar_bg))
            // the accent wash (Settings › Appearance › Theme), over the Explorer look's bar colour or over nothing
            .when(accent_bar, |d| d.bg(theme::wash(if windows_theme { p.toolbar_bg } else { gpui::transparent_black() }, p.accent, theme::accent_wash_amount(p))))
            .when(windows_theme, |d| d.px_1())
            .when(!windows_theme, |d| d.px_2())
            .gap_0p5()
            .items_center()
            .when(windows_theme && !bookmarks_above, |d| d.border_t_1())
            .border_b_1()
            .border_color(bar_border)
            .child(
                cmd("rb-restore", L::Undo2, "Geri yükle", can_act)
                    .when(can_act, |b| b.on_click(cx.listener(|this, _, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.bin_view(cx)).update(cx, |v, cx| v.restore_selected(cx));
                    }))),
            )
            .child(
                cmd("rb-delete", L::TrashOff, "Kalıcı olarak sil", can_act)
                    .when(can_act, |b| b.on_click(cx.listener(|this, _, window, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.bin_view(cx)).update(cx, |v, cx| v.delete_selected(window, cx));
                    }))),
            )
            .child(
                // (a greyed button takes no click: an empty bin asked whether to empty it, issue 409)
                cmd("rb-empty", L::Trash, "Kutuyu boşalt", can_empty)
                    .when(can_empty, |b| b.on_click(cx.listener(|this, _, window, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.bin_view(cx)).update(cx, |v, window_cx| v.empty_bin(window, window_cx));
                    }))),
            )
            .child(div().w(px(1.)).h(px(20.)).mx_1().flex_shrink_0().bg(p.divider))
            .child(div().text_xs().min_w_0().truncate().text_color(p.text_secondary).child(count))
            .children(st.status.as_ref().map(|(s, problem)| {
                div().text_xs().min_w_0().ml_2().truncate().text_color(if *problem { p.danger } else { p.text_secondary }).child(s.clone())
            }))
            .child(div().flex_1())
            .child(crate::text_menu::bin_search(&search, p))
            .child(
                cmd("rb-settings", L::Settings, "Geri Dönüşüm Kutusu ayarları", true)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.bin_view(cx)).update(cx, |v, cx| v.open_settings(window, cx));
                    })),
            )
            .into_any_element()
    }

    fn render_breadcrumb(&mut self, loc: &Location, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let drop_bg = p.selection;
        // (the row fills the box; its own width, measured as it is laid out, is the room the segments have)
        let room = self.crumb_room.clone();
        let mut row = h_flex().flex_1().min_w_0().relative().gap_0p5().items_center().text_sm().overflow_hidden().child(
            canvas(
                move |bounds, window, _| {
                    let w = f32::from(bounds.size.width);
                    if (room.get() - w).abs() > 1.0 {
                        room.set(w);
                        window.refresh();
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .size_full(),
        );
        let crumbs: Vec<(String, Location)> = match loc {
            Location::Path(path) | Location::Search { root: path, .. } => breadcrumbs(path, cx.global::<crate::settings::Settings>().address_real_names),
            // the shell's own name for the folder (the location may carry none)
            Location::Shell { .. } => {
                let tab = self.active_tab().read(cx);
                let mut crumbs: Vec<(String, Location)> = tab
                    .shell_trail
                    .iter()
                    .map(|(name, parsing)| (name.clone(), Location::Shell { parsing: parsing.clone(), name: name.clone() }))
                    .collect();
                crumbs.push((tab.title(cx), loc.clone()));
                crumbs
            }
            Location::DiskUsage(path) => vec![(crate::disk_usage::title(path), loc.clone())],
            // the tag's own name, as the tab says it ("Tag: Red"), not the bare word (a Discord report: the address bar said "Tag")
            Location::Tag(_) => vec![(self.active_tab().read(cx).title(cx), loc.clone())],
            other => vec![(crate::i18n::td(&other.title()), other.clone())],
        };
        // Too long for the address box: hide leading segments after the drive behind "…"
        // (the current folder must stay visible). Each name is measured as it is drawn: counting
        // letters at one width let wide letters through at half their size and the last folder
        // was cut (issue 895).
        let measured = self.crumb_room.get();
        let budget = if measured > 0. { measured } else { self.viewport_w - 260. - 4. * 36. - 9. * 36. - 90. };
        let sm = px(f32::from(window.rem_size()) * 0.875);
        let font = window.text_style().font();
        let ts = window.text_system();
        let est = |l: &str| {
            let run = TextRun { len: l.len(), font: font.clone(), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            crumb_width(f32::from(ts.layout_line(l, sm, &[run], None).width))
        };
        let mut crumbs = crumbs;
        let mut hidden: Option<Location> = None;
        while crumbs.len() > 2 && crumbs.iter().map(|(l, _)| est(l)).sum::<f32>() + 60. > budget {
            let (_, loc) = crumbs.remove(1);
            hidden = Some(loc);
        }
        let n = crumbs.len();
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let home_icon = div()
            .id("crumb-home")
            .role(Role::Button)
            .aria_label(crate::i18n::td(&Location::Home.title()).to_string())
            // every part of the path is as tall as the row's text parts, so the whole of what lights up can be clicked
            .h(px(CRUMB_H))
            .flex()
            .items_center()
            .px_1()
            .rounded(theme::RADIUS_SM)
            .hover(|s| s.bg(p.hover))
            .child(if windows_theme {
                crate::icons::windows_home_icon(icon::SM)
            } else {
                Icon::new(L::House).size(icon::SM).text_color(p.text_secondary).into_any_element()
            })
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.navigate(Location::Home, window, cx);
            }));
        row = row.child(home_icon);
        let chevron = |id: (&'static str, usize), dir: Option<PathBuf>, p: &Palette, cx: &mut Context<Self>| {
            let cloud = loc.cloud_address().is_some();
            div()
                .id(id)
                .h(px(CRUMB_H))
                .flex()
                .items_center()
                .px_0p5()
                .rounded(theme::RADIUS_SM)
                .hover(|s| s.bg(p.hover))
                .child(Icon::new(L::ChevronRight).size(icon::XS).text_color(p.text_tertiary))
                .on_hover({
                    let dir = dir.clone();
                    cx.listener(move |this, hovered: &bool, window, cx| {
                        if *hovered && !cloud {
                            this.crumb_hovered(dir.clone(), window, cx);
                        }
                    })
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if !cloud {
                        this.crumb_menu(dir.clone(), window, cx);
                    }
                }))
        };
        let mut prev_dir: Option<PathBuf> = None;
        let last_dir = crumbs.last().and_then(|(_, t)| t.path().map(Path::to_path_buf));
        for (i, (label, target)) in crumbs.into_iter().enumerate() {
            if i == 1 {
                if let Some(h) = hidden.clone() {
                    // "…" stands for the hidden segments and opens the deepest of them
                    row = row.child(chevron(("crumb-chev-h", 0), prev_dir.clone(), p, cx));
                    prev_dir = h.path().map(Path::to_path_buf);
                    row = row.child(
                        div()
                            .id("crumb-ellipsis")
                            .h(px(CRUMB_H))
                            .flex()
                            .items_center()
                            .px_1p5()
                            .rounded(theme::RADIUS_SM)
                            .text_color(p.text_secondary)
                            .hover(|s| s.bg(p.hover).text_color(p.text))
                            .child("…")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.navigate(h.clone(), window, cx);
                            })),
                    );
                }
            }
            row = row.child(chevron(("crumb-chev", i), prev_dir.clone(), p, cx));
            prev_dir = target.path().map(Path::to_path_buf);
            let last = i + 1 == n;
            row = row.child(
                div()
                    .id(("crumb", i))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .h(px(CRUMB_H))
                    .flex()
                    .items_center()
                    .px_1p5()
                    .rounded(theme::RADIUS_SM)
                    .whitespace_nowrap()
                    .when(last, |d| d.font_weight(FontWeight::MEDIUM))
                    .when(!last, |d| d.text_color(p.text_secondary))
                    .hover(|s| s.bg(p.hover).text_color(p.text))
                    .child(crate::rtl::display_text(&label))
                    .when_some(target.path().map(Path::to_path_buf), |d, dir| {
                        let (cue_dir, accent) = (dir.clone(), p.accent);
                        let slot = crate::spring_load::Slot::Crumb(cx.entity().entity_id(), i);
                        d.drag_over::<ExternalPaths>(move |s, _, _, cx| s.bg(crate::spring_load::cue(slot, &cue_dir, drop_bg, accent, cx)))
                            .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                            // files held over a folder of the path open it, as a click does (#1728); the one shown is open already
                            .when(target != *loc, |d| {
                                let (ws, to, spring_dir) = (cx.entity().downgrade(), target.clone(), dir.clone());
                                d.on_drag_move::<ExternalPaths>(move |ev, window, cx| {
                                    let (ws, to) = (ws.clone(), to.clone());
                                    let open = move |window: &mut Window, cx: &mut App| {
                                        let _ = ws.update(cx, |ws, cx| ws.go_by_crumb(to.clone(), window, cx));
                                    };
                                    crate::spring_load::hover(slot, &spring_dir, ev, ev.bounds.contains(&ev.event.position), window, cx, &open);
                                })
                            })
                            .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
                    })
                    // a folder of the path is a place like the sidebar's: the middle button opens it in a tab of its own and the
                    // right one shows the same menu (issue 331)
                    .when_some(target.path().map(Path::to_path_buf), |d, dir| {
                        d.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.sidebar_menu(dir.clone(), window, cx);
                            }),
                        )
                    })
                    .on_mouse_down(MouseButton::Middle, {
                        let target = target.clone();
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_tab_as_set(target.clone(), ev.modifiers.shift, window, cx);
                        })
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.go_by_crumb(target.clone(), window, cx);
                    })),
            );
        }
        if let Some(d) = last_dir {
            row = row.child(chevron(("crumb-chev", 999), Some(d), p, cx));
        }
        row
    }

    /// The eject button of a drive's row: removed the way Explorer removes it (the shell's verb, on the shell thread); a drive that
    /// is still there afterwards has files open on it, and is told so. Refused, the user may force-stop the USB drive instead
    /// (#3065): the drive leaves the active list and stays in the sidebar greyed with a Reconnect button. The sidebar reads the
    /// drives again either way.
    pub(crate) fn eject_drive(&mut self, letter: char, window: &mut Window, cx: &mut Context<Self>) {
        let places = self.places.clone();
        cx.spawn_in(window, async move |_, cx| {
            // every window lets go of the drive first (panes on it go Home, their watchers stop), as when Windows asks: the shell's
            // own question to us comes back from the eject's thread, and a drive that had just opened in a tab was still held
            // (issue 622: "Rusty Files reports that the drive is in use", while Explorer's eject worked)
            let _ = cx.update(|_, cx| release_drive(letter, cx));
            let done = cx
                .background_executor()
                .spawn(async move {
                    let r = rf_win::sta::call(std::time::Duration::from_secs(30), move || rf_win::volume::eject(letter).map_err(|e| e.to_string()));
                    // Windows takes the drive away a moment after it says yes: looked at at once, an eject that worked was reported as
                    // "in use" (issue 622's log: "could not be removed safely: Some(Ok(())) (still there: true)")
                    let root = format!("{letter}:\\");
                    let mut still = std::path::Path::new(&root).exists();
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
                    while still && matches!(r, Some(Ok(()))) && std::time::Instant::now() < until {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        still = std::path::Path::new(&root).exists();
                    }
                    (r, still)
                })
                .await;
            // the label the drive had before the refresh takes it away, for its disconnected row
            let asked = cx.update(|window, cx| -> Option<(futures::channel::oneshot::Receiver<usize>, String)> {
                let label = places
                    .read(cx)
                    .drives
                    .iter()
                    .find(|d| d.letter.eq_ignore_ascii_case(&letter))
                    .map(|d| d.label.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| {
                        if std::env::var_os("RUSTYFILES_EJECT_FAKE").is_some() {
                            "DENEME".to_string()
                        } else {
                            crate::i18n::t("USB Sürücü").to_string()
                        }
                    });
                places.update(cx, |pl, cx| pl.refresh(cx));
                let (r, still) = done;
                if matches!(r, Some(Ok(()))) && !still {
                    return None;
                }
                log::warn!("sidebar: {letter}: could not be removed safely: {r:?} (still there: {still})");
                crate::log_drive_holders(letter);
                // (what Windows said about the refusal, when it said something: who holds the disk)
                let why = match &r {
                    Some(Err(e)) => format!("\n{e}"),
                    _ => String::new(),
                };
                let message = format!(
                    "{}{why}\n\n{}",
                    crate::i18n::t("Kullanımda: açık dosyaları kapatıp yeniden deneyin"),
                    crate::i18n::t("Bu aygıt kullanımda. Zorla durdurmak kaydedilmemiş verileri kaybettirebilir.")
                );
                // Cancel is the last button and the explicit default: Enter and Escape leave the drive alone
                let labels = vec![
                    (crate::i18n::t("Zorla durdur").into(), crate::prompt::Kind::Danger),
                    (crate::i18n::t("İptal").into(), crate::prompt::Kind::Normal),
                ];
                let rx = crate::prompt::pick_rich_with_default(crate::i18n::t("Güvenle çıkar"), message, None, labels, 1, window, cx);
                Some((rx, label))
            });
            let Ok(Some((rx, label))) = asked else { return };
            if rx.await.unwrap_or(1) != 0 {
                return;
            }
            let done = cx.background_executor().spawn(async move { crate::admin_helper::usb_stop(letter) }).await;
            let _ = cx.update(|window, cx| match done {
                Ok(device_id) => {
                    log::info!("sidebar: {letter}: force-stopped USB device ({device_id})");
                    crate::stopped_drives::add(
                        crate::stopped_drives::StoppedDrive { letter: letter.to_ascii_uppercase(), label, device_id },
                        cx,
                    );
                    places.update(cx, |pl, cx| pl.refresh(cx));
                }
                Err(e) => {
                    log::warn!("sidebar: {letter}: force stop failed: {e}");
                    if !e.is_empty() {
                        crate::prompt::notice(crate::i18n::t("Güvenle çıkar"), e, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// The Reconnect button of a disconnected USB drive's row (#3065): enables the stopped USB device again through the
    /// administrator helper, then removes its greyed row and refreshes the drives.
    pub(crate) fn reconnect_drive(&mut self, letter: char, device_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if crate::stopped_drives::busy(cx).is_some() {
            return;
        }
        let places = self.places.clone();
        let letter = letter.to_ascii_uppercase();
        cx.spawn_in(window, async move |_, cx| {
            let _ = cx.update(|_, cx| crate::stopped_drives::set_busy(Some(letter), cx));
            let done = cx.background_executor().spawn(async move { crate::admin_helper::usb_resume(&device_id) }).await;
            let _ = cx.update(|window, cx| {
                crate::stopped_drives::set_busy(None, cx);
                match done {
                    Ok(()) => {
                        log::info!("sidebar: {letter}: reconnected the USB device");
                        crate::stopped_drives::remove(letter, cx);
                        places.update(cx, |pl, cx| pl.refresh(cx));
                    }
                    Err(e) => {
                        log::warn!("sidebar: {letter}: reconnect failed: {e}");
                        if !e.is_empty() {
                        crate::prompt::notice(crate::i18n::t("Bağlantı kesildi"), e, window, cx);
                    }
                    }
                }
            });
        })
        .detach();
    }

    fn sidebar_item(
        &self,
        id: ElementId,
        icon: L,
        icon_color: Hsla,
        label: String,
        target: Location,
        active: bool,
        pin_indicator: bool,
        extra: Option<AnyElement>,
        p: &Palette,
        cx: &mut Context<Self>,
        theme_names: &'static [&'static str],
    ) -> impl IntoElement + use<> {
        self.sidebar_item_with_shell_icon(id, icon, icon_color, label, target, active, pin_indicator, extra, p, cx, theme_names, None)
    }

    /// A tab's folder in the chosen freedesktop pack, looked up as a sidebar row's is; `None` keeps the tab's usual picture
    /// (no pack, no picture in it, or a drive's root, which would otherwise get the plain folder).
    fn tab_pack_icon(&self, dir: Option<&Path>, cx: &mut Context<Self>) -> Option<std::sync::Arc<gpui::RenderImage>> {
        if !matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop) {
            return None;
        }
        let path = dir.filter(|p| p.parent().is_some() && should_probe_sidebar_path(p))?;
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let e = rf_core::Entry::new(&name, rf_core::EntryKind::Dir, 0, 0, 0, 0x10 | 0x1);
        let mut names = crate::icon_theme::special_folder_names(path).to_vec();
        names.extend_from_slice(crate::icon_theme::FOLDER_NAMES);
        match self.images.update(cx, |c, cx| c.themed_or_native_picture(parent, &e, &names, crate::image_cache::ICON_PX, true, cx)) {
            crate::image_cache::PackPicture::Ready(im) => Some(im),
            _ => None,
        }
    }

    /// [`sidebar_item`](Self::sidebar_item) whose picture in the Windows look is the one of `shell_icon` (a name the shell takes)
    /// instead of the target's: the user folders section gives their "This PC" items, a cloud folder its navigation-pane item. Only
    /// there: a pinned folder keeps the picture of its path, which is the one a user sets in its Properties (the "This PC" item does
    /// not show that one).
    fn sidebar_item_with_shell_icon(
        &self,
        id: ElementId,
        icon: L,
        icon_color: Hsla,
        label: String,
        target: Location,
        active: bool,
        pin_indicator: bool,
        extra: Option<AnyElement>,
        p: &Palette,
        cx: &mut Context<Self>,
        theme_names: &'static [&'static str],
        shell_icon: Option<&str>,
    ) -> impl IntoElement + use<> {
        let target2 = target.clone();
        let target3 = target.clone();
        let spring_to = target.clone();
        let drop_dir = target.path().map(Path::to_path_buf);
        let drop_bg = p.selection;
        let drop_border = p.accent;
        // on the rail only the icon; hovering the rail opens the full sidebar over the content
        let rail = self.sidebar_rail;
        // a pinned place takes dragged folders at its top or bottom edge as new pins there (a line shows where)
        let pin_row = pin_indicator && !rail;
        let insert_here = drop_dir.as_ref().filter(|_| pin_row).and_then(|dir| {
            let at_edge = self.pin_insert.as_ref().filter(|(p, _)| p == dir).map(|(_, after)| *after);
            // (folders over the Pinned heading go before the first pin: its top line)
            at_edge.or_else(|| self.pin_header_drop.as_ref().filter(|p| *p == dir).map(|_| false))
        });
        let metrics = crate::settings::explorer_metrics();
        let icon_px = if rail { 18. } else { 16. };
        let req_px = crate::image_cache::ICON_PX;
        let themed = if !matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop) {
            None
        } else if let Some(path) = target.path().filter(|p| should_probe_sidebar_path(p)) {
            let dir = path.parent().unwrap_or_else(|| std::path::Path::new(""));
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let folder = theme_names == crate::icon_theme::FOLDER_NAMES;
            let kind = if folder { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
            let e = rf_core::Entry::new(&name, kind, 0, 0, 0, if folder { 0x10 | 0x1 } else { 0x20 });
            let mut names: Vec<&'static str> = if folder {
                crate::icon_theme::special_folder_names(path).to_vec()
            } else if theme_names.is_empty() {
                crate::icon_theme::special_folder_names(path).to_vec()
            } else {
                theme_names.to_vec()
            };
            if folder {
                names.extend_from_slice(crate::icon_theme::FOLDER_NAMES);
            }
            match self.images.update(cx, |c, cx| c.themed_or_native_picture(dir, &e, &names, req_px, false, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else if !theme_names.is_empty() {
            let pack = crate::settings::icon_theme_pack();
            match self.images.update(cx, |c, cx| c.pack_picture_for_names(&pack, theme_names, req_px, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else {
            None
        };
        // Over glass the selected row is a lens the engine draws behind the scene: no fill and no accent bar, but a probe that reports
        // the row's place on every paint (a scroll or a resize moves the lens with it). Two rows can be "selected" at once (a folder
        // that is pinned and also a library): the first gets the lens, the other keeps the Fluent selection.
        let lens_key = (active && self.sidebar_lens && !self.sidebar_lens_claimed.replace(true)).then(|| crate::glass::key_of(&target));
        let fluent = active && lens_key.is_none();
        // drives look alike as bare icons: on the rail their letter sits in the icon's corner
        let letter = target3.path().filter(|_| rail).and_then(|p| {
            let s = p.to_str()?;
            let b = s.as_bytes();
            (b.len() <= 3 && b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()).then(|| (b[0] as char).to_ascii_uppercase())
        });
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let (compact, medium, extra_compact, text_percent) = {
            let s = cx.global::<crate::settings::Settings>();
            (s.sidebar_compact || s.sidebar_extra_compact, s.sidebar_medium && !s.sidebar_compact && !s.sidebar_extra_compact, s.sidebar_extra_compact, s.sidebar_text_percent)
        };
        // the sidebar's own text size as a scale (1 when it follows the window's), for the text and the pin button beside it
        let text_scale = if text_percent == 0 { 1. } else { f32::from(text_percent.clamp(75, 125)) / 100. };
        // (Explorer's measures: its navigation pane's rows 32 px apart; 8 px less in a compact sidebar)
        let row_h = sidebar_row_height(if metrics && !rail { 32. } else if windows_theme || rail { 36. } else { 32. }, compact, medium, extra_compact);
        let pin_target = if pin_indicator && !rail && windows_theme && (target.path().is_some() || matches!(target, Location::RecycleBin)) {
            Some(target.clone())
        } else {
            None
        };
        // the pin button: 28 px, 24 with Explorer's measures (so that the row stays 32 px), with the sidebar's text size, never
        // taller than the row's room inside its padding (4 px a side, 2 px in a compact row, where its hover touched the row's edges;
        // a larger button made its row taller than the others), and as far from the row's right edge as from its top and bottom (it
        // stood 8 px in). Even sizes keep the button and its icon on whole pixels when they are centred (odd ones landed on half
        // pixels and looked shifted).
        let even = |v: f32| (v / 2.).round() * 2.;
        let pin_box = even(if metrics { 24. } else { 28. } * text_scale).min(row_h - if compact { 4. } else if medium { 6. } else { 8. });
        let pin_gap = (row_h - pin_box) / 2.;
        let pin_icon = even(16. * text_scale).min(if extra_compact { pin_box } else { f32::INFINITY });
        let pin_at_edge = pin_target.is_some();
        let pin_label = label.clone();
        let pin_id = id.clone();
        // a USB stick's or a disc's row: "Güvenle çıkar" at its end, as in Explorer's navigation pane
        let eject_letter = if rail {
            None
        } else {
            target.path().and_then(|path| {
                self.places
                    .read(cx)
                    .drives
                    .iter()
                    .find(|d| d.root == path && (matches!(d.kind, rf_win::DriveKind::Removable | rf_win::DriveKind::Optical) || d.external))
                    .map(|d| d.letter)
            })
        };
        let eject_id = id.clone();
        let eject_hover = p.pressed;
        // Windows' own pictures: the Explorer look's, or the other look's with its switch on (issue 1211)
        let windows_icons = windows_theme || cx.global::<crate::settings::Settings>().sidebar_windows_icons;
        let windows_home = windows_icons && matches!(&target, Location::Home);
        let recycle_icon_watch = windows_icons && matches!(&target, Location::RecycleBin);
        let shell_icon = if windows_icons {
            let icon_px = if rail { 18 } else { 16 };
            match &target {
                Location::Home => None,
                Location::RecycleBin => {
                    let state = crate::places::recycle_icon_state(self.places.read(cx).recycle_full);
                    self.images.update(cx, |images, cx| {
                        images.shell_icon_state_ui("::{645ff040-5081-101b-9f08-00aa002f954e}", icon_px, state, cx)
                    })
                }
                _ => {
                    let parsing = shell_icon
                        .map(str::to_string)
                        .or_else(|| target.path().filter(|p| should_probe_sidebar_path(p)).map(|path| path.to_string_lossy().into_owned()))
                        .or_else(|| match &target {
                            Location::Shell { parsing, .. } => Some(parsing.clone()),
                            _ => None,
                        });
                    parsing.and_then(|path| {
                        self.images.update(cx, |images, cx| {
                            images.shell_icon_ui(&path, icon_px, cx)
                        })
                    })
                }
            }
        } else if themed.is_none() && theme_names == crate::icon_theme::FOLDER_NAMES {
            let icon_px = if rail { 18 } else { 16 };
            target.path().and_then(|path| {
                self.images.update(cx, |images, cx| images.custom_folder_icon_ui(path, icon_px, cx))
            })
        } else {
            None
        };
        let tag_dot = target3.path().filter(|p| p.parent().is_some()).and_then(|p| crate::tags::first_color(p, cx));
        // the row's place among the places for the keyboard (Settings → "tab_focus_cycle"), and its ring when the keyboard is on it
        let kb_ix = {
            let mut rows = self.sidebar_kb_rows.borrow_mut();
            rows.push(target.clone());
            rows.len() - 1
        };
        let kb_ringed = self.sidebar_kb_ring == Some(kb_ix);
        h_flex()
            .id(id)
            // (a place the screen reader reads by its name, the open one selected)
            .role(Role::ListItem)
            .aria_label(label.clone())
            .aria_selected(active)
            // A row of the scrolling sidebar never shrinks: squeezed to its least height, a drive's second line ran into the next row.
            .flex_shrink_0()
            .min_h(px(row_h))
            .when(windows_theme, |d| d.pl(if rail { px(8.) } else { px(24.) }).pr(if pin_at_edge { px(pin_gap) } else { px(8.) }))
            .when(!windows_theme, |d| d.px_2())
            .when(!compact && !medium, |d| d.py_1())
            .when(medium, |d| d.py(px(2.)))
            .gap(if windows_theme { px(4.) } else { px(8.) })
            .items_center()
            .when(rail, |d| d.justify_center())
            .rounded(if self.sidebar_lens { crate::glass::row_radius(32.) } else { theme::RADIUS_SM })
            .map(|d| if metrics { d.text_size(px(12.)) } else { d.text_sm() })
            // the sidebar's own text size (Settings > Appearance), as a share of the usual: 12 px with Explorer's measures, otherwise
            // `text_sm`'s 14 px on 20 px lines
            .when(text_percent != 0, |d| {
                if metrics { d.text_size(px(12. * text_scale)) } else { d.text_size(px(14. * text_scale)).line_height(px((20. * text_scale).round())) }
            })
            .relative()
            .when(fluent, |d| d.bg(p.selection).child(theme::selection_pill(p)))
            .when(kb_ringed, |d| d.child(div().absolute().inset_0().rounded(theme::RADIUS_SM).border_2().border_color(p.accent)))
            // while the row moves (the sidebar scrolls) the scene paints the pill itself: the engine's lens would trail the row
            .when(lens_key.is_some() && crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_SIDEBAR) != crate::glass::LensPhase::Rest, |d| {
                d.child(crate::glass::lens_stand_in(p.dark, if extra_compact { row_h } else { 32. }))
            })
            .when_some(lens_key, |d, key| d.child(crate::glass::lens_probe(crate::glass::SLOT_SIDEBAR, key)))
            .when(!active, |d| d.hover(|s| s.bg(p.hover)))
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(match themed {
                        // an animated pack icon plays only with an element id (scoped to this row's id)
                        Some(picture) if picture.frame_count() > 1 => img(picture).size(px(icon_px)).object_fit(ObjectFit::Contain).flex_shrink_0().id("anim-icon").into_any_element(),
                        Some(picture) => img(picture).size(px(icon_px)).object_fit(ObjectFit::Contain).flex_shrink_0().into_any_element(),
                        None => match shell_icon {
                            Some(image) => img(image).size(px(icon_px)).into_any_element(),
                            None if windows_home => crate::icons::windows_home_icon(px(icon_px)),
                            None => Icon::new(icon).size(px(icon_px)).text_color(icon_color).into_any_element(),
                        },
                    })
                    .when_some(tag_dot, |d, c| d.child(crate::tags::corner_dot(c, p.card_bg)))
                    .when_some(letter, |d, l| {
                        d.child(
                            div()
                                .absolute()
                                .right(px(-9.))
                                .bottom(px(-7.))
                                .min_w(px(15.))
                                .h(px(15.))
                                .px(px(2.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .bg(p.sidebar_bg)
                                .border_1()
                                .border_color(p.border)
                                .text_size(px(11.))
                                .line_height(px(13.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text)
                                .child(l.to_string()),
                        )
                    }),
            )
            .when(!rail, |d| {
                d.child(
                    v_flex()
                        .flex_1()
                        .overflow_hidden()
                        // (room for the eject button, which stands over the name's line so the drive's bar keeps its full width)
                        .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().when(eject_letter.is_some(), |d| d.pr(px(22.))).child(label))
                        .children(extra),
                )
            })
            .when_some(pin_target, |d, location| {
                let pin_title = pin_label.clone();
                d.child(
                    div()
                        .id((pin_id.clone(), "unpin"))
                        .size(px(pin_box))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if let Some(path) = location.path() {
                                this.confirm_unpin(path.to_path_buf(), pin_title.clone(), window, cx);
                            } else if matches!(location, Location::RecycleBin) {
                                crate::settings::update(cx, |s| s.sidebar_recycle_place = crate::settings::SidebarRecyclePlace::Bottom);
                            }
                        }))
                        .child(
                            Icon::new(L::Pin)
                                .size(px(pin_icon))
                                .text_color(p.text_tertiary)
                                .rotate(radians(-0.35)),
                        ),
                )
            })
            .when_some(eject_letter, |d, letter| {
                d.child(
                    div()
                        .id((eject_id.clone(), "eject"))
                        .absolute()
                        .right(px(if windows_theme { 8. } else { 6. }))
                        .top(px(if extra_compact { 0. } else { 4. }))
                        .size(px(if extra_compact { row_h.min(24.) } else { 24. }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(move |s| s.bg(eject_hover))
                        .tooltip(|_, cx| rf_ui::tooltip::label(crate::i18n::t("Güvenle çıkar"), cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.eject_drive(letter, window, cx);
                        }))
                        .child(Icon::new(L::Eject).size(icon::SM).text_color(p.text_tertiary)),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(target.clone(), window, cx)))
            .when(recycle_icon_watch, |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.places.update(cx, |places, cx| places.set_recycle_icon_hovered(*hovered, cx));
                }))
            })
            .when_some(target3.path().map(Path::to_path_buf), |d, path| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.sidebar_menu(path.clone(), window, cx);
                    }),
                )
            })
            .when(matches!(target3, Location::Downloads), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.hd_menu(window, cx);
                    }),
                )
            })
            .when(matches!(target3, Location::RecycleBin), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.recycle_menu(window, cx);
                    }),
                )
            })
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    // Home and the Recycle Bin that are open already: their tab comes forward, no second one (issue 300)
                    if matches!(target2, Location::Home | Location::RecycleBin)
                        && let Some(ix) = this.tab_showing(&target2, cx)
                    {
                        this.activate(ix, window, cx);
                        return;
                    }
                    this.open_tab_as_set(target2.clone(), ev.modifiers.shift, window, cx);
                }),
            )
            .when_some(drop_dir, |d, dir| {
                let row = dir.clone();
                let cue_dir = dir.clone();
                let spring_dir = dir.clone();
                let slot = crate::spring_load::Slot::Sidebar(cx.entity().entity_id(), kb_ix);
                let is_open = self.active_tab().read(cx).location().path().is_some_and(|cur| crate::spring_load::same_path(cur, &dir));
                // (at a pin's edge the row is not the drop's target: no highlight, the line says where the pin goes)
                d.drag_over::<ExternalPaths>(move |s, _, _, cx| if insert_here.is_some() { s } else { s.bg(crate::spring_load::cue(slot, &cue_dir, drop_bg, drop_border, cx)).border_1().border_color(drop_border) })
                    .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                    // files held over a place (a pinned folder, a drive, a folder of the list of places) open it in the tab in front
                    .on_drag_move::<ExternalPaths>({
                        let ws = cx.entity().downgrade();
                        move |ev, window, cx| {
                            let open = {
                                let (ws, to) = (ws.clone(), spring_to.clone());
                                move |window: &mut Window, cx: &mut App| {
                                    let _ = ws.update(cx, |ws, cx| ws.navigate(to.clone(), window, cx));
                                }
                            };
                            let inside = ev.bounds.contains(&ev.event.position) && !is_open && insert_here.is_none();
                            crate::spring_load::hover(slot, &spring_dir, ev, inside, window, cx, &open);
                        }
                    })
                    .when(pin_row, |d| {
                        d.on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, _, cx| this.pin_insert_over(&row, ev, cx)))
                    })
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| match this.pin_insert.take() {
                        Some((at, after)) if at == dir => this.pin_dropped_at(paths, &at, after, cx),
                        _ => drop_files(paths, dir.clone(), cx),
                    }))
            })
            .when_some(insert_here, |d, after| {
                d.child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .right(px(8.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(drop_border)
                        .when(after, |d| d.bottom(px(-2.)))
                        .when(!after, |d| d.top(px(-2.))),
                )
            })
            // files dropped on the Recycle Bin go into it, as on macOS' Trash and Explorer's own bin (issue 232). The log line
            // is for issue 1936: the drop was taken and nothing happened, with no trace of whether this handler ran.
            .when(matches!(target3, Location::RecycleBin), |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_1().border_color(drop_border))
                    .on_drag_move::<ExternalPaths>(|ev, _, _| {
                        if ev.bounds.contains(&ev.event.position) {
                            gpui_platform_windows::dnd_hint::set(gpui_platform_windows::dnd_hint::MOVE);
                        }
                    })
                    .on_drop(|paths: &ExternalPaths, _, cx| {
                        let items = recycle_drop_items(paths.paths());
                        log::info!("sidebar: {} item(s) dropped on the Recycle Bin", items.len());
                        if !items.is_empty() {
                            crate::status_center::delete(cx, items, false);
                        }
                    })
            })
    }

    fn pinned_recycle_item(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let len = self.places.read(cx).pinned.len();
        let position = cx.global::<crate::settings::Settings>().recycle_pin_position.unwrap_or(len).min(len);
        let active = self.active_tab().read(cx).location() == &Location::RecycleBin;
        let accent = p.accent;
        // in the accent like the other pinned items, instead of the muted grey used beside Settings at the bottom
        let item = self.sidebar_item(
            "sb-recycle".into(), L::Trash, p.accent, t!("Geri Dönüşüm Kutusu").into(),
            Location::RecycleBin, active, true, None, p, cx, &["user-trash"],
        );
        div().id("sb-recycle-pin-wrap").flex_shrink_0()
            .on_drag(RecyclePinDrag { ix: position }, |d, _, _, cx| cx.new(|_| d.clone()))
            .drag_over::<PinDrag>(move |s, d, _, _| {
                if d.ix < position { s.border_b_2().border_color(accent) } else { s.border_t_2().border_color(accent) }
            })
            .on_drop(cx.listener(|this, d: &PinDrag, _, cx| this.move_sidebar_pin(Some(&d.path), None, cx)))
            .child(item)
    }

    #[cfg(windows)]
    fn cloud_accounts(&self, accounts: crate::hyperdrive::Accounts, p: &Palette, row_h: f32, cx: &Context<Self>) -> Option<AnyElement> {
        use crate::hyperdrive::Accounts;
        use rf_core::hyperdrive::CloudPath;
        let label = match &accounts {
            Accounts::Hidden => return None,
            Accounts::Loading => t!("hyperdrive hesapları yükleniyor…"),
            Accounts::Failed => t!("hyperdrive hesapları okunamadı"),
            Accounts::Ready(names) if names.is_empty() => t!("hyperdrive hesabı yok"),
            Accounts::Ready(_) => t!("hyperdrive hesapları"),
        };
        let rail = self.sidebar_rail;
        let s = cx.global::<crate::settings::Settings>();
        let explorer = s.windows_file_explorer_theme;
        let scale = if s.sidebar_text_percent == 0 { 1. } else { f32::from(s.sidebar_text_percent.clamp(75, 125)) / 100. };
        let size = if crate::settings::explorer_metrics() { 12. } else { 14. };
        let row = || h_flex().flex_shrink_0().min_h(px(row_h)).items_center()
            .when(rail, |d| d.justify_center())
            .when(explorer && !rail, |d| d.pl(px(24.)).pr(px(8.)))
            .when(!explorer || rail, |d| d.px_2())
            .gap(if explorer { px(4.) } else { px(8.) });
        let text = || div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis();
        let loading = matches!(accounts, Accounts::Loading);
        let tip = match &accounts {
            Accounts::Failed => format!("{label} · {}", t!("Yeniden dene")),
            Accounts::Ready(names) if names.is_empty() => format!("{label} · {}", t!("hyperdrive hesaplarını yenile")),
            Accounts::Ready(_) => t!("hyperdrive hesaplarını yenile").to_string(),
            _ => label.to_string(),
        };
        let mut list = v_flex().flex_shrink_0().child(
            row().id("sb-hyperdrive-refresh").text_color(p.text_secondary).text_size(px(12. * scale))
                .aria_label(tip.clone())
                .tooltip(move |_, cx| rf_ui::tooltip::text(tip.clone(), cx))
                .when(!loading, |d| d.role(Role::Button).rounded(theme::RADIUS_SM).cursor_pointer()
                    .hover(|s| s.bg(p.hover)).on_click(|_, _, cx| crate::hyperdrive::refresh(true, cx)))
                .when(!rail, |d| d.child(text().child(label)))
                .child(Icon::new(if loading { L::LoaderCircle } else { L::RefreshCw }).size(px(16.))),
        );
        // The regular place row also accepts drops and offers Windows shell actions.
        let extra = crate::hyperdrive::mount::extra_rows(&accounts);
        let names: &[String] = match &accounts { Accounts::Ready(names) => names, _ => &[] };
        if matches!(accounts, Accounts::Ready(_)) {
            let add = t!("hyperdrive hesabı ekle");
            list = list.child(
                row().id("sb-hyperdrive-add").role(Role::Button).aria_label(add)
                    .tooltip(move |_, cx| rf_ui::tooltip::text(add, cx))
                    .rounded(theme::RADIUS_SM).cursor_pointer().hover(|s| s.bg(p.hover))
                    .on_click(|_, w, cx| crate::hyperdrive::account::show(w, cx))
                    .child(Icon::new(L::Plus).size(px(16.)).text_color(p.accent))
                    .when(!rail, |d| d.child(text().text_size(px(size * scale)).text_color(p.text).child(add))),
            );
        }
        if !names.is_empty() || !extra.is_empty() {
            let active = self.active_tab().read(cx).location().cloud_address().and_then(CloudPath::parse);
            for (i, name) in names.iter().chain(&extra).enumerate() {
                // An account removed during an upload still needs its unmount button.
                let root = CloudPath::root(name).filter(|_| i < names.len());
                let tip = if rf_core::hyperdrive::drive_letter(name) {
                    t!("rclone tek harfli hesap adını sürücü harfi olarak okur. Bu hesabı hyperdrive ile kullanmak için rclone'da yeniden adlandırın.").to_string()
                } else {
                    name.clone()
                };
                let account = row().id(("sb-hyperdrive", i)).role(Role::ListItem).aria_label(name.clone())
                        .when(root.is_none(), |d| d.opacity(0.5))
                        .when(active.as_ref().is_some_and(|a| a.remote() == name), |d| d.bg(p.selection))
                        .when_some(root, |d, root| d.cursor_pointer().hover(|s| s.bg(p.hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate(Location::Path(root.address()), window, cx);
                                this.focus_active(window, cx);
                            })))
                        .tooltip(move |_, cx| rf_ui::tooltip::text(tip.clone(), cx))
                        .child(Icon::new(L::Cloud).size(px(if rail { 18. } else { 16. })).text_color(p.accent))
                        .when(!rail, |d| d.child(text().text_size(px(size * scale)).text_color(p.text).child(name.clone())));
                if let Some(control) = crate::hyperdrive::mount::control(name) {
                    let tip = control.label(name);
                    let icon = if control.busy() { L::LoaderCircle } else if control.letter.is_some() { L::Eject } else { L::HardDrive };
                    let name = name.clone();
                    let button = h_flex().id(("sb-hyperdrive-drive", i)).role(Role::Button).aria_label(tip.clone())
                        .justify_center().gap_1().min_h(px(row_h)).px_2().flex_shrink_0().rounded(theme::RADIUS_SM)
                        .text_color(p.text_secondary).text_size(px(12. * scale))
                        .tooltip(move |_, cx| rf_ui::tooltip::text(tip.clone(), cx))
                        .when(!control.busy(), |d| d.cursor_pointer().hover(|s| s.bg(p.hover))
                            .on_click(move |_, w, cx| control.click(&name, w, cx)))
                        .when_some(control.letter.filter(|_| !rail), |d, letter| d.child(format!("{letter}:")))
                        .child(Icon::new(icon).size(px(15.)));
                    list = list.child(div().flex().when(rail, |d| d.flex_col())
                        .child(account.when(!rail, |d| d.flex_1().min_w_0())).child(button));
                } else {
                    list = list.child(account);
                }
            }
        }
        Some(list.into_any_element())
    }

    fn render_sidebar(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // (the places' rows are recorded again as they are made, for the keyboard of Tab's round: see `sidebar_key`)
        self.sidebar_kb_rows.borrow_mut().clear();
        let changes = crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed);
        if changes != self.hd_seen {
            self.hd_seen = changes;
            self.hd_installed = crate::addons::installed(crate::hyperdownload::ID).is_some();
        }
        let cur = self.active_tab().read(cx).location().clone();
        let places = self.places.read(cx);
        let pinned = places.pinned.clone();
        // (a drive hidden from the sidebar only stays on Home: `hidden_places`, a discussion of 2026-11-30)
        let side_hidden = &cx.global::<crate::settings::Settings>().hidden_places;
        let drives: Vec<_> = places
            .drives
            .iter()
            .filter(|d| !side_hidden.iter().any(|h| h.eq_ignore_ascii_case(&d.root.to_string_lossy())))
            .cloned()
            .collect();
        // (the pins and drives are read off the UI thread and are there a moment after the window: see the tags below)
        let places_loaded = places.loaded;
        let rail = self.sidebar_rail;
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        // the compact sidebar (Settings > Appearance) also closes up the room under a section's divider and above its heading: the
        // heading's small grey text reads as farther off than it is, so the line keeps no room of its own under it
        let (compact, medium, extra_compact) = {
            let s = cx.global::<crate::settings::Settings>();
            (s.sidebar_compact || s.sidebar_extra_compact, s.sidebar_medium && !s.sidebar_compact && !s.sidebar_extra_compact, s.sidebar_extra_compact)
        };
        let below_divider = if compact { px(0.) } else if medium { px(4.) } else { px(8.) };
        // a section folded with a click on its heading shows the heading alone (issues 351 and 1050); not on the rail, whose headings
        // are bare dividers with nothing to click on: there every section stays open
        let folded_keys = cx.global::<crate::settings::Settings>().sidebar_folded.clone();
        let folded = |k: &str| !rail && folded_keys.iter().any(|f| f == k);
        let section_divider = if p.dark || self.glass_shown || theme::light_explorer_uses_material() {
            p.divider
        } else {
            gpui::rgb(0xD1D1D1).into()
        };
        let colors = scroll::classic(p.dark);
        let bar_id = if rail { "sidebar-scrollbar-rail" } else { "sidebar-scrollbar" };
        let sidebar_scroll = self.side_tree.scroll_handle().clone();
        let sidebar_scrollable = sidebar_scroll.max_offset().y > px(0.);
        // The Windows look's wide scrollbar with its track and arrows only where Windows itself draws scrollbars always (Settings ›
        // Accessibility › Visual effects); otherwise the thin one that shows while scrolling, as Explorer's own and our list's (issue
        // 419: it stood there wide whatever that setting said). Not on the rail, which keeps no room for it.
        let classic_bar = explorer_look && !rail && sidebar_scrollable && rf_win::scrollbars::always_shown();
        // the room at the right is the wide scrollbar's track: the thin one is drawn over the rows and needs none, and with room kept
        // for it anyway the rows, their highlight and the drives' bars stopped 20 px short of the sidebar's edge (issue 4608)
        let bar_room = if classic_bar { f32::from(scroll::CLASSIC_TRACK) } else { 0. };
        let header = |t: &'static str| {
            if rail {
                let d = div().mx_2().my(px(if extra_compact { 4. } else { 8. })).h(px(1.));
                return if explorer_look { d.flex_shrink_0().bg(section_divider) } else { d.bg(p.divider) };
            }
            let d = div()
                .px_2()
                .pt(px(if extra_compact { 4. } else if compact { 8. } else { 12. }))
                .pb(px(if extra_compact { 2. } else { 4. }))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_tertiary)
                .child(t);
            if explorer_look { d.flex_shrink_0() } else { d }
        };
        // the "drop here to pin" row lives as long as a file drag does, and so does a drag's place among the pins
        if !cx.has_active_drag() {
            self.sidebar_ext_drag = false;
            self.pin_insert = None;
            self.pin_drag_dirs = None;
            self.pin_header_drop = None;
        }
        let ext_drag = self.sidebar_ext_drag;
        let (drop_bg, drop_border) = (p.selection, p.accent);
        let metrics = crate::settings::explorer_metrics();
        let mut col = v_flex()
            .id("sidebar")
            .role(Role::List)
            .aria_label(t!("Kenar çubuğu"))
            .w_full()
            .flex_1()
            .min_h_0()
            // (Explorer's measures: rows one under the other with no gap)
            .when((!metrics || rail) && !extra_compact, |d| d.gap_0p5())
            .overflow_y_scroll()
            .track_scroll(&sidebar_scroll)
            // (the rail keeps no room for the scrollbar: on a strip 56 px wide those 20 px and the 8 on the right put the icons, the
            // drives' letters and the dividers off its middle, as in the Open / Save dialog, which starts on the rail)
            .when(explorer_look && !rail, |d| d.pl(px(2.)).pr_2().py_2().scrollbar_width(px(bar_room)))
            .when(explorer_look && rail, |d| d.px(px(2.)).py_2())
            .when(!explorer_look, |d| d.px_2().py_1())
            .on_drag_move::<ExternalPaths>(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                if !this.sidebar_ext_drag {
                    this.sidebar_ext_drag = true;
                    cx.notify();
                }
                // near the list's top or bottom edge it scrolls, so that a place out of view can be dropped on (issue 301)
                let (top, bottom, at) = (f32::from(ev.bounds.top()), f32::from(ev.bounds.bottom()), ev.event.position);
                let inside = ev.bounds.contains(&at);
                this.sidebar_drag_edge(drag_edge(inside, top, bottom, f32::from(at.y)), cx);
            }));
        // Home and the pinned folders. With the folder tree on they stand above the sidebar's scrolling part and stay in view while the
        // tree is scrolled (issue 177: "the Pinned section is pushed out of view when the user scrolls down the folder tree"); a long
        // list of pins scrolls on its own, in at most 45% of the sidebar.
        let mut head = v_flex()
            .id("sidebar-pins")
            .w_full()
            .when((!metrics || rail) && !extra_compact, |d| d.gap_0p5())
            .when(explorer_look, |d| d.flex_shrink_0())
            // a bookmark dropped on the pinned folders is pinned too (it stays on the bookmarks bar)
            .on_drop(cx.listener(|this, d: &bookmarks_bar::BookmarkDrag, _, cx| this.pin_bookmark(d, cx)))
            .on_drag_move::<ExternalPaths>(cx.listener(|this, _: &DragMoveEvent<ExternalPaths>, _, cx| {
                if !this.sidebar_ext_drag {
                    this.sidebar_ext_drag = true;
                    cx.notify();
                }
            }));
        head = head.child(self.sidebar_item(
            "sb-home".into(),
            L::House,
            p.accent,
            t!("Ana Sayfa").into(),
            Location::Home,
            cur == Location::Home,
            false,
            None,
            p,
            cx,
            &["user-home", "folder-home"],
        ));
        if !rail && explorer_look {
            head = head.child(div().mx_2().mt(px(if extra_compact { 4. } else { 8. })).mb(below_divider).h(px(1.)).flex_shrink_0().bg(section_divider));
        }
        // Dropping folders on the header pins them at the end of the list (the way in while nothing is pinned yet); between the pins a
        // line shows where a dropped folder goes (`pin_insert`), so the header no longer turns into a "drop here to pin" row while
        // files are dragged. (That row first stood under the pins and pushed everything below it down, issue 301; then the header said
        // it itself.)
        let pins_folded = folded("pinned");
        let pin_header = self.sidebar_fold(header(t!("Sabitlenenler")), t!("Sabitlenenler"), "pinned", pins_folded, rail, p, cx);
        // (folded, there are no pins on screen: a folder dropped on the heading lights it up and is pinned at the end, as with none
        // pinned, and an open pinned folder is the tree's to show)
        let pinned = if pins_folded { Vec::new() } else { pinned };
        let first_pin = pinned.first().map(|f| f.path.clone());
        let none_pinned = first_pin.is_none();
        head = head.child(
            div()
                .id("sb-pin-header")
                .flex_shrink_0()
                .rounded(theme::RADIUS_SM)
                .child(pin_header)
                // with pins, a line over the first one says where the folders go; with none, the heading itself lights up
                .drag_over::<ExternalPaths>(move |s, _, _, _| if none_pinned { s.bg(drop_bg) } else { s })
                .on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let over = ev.bounds.contains(&ev.event.position) && this.drag_has_dir(ev.drag(cx).paths());
                    if over {
                        gpui_platform_windows::dnd_hint::set(gpui_platform_windows::dnd_hint::LINK);
                    }
                    let want = if over { first_pin.clone() } else { None };
                    if this.pin_header_drop != want {
                        this.pin_header_drop = want;
                        cx.notify();
                    }
                }))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| match this.pin_header_drop.take() {
                    Some(first) => this.pin_dropped_at(paths, &first, false, cx),
                    None => this.pin_dropped(paths, cx),
                })),
        );
        let accent = p.accent;
        let (hd_top, recycle_place, recycle_shown, recycle_position) = {
            let s = cx.global::<crate::settings::Settings>();
            (
                self.hd_installed && s.hd_pinned_top,
                s.sidebar_recycle_place,
                !s.sidebar_hidden.iter().any(|k| k == "recycle"),
                s.recycle_pin_position,
            )
        };
        let bin_layout = sidebar_bin_layout(recycle_place, recycle_shown, self.hd_installed, hd_top);
        // the open folder is already a selected row of the sidebar (a pinned folder or a drive): the tree draws no second selection
        let mut shown_elsewhere = pinned.iter().any(|f| cur == Location::Path(f.path.clone()));
        let labels = {
            // a pin shows its own folder name or the name from desktop.ini and only a built in title is translated
            // (the cache only: the places reading filled it on a worker)
            let named: Vec<(String, &std::path::Path)> = pinned.iter().map(|f| (crate::places::pin_title(f), f.path.as_path())).collect();
            crate::places::pin_labels(&named)
        };
        let mut recycle_item = bin_layout.recycle_in_pinned.then(|| self.pinned_recycle_item(p, cx).into_any_element());
        for (i, f) in pinned.into_iter().enumerate() {
            if recycle_position == Some(i) {
                head = head.children(recycle_item.take());
            }
            let loc = Location::Path(f.path.clone());
            let active = cur == loc;
            let title = labels[i].clone();
            let drag = PinDrag { ix: i, path: f.path.clone(), title: title.clone().into() };
            let target_path = f.path.clone();
            let recycle_target = f.path.clone();
            let item = self.sidebar_item(("sb-pin", i).into(), f.icon, p.accent, title, loc, active, true, None, p, cx, crate::icon_theme::FOLDER_NAMES);
            // drag a pin onto another to reorder
            head = head.child(
                div()
                    .id(("sb-pin-wrap", i))
                    .when(explorer_look, |d| d.flex_shrink_0())
                    .on_drag(drag, |d: &PinDrag, _, _, cx| cx.new(|_| d.clone()))
                    .drag_over::<PinDrag>(move |s, d: &PinDrag, _, _| {
                        // moving down inserts after the target, moving up before it
                        if d.ix < i { s.border_b_2().border_color(accent) } else { s.border_t_2().border_color(accent) }
                    })
                    .on_drop(cx.listener(move |this, d: &PinDrag, _, cx| this.move_sidebar_pin(Some(&d.path), Some(&target_path), cx)))
                    .drag_over::<RecyclePinDrag>(move |s, d: &RecyclePinDrag, _, _| {
                        if d.ix <= i { s.border_b_2().border_color(accent) } else { s.border_t_2().border_color(accent) }
                    })
                    .on_drop(cx.listener(move |this, _: &RecyclePinDrag, _, cx| this.move_sidebar_pin(None, Some(&recycle_target), cx)))
                    // a bookmark dropped on a pin is pinned too
                    .drag_over::<bookmarks_bar::BookmarkDrag>(move |s, _, _, _| s.border_t_2().border_color(accent))
                    .on_drop(cx.listener(|this, d: &bookmarks_bar::BookmarkDrag, _, cx| this.pin_bookmark(d, cx)))
                    .child(item),
            );
        }
        // HyperDownload, when the user pinned it: right under the pinned folders
        if hd_top {
            head = head.child(self.sidebar_item(
                "sb-downloads".into(),
                L::ArrowDownToLine,
                crate::downloads_view::ember(),
                "HyperDownload".into(),
                Location::Downloads,
                cur == Location::Downloads,
                false,
                None,
                p,
                cx,
                &["folder-downloads", "user-downloads"],
            ));
        }
        head = head.children(recycle_item);
        // (the narrow rail has no header to say it in: there the row stays)
        if ext_drag && rail {
            head = head.child(
                h_flex()
                    .id("sb-pin-drop")
                    .min_h(px(32.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_dashed()
                    .border_color(p.divider)
                    .text_sm()
                    .text_color(p.text_tertiary)
                    .child(Icon::new(L::Pin).size(icon::MD))
                    .when(!rail, |d| d.child(t!("Sabitlemek için buraya bırakın")))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_color(drop_border))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.pin_dropped(paths, cx))),
            );
        }
        // The folders visited last (`sidebar_recent`, off by default), in view with the pins. Not on the rail, where they all look alike.
        let recent = cx.global::<crate::settings::Settings>().sidebar_recent;
        if recent > 0 && !rail {
            let list = crate::folder_history::listed(recent, &self.current_pins(cx));
            if list.is_none() {
                cx.spawn(async move |this, cx| {
                    cx.background_spawn(async { crate::folder_history::load() }).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
            let mut list = list.unwrap_or_default();
            if !list.is_empty() {
                head = head.child(self.sidebar_fold(header(t!("Son klasörler")), t!("Son klasörler"), "recent", folded("recent"), rail, p, cx));
            }
            if folded("recent") {
                list.clear();
            }
            let named: Vec<(String, &Path)> = list
                .iter()
                .map(|f| (rf_win::localized::label_if_known(f).map_or_else(|| rf_core::history::display_name(f), |l| l.to_string()), f.as_path()))
                .collect();
            for (i, name) in crate::places::pin_labels(&named).into_iter().enumerate() {
                let loc = Location::Path(list[i].clone());
                // (the folder tree marks the open folder itself)
                let active = cur == loc && !self.shows_tree(rail);
                // (nobody pinned these, so the name alone may not say which folder it is)
                let tip: SharedString = list[i].to_string_lossy().into_owned().into();
                head = head.child(
                    div()
                        .id(tip.clone())
                        .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
                        .child(self.sidebar_item(("sb-recent", i).into(), L::Folder, p.accent, name, loc, active, false, None, p, cx, crate::icon_theme::FOLDER_NAMES)),
                );
            }
        }
        let pins_apart = self.shows_tree(rail) && !explorer_look;
        if explorer_look && !pins_apart {
            head = head.child(div().mx_2().mt(px(if extra_compact { 4. } else { 8. })).mb(below_divider).h(px(1.)).flex_shrink_0().bg(section_divider));
        }
        let pins_top = if pins_apart {
            Some(
                head.px_2()
                    .pt_1()
                    .pb_1()
                    .flex_shrink_0()
                    .max_h(relative(0.45))
                    .overflow_y_scroll()
                    .border_b_1()
                    .border_color(if explorer_look { section_divider } else { p.divider }),
            )
        } else {
            col = col.child(head);
            None
        };
        // the folder tree stands right under the pinned folders, above the drives and the tags (the
        // tree is what one works in, the drives and tags are looked at less often)
        // the user's folder groups, under the pins (`sidebar_groups_on`, off by default)
        let (with_groups, group_shown) = self.append_sidebar_groups(col, &cur, rail, p, cx);
        col = with_groups;
        shown_elsewhere |= group_shown;
        let hidden = cx.global::<crate::settings::Settings>().sidebar_hidden.clone();
        let shown = |k: &str| !hidden.iter().any(|h| h == k);
        // (with the folder tree on, the drives are the tree's roots: the user found the second list of them needless)
        let drives_section = shown("drives") && !self.shows_tree(rail);
        let drives = if drives_section { drives } else { Vec::new() };
        let drives_folded = folded("drives");
        // force-stopped USB drives (#3065): greyed rows with a Reconnect button, under the active drives
        let stopped: Vec<crate::stopped_drives::StoppedDrive> =
            if drives_section && !rail && !drives_folded { crate::stopped_drives::list(cx) } else { Vec::new() };
        shown_elsewhere |= !drives_folded && drives.iter().any(|d| cur == Location::Path(d.root.clone()));
        // The user's folders in a section of their own, apart from the pins (`sidebar_user_folders`, off by default), as Explorer had
        // them under "This PC" before Windows 11: under the pins, above the tree and the drives. Each is where Windows has it now, and
        // they are in the alphabetical order of their names in the interface's language, as "This PC" listed them. In the Windows look
        // their pictures are their "This PC" items', as Explorer shows them: the folder's path gives a plain folder once the folder is
        // in a sync folder that left its desktop.ini out (a Nextcloud user: all six were plain yellow folders).
        if cx.global::<crate::settings::Settings>().sidebar_user_folders {
            let mut folders: Vec<(String, rf_win::KnownFolder, places::Pinned)> =
                self.places.read(cx).user_folders.iter().map(|(k, f)| (crate::i18n::td(&f.title), *k, f.clone())).collect();
            let turkish = crate::i18n::is_tr();
            folders.sort_by(|(a, ..), (b, ..)| rf_win::dock::startlist::compare(a, b, turkish));
            if !folders.is_empty() {
                col = col.child(header(t!("Kullanıcı klasörleri")));
            }
            shown_elsewhere |= folders.iter().any(|(.., f)| cur == Location::Path(f.path.clone()));
            for (i, (name, known, f)) in folders.into_iter().enumerate() {
                let loc = Location::Path(f.path);
                let active = cur == loc;
                let row = self.sidebar_item_with_shell_icon(
                    ("sb-user", i).into(),
                    f.icon,
                    p.accent,
                    name,
                    loc,
                    active,
                    false,
                    None,
                    p,
                    cx,
                    crate::icon_theme::FOLDER_NAMES,
                    Some(known.this_pc_name()),
                );
                col = col.child(row);
            }
        }
        col = self.append_tree(col, &cur, shown_elsewhere, rail, p, cx);
        // the user's own places of the Drives section, after the drives (issue 408)
        let drive_places: Vec<PathBuf> = if shown("drives") { cx.global::<crate::settings::Settings>().drive_places.clone() } else { Vec::new() };
        // network drives under Network instead (discussion 1174): their rows are made with the others and put there below
        let net_apart = shown("network") && cx.global::<crate::settings::Settings>().sidebar_network_drives_apart;
        let is_net = |d: &rf_win::drives::Drive| net_apart && d.kind == rf_win::drives::DriveKind::Network;
        if drives.iter().any(|d| !is_net(d)) || !drive_places.is_empty() || !stopped.is_empty() {
            col = col.child(self.sidebar_fold(header(t!("Sürücüler")), t!("Sürücüler"), "drives", drives_folded, rail, p, cx));
        }
        // (a folded section's rows are not made at all; the network drives listed under Network go with that section, not this one)
        let net_folded = folded("network");
        let drives: Vec<_> = drives.into_iter().filter(|d| if is_net(d) { !net_folded } else { !drives_folded }).collect();
        let drive_places = if drives_folded { Vec::new() } else { drive_places };
        let mut net_drive_rows: Vec<AnyElement> = Vec::new();
        let space_numbers = cx.global::<crate::settings::Settings>().sidebar_drive_space;
        let free_numbers = cx.global::<crate::settings::Settings>().sidebar_drive_free;
        let bars = cx.global::<crate::settings::Settings>().sidebar_drive_bars;
        for (i, d) in drives.into_iter().enumerate() {
            let loc = Location::Path(d.root.clone());
            let active = cur == loc;
            let frac = d.used_fraction();
            // (the bar can be switched off, discussion 830; the numbers then stand alone under the name)
            let cloud_mount = crate::places::is_google_drive_mount(&d);
            let bar = if cloud_mount {
                space_numbers.then(|| div().mt(px(2.)).text_xs().text_color(p.text_tertiary).child(t!("Bulut kotası için Google One’a bakın")).into_any_element())
            } else { (d.total > 0 && (bars || space_numbers)).then(|| {
                let line = div()
                    .mt(px(5.))
                    .h(px(2.))
                    .w_full()
                    .rounded_full()
                    .bg(p.pressed)
                    .child(div().h_full().rounded_full().bg(if frac > 0.9 { p.danger } else { p.accent }).w(relative(frac)));
                if !space_numbers {
                    return line.into_any_element();
                }
                // (issue 167: "together with the visual size and usage bars, also numbers (example "238/500 GB")")
                v_flex()
                    .w_full()
                    .when(bars, |c| c.child(line))
                    .child(div().mt(px(2.)).text_xs().text_color(p.text_tertiary).whitespace_nowrap().child(drive_space_text(d.total, d.free, free_numbers)))
                    .into_any_element()
            }) };
            let row = self.sidebar_item(
                ("sb-drive", i).into(),
                places::drive_icon(&d),
                p.text_secondary,
                crate::places::drive_name(&d),
                loc,
                active,
                false,
                bar,
                p,
                cx,
                places::drive_icon_names(d.kind),
            );
            if is_net(&d) {
                net_drive_rows.push(row.into_any_element());
            } else {
                col = col.child(row);
            }
        }
        if !stopped.is_empty() {
            let busy = crate::stopped_drives::busy(cx);
            let any_busy = busy.is_some();
            let text_percent = cx.global::<crate::settings::Settings>().sidebar_text_percent;
            let text_scale = if text_percent == 0 { 1. } else { f32::from(text_percent.clamp(75, 125)) / 100. };
            let row_h = sidebar_row_height(if metrics && !rail { 32. } else if explorer_look || rail { 36. } else { 32. }, compact, medium, extra_compact);
            for (i, d) in stopped.into_iter().enumerate() {
                let is_busy = busy == Some(d.letter);
                let label = if d.label.trim().is_empty() {
                    format!("{}:", d.letter)
                } else {
                    format!("{} ({}:)", d.label.trim(), d.letter)
                };
                let letter = d.letter;
                let device_id = d.device_id;
                let button_label = if is_busy { t!("Yeniden bağlanıyor…") } else { t!("Yeniden bağlan") };
                let button = div()
                    .id(("sb-stopped-reconnect", i))
                    .flex_shrink_0()
                    .h(px((row_h - 8.).clamp(24., 28.)))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(12.))
                    .text_color(if any_busy { p.text_tertiary } else { p.text })
                    .when(!any_busy, |b| {
                        b.bg(p.hover).cursor_pointer().hover(|s| s.bg(p.pressed)).active(|s| s.bg(p.selection)).on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.reconnect_drive(letter, device_id.clone(), window, cx);
                            },
                        ))
                    })
                    .child(button_label);
                col = col.child(
                    h_flex()
                        .id(("sb-stopped-drive", i))
                        .role(Role::ListItem)
                        .aria_label(label.clone())
                        .flex_shrink_0()
                        .min_h(px(row_h))
                        .when(explorer_look, |d| d.pl(px(24.)).pr(px(8.)))
                        .when(!explorer_look, |d| d.px_2())
                        .when(!compact && !medium, |d| d.py_1())
                        .when(medium, |d| d.py(px(2.)))
                        .gap(if explorer_look { px(4.) } else { px(8.) })
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .map(|d| if metrics { d.text_size(px(12.)) } else { d.text_sm() })
                        .when(text_percent != 0, |d| {
                            if metrics {
                                d.text_size(px(12. * text_scale))
                            } else {
                                d.text_size(px(14. * text_scale)).line_height(px((20. * text_scale).round()))
                            }
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(if explorer_look { px(4.) } else { px(8.) })
                                .opacity(0.55)
                                .child(Icon::new(L::HardDrive).size(icon::MD).text_color(p.text_secondary))
                                .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().text_color(p.text_secondary).child(label)),
                        )
                        .child(button),
                );
            }
        }
        for (i, path) in drive_places.into_iter().enumerate() {
            let loc = Location::Path(path.clone());
            let active = cur == loc;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned());
            // (a picture of the user's choice, issue 408)
            let icon = crate::places::drive_place_icon(&path, cx).unwrap_or(L::Folder);
            col = col.child(self.sidebar_item(
                ("sb-drive-place", i).into(),
                icon,
                // in the accent like the other places' icons, not the folder kind's fixed yellow (issue 408, jed84 on 1.0.7)
                p.accent,
                name,
                loc,
                active,
                false,
                None,
                p,
                cx,
                crate::icon_theme::FOLDER_NAMES,
            ));
        }
        // phones and cameras under This PC (issue 49: "The phone also doesn't show up as a location in sidebar"); they are no roots of
        // the folder tree, so they are listed with the tree on too
        let devices = if shown("drives") { self.places.read(cx).devices.clone() } else { Vec::new() };
        if !devices.is_empty() {
            col = col.child(self.sidebar_fold(header(t!("Cihazlar")), t!("Cihazlar"), "devices", folded("devices"), rail, p, cx));
        }
        if !devices.is_empty() && !folded("devices") {
            for (i, d) in devices.into_iter().enumerate() {
                let loc = Location::Shell { parsing: d.parsing.clone(), name: d.name.clone() };
                let active = cur == loc;
                col = col.child(self.sidebar_item(("sb-dev", i).into(), L::Usb, p.text_secondary, d.name.clone(), loc, active, false, None, p, cx, &["drive-removable-media"]));
            }
        }
        let cloud = visible_places(self.places.read(cx).cloud.clone(), &cx.global::<crate::settings::Settings>().hidden_places);
        #[cfg(windows)]
        let accounts = if self.picker.is_none() && shown("cloud") && cx.global::<crate::settings::Settings>().hyperdrive_enabled {
            crate::hyperdrive::accounts(cx)
        } else {
            crate::hyperdrive::Accounts::Hidden
        };
        #[cfg(windows)]
        let has_accounts = accounts != crate::hyperdrive::Accounts::Hidden;
        #[cfg(not(windows))]
        let has_accounts = false;
        if (!cloud.is_empty() || has_accounts) && shown("cloud") {
            col = col.child(self.sidebar_fold(header(t!("Bulut ve Linux")), t!("Bulut ve Linux"), "cloud", folded("cloud"), rail, p, cx));
        }
        if shown("cloud") && !folded("cloud") {
            for (i, c) in cloud.into_iter().enumerate() {
                let loc = Location::Path(c.path.clone());
                let active = cur == loc;
                let names: &'static [&'static str] = if c.title.starts_with("WSL:") { &["utilities-terminal", "terminal"] } else { &["folder-cloud", "folder-remote"] };
                // a sync root shows its provider's picture in the Windows look
                col = col.child(self.sidebar_item_with_shell_icon(
                    ("sb-cloud", i).into(),
                    c.icon,
                    p.accent,
                    crate::i18n::td(&c.title),
                    loc,
                    active,
                    false,
                    None,
                    p,
                    cx,
                    names,
                    c.shell_icon.as_deref(),
                ));
            }
            #[cfg(windows)]
            if has_accounts {
                let row_h = sidebar_row_height(if metrics && !rail { 32. } else if explorer_look || rail { 36. } else { 32. }, compact, medium, extra_compact);
                col = col.children(self.cloud_accounts(accounts, p, row_h, cx));
            }
        }
        let libraries = self.places.read(cx).libraries.clone();
        // Libraries duplicate the pinned folders: off unless turned on in Settings
        if !libraries.is_empty() && cx.global::<crate::settings::Settings>().show_libraries {
            col = col.child(self.sidebar_fold(header(t!("Kütüphaneler")), t!("Kütüphaneler"), "libraries", folded("libraries"), rail, p, cx));
        }
        if !libraries.is_empty() && cx.global::<crate::settings::Settings>().show_libraries && !folded("libraries") {
            for (i, l) in libraries.into_iter().enumerate() {
                let loc = Location::Library { file: l.file.clone(), name: l.name.clone() };
                let active = cur == loc;
                // a library opens to its folders as in Explorer's tree (Discussion 710)
                let open = self.open_libraries.contains(&l.file);
                let toggle = (!l.folders.is_empty()).then(|| {
                    let file = l.file.clone();
                    div()
                        .id(("sb-lib-open", i))
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .hover(|d| d.bg(p.hover))
                        .child(Icon::new(if open { L::ChevronDown } else { L::ChevronRight }).size(icon::XS).text_color(p.text_tertiary))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.open_libraries.remove(&file) {
                                this.open_libraries.insert(file.clone());
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .into_any_element()
                });
                // (the chevron stands on the row's right, over it: the row's own extra slot is the line under the name)
                let row = self.sidebar_item(("sb-lib", i).into(), L::Library, p.accent, l.name, loc, active, false, None, p, cx, crate::icon_theme::FOLDER_NAMES);
                col = col.child(div().relative().child(row).children(toggle.map(|t| div().absolute().right(px(10.)).top_0().bottom_0().flex().items_center().child(t))));
                if open {
                    for (j, folder) in l.folders.iter().enumerate() {
                        let floc = Location::Path(folder.clone());
                        let factive = cur == floc;
                        let name = rf_core::history::display_name(folder);
                        let row = self.sidebar_item(("sb-lib-f", i * 1000 + j).into(), L::Folder, p.text_secondary, name, floc, factive, false, None, p, cx, crate::icon_theme::FOLDER_NAMES);
                        col = col.child(div().pl(px(16.)).child(row));
                    }
                }
            }
        }
        let network = self.places.read(cx).network.clone();
        if shown("network") {
            col = col.child(self.sidebar_fold(header(t!("Ağ")), t!("Ağ"), "network", folded("network"), rail, p, cx));
        }
        if shown("network") && !folded("network") {
            // Windows' Network folder first: the computers on the network, each opening to its shares (issue 468: "I don't see
            // Network like in Explorer. I see only network mapped drives")
            let net = Location::Shell { parsing: rf_win::shellfolder::NETWORK.to_string(), name: t!("Ağ").to_string() };
            let active = cur == net;
            col = col.child(self.sidebar_item("sb-net-all".into(), L::Network, p.text_secondary, t!("Ağ").to_string(), net, active, false, None, p, cx, &["network-workgroup", "network-server", "folder-remote"]));
            for (i, (name, target)) in network.into_iter().enumerate() {
                let loc = Location::Path(target);
                let active = cur == loc;
                col = col.child(self.sidebar_item(("sb-net", i).into(), L::Network, p.text_secondary, name, loc, active, false, None, p, cx, &["folder-network", "folder-remote", "network-server"]));
            }
            col = col.children(net_drive_rows);
        }
        // The tags are known at once, the pins and drives above them a moment later: drawn before those, the coloured tag rows stood
        // at the top of the sidebar for the first 90 ms of a cold start and then jumped down (seen frame by frame:
        // a red and blue flash when a folder is opened with the app closed). They wait for the places.
        let tag_defs = if shown("tags") && places_loaded { cx.global::<crate::tags::Tags>().0.defs.clone() } else { Vec::new() };
        if !tag_defs.is_empty() {
            col = col.child(self.sidebar_fold(header(t!("Etiketler")), t!("Etiketler"), "tags", folded("tags"), rail, p, cx));
        }
        let tag_defs = if folded("tags") { Vec::new() } else { tag_defs };
        for d in tag_defs {
            let loc = Location::Tag(d.id);
            let active = cur == loc;
            col = col.child(self.sidebar_item(
                ("sb-tag", d.id as usize).into(),
                L::Tag,
                crate::tags::color(d.color),
                crate::i18n::td(&d.name),
                loc,
                active,
                false,
                None,
                p,
                cx,
                &[],
            ));
        }
        col = col.child(div().h(px(if extra_compact { 4. } else { 8. })).when(explorer_look, |d| d.flex_shrink_0()));
        // HyperDownload and the Recycle Bin: at the bottom above Settings, in the list under the tags, or the Recycle Bin pinned
        // among folders (Settings › Appearance › Sidebar sections, PR 847)
        let mut bottom: Vec<AnyElement> = Vec::new();
        // HyperDownload's page, when the add-on is installed (above the Recycle Bin)
        if bin_layout.hd_in_list || bin_layout.hd_at_bottom {
            let row = self.sidebar_item(
                "sb-downloads".into(),
                L::ArrowDownToLine,
                // in the accent like the other places' icons (HyperDownload issue 1), not the add-on's own ember
                p.accent,
                "HyperDownload".into(),
                Location::Downloads,
                cur == Location::Downloads,
                false,
                None,
                p,
                cx,
                &["folder-downloads", "user-downloads"],
            );
            if bin_layout.hd_in_list {
                col = col.child(row);
            } else {
                bottom.push(row.into_any_element());
            }
        }
        // (it can be left out, Settings › Appearance › Sidebar sections: discussion 720)
        if bin_layout.recycle_in_list || bin_layout.recycle_at_bottom {
            let row = self.sidebar_item(
                "sb-recycle".into(),
                L::Trash,
                p.text_secondary,
                t!("Geri Dönüşüm Kutusu").into(),
                Location::RecycleBin,
                cur == Location::RecycleBin,
                false,
                None,
                p,
                cx,
                &["user-trash"],
            );
            if bin_layout.recycle_in_list {
                col = col.child(row);
            } else {
                bottom.push(row.into_any_element());
            }
        }
        let settings = self.sidebar_item(
            "sb-settings".into(),
            L::Settings,
            p.text_secondary,
            t!("Ayarlar").into(),
            Location::Settings,
            cur == Location::Settings,
            false,
            None,
            p,
            cx,
            &[],
        );
        // Files: Settings stays at the bottom of the sidebar, under a divider (unless it is a button of its own, in the address row)
        let settings_on_bar = cx.global::<crate::settings::Settings>().toolbar_extra.iter().any(|k| k == "settings");
        v_flex()
            .w(px(if self.sidebar_rail { RAIL_W } else { self.sidebar_w }))
            .h_full()
            .when(explorer_look, |d| d.bg(p.sidebar_bg))
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(pins_top)
                    .child(col)
                    // the folder tree's sideways bar, while a deep row has the tree moved or able to move (issue 359)
                    .children((!rail).then(|| self.tree_sideways_bar(bar_room, colors.thumb, colors.active, cx)).flatten())
                    // the thin scrollbar, in every look, only while there is something to scroll (issue 229: it stood there with nothing
                    // to scroll, a thumb drawn on an empty track; issue 419: outside the Windows look the sidebar had none at all)
                    .when(sidebar_scrollable && !classic_bar, |d| {
                        d.child(
                            Scrollbar::vertical(bar_id, &sidebar_scroll, crate::folder_view::scrollbar_mode()).in_layout(),
                        )
                    })
                    .when(classic_bar, |d| d.child(
                        div()
                            .id("sidebar-scrollbar-track")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(scroll::CLASSIC_TRACK)
                            .bg(colors.track)
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if this.sidebar_scroll_hovered != *hovered {
                                    this.sidebar_scroll_hovered = *hovered;
                                    cx.notify();
                                }
                            }))
                            .child(Scrollbar::vertical(bar_id, &sidebar_scroll, ScrollbarMode::Always).in_layout().classic(colors))
                            .when(self.sidebar_scroll_hovered, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(14.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(Icon::new(L::ChevronUp).size(px(10.)).text_color(p.text_tertiary)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .bottom_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(14.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(Icon::new(L::ChevronDown).size(px(10.)).text_color(p.text_tertiary)),
                                )
                            }),
                    )),
            )
            // (the Explorer look: the line runs the sidebar's whole width, under the scrollbar's track too; inset, it stopped 8 px short
            // of the track's right edge and left a notch in the corner, issue 229)
            // HyperDownload and the Recycle Bin at the bottom, under a line, with the same insets as Settings below them
            .when(!bottom.is_empty(), |d| {
                d.child(div().when(!explorer_look, |d| d.mx_2()).h(px(1.)).when(explorer_look, |d| d.flex_shrink_0()).bg(p.divider))
                    .child(
                        v_flex()
                            .when(explorer_look && !rail, |d| d.pl(px(2.)).pr(px(8. + bar_room)))
                            .when(explorer_look && rail, |d| d.px(px(2.)))
                            .when(!explorer_look, |d| d.px_2())
                            .py_1()
                            .children(bottom),
                    )
            })
            // (not while Settings is the command bar's button: issue 295)
            .when(!settings_on_bar, |d| {
                d.child(div().when(!explorer_look, |d| d.mx_2()).h(px(1.)).when(explorer_look, |d| d.flex_shrink_0()).bg(p.divider))
                    // (in the Explorer look with the list's own insets, so that its row lines up with the places above it: 8 px in at
                    // the left, it stood 6 px right of them and ran past their right edge; on the rail, 2 px a side like the list there)
                    .child(
                        div()
                            .when(explorer_look && !rail, |d| d.pl(px(2.)).pr(px(8. + bar_room)))
                            .when(explorer_look && rail, |d| d.px(px(2.)))
                            .when(!explorer_look, |d| d.px_2())
                            .py_1()
                            .child(settings),
                    )
            })
    }

    /// A section's heading in the sidebar that folds the section shut with a click and opens it again with the next (issues 351 and
    /// 1050: "collapsing a section with a click on its title"). The chevron on its right says which it is, as on a library's row; the
    /// choice is kept in the settings file (`sidebar_folded`). On the rail the heading is a bare divider: nothing to click there.
    /// `name` is the section's heading as a screen reader says it: the heading folds and opens the section, so it is a button
    /// that is expanded or not.
    fn sidebar_fold(&self, heading: Div, name: &'static str, key: &'static str, folded: bool, rail: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if rail {
            return heading.into_any_element();
        }
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let group: SharedString = format!("sb-fold-{key}").into();
        let hover_text = p.text_secondary;
        div()
            .id(ElementId::Name(group.clone()))
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(!folded)
            .group(group.clone())
            .when(explorer_look, |d| d.flex_shrink_0())
            .child(
                heading
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .group_hover(group, move |s| s.text_color(hover_text))
                    .child(Icon::new(if folded { L::ChevronRight } else { L::ChevronDown }).size(icon::XS).text_color(p.text_tertiary)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                // the folder tree folded while the keyboard is in it: the keyboard goes to the file list, a tree off the screen would
                // keep it with nothing to show for it
                if key == "folders" && this.tree_focus(cx).is_some_and(|f| f.is_focused(window)) {
                    this.focus_active(window, cx);
                }
                crate::settings::update(cx, |s| s.toggle_sidebar_section(key))
            }))
            .into_any_element()
    }

    fn render_statusbar(&mut self, p: &Palette, strip_bar_w: Option<f32>, window: AnyWindowHandle, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let in_folder = {
            let loc = self.active_tab().read(cx).location();
            loc.path().is_some() || loc.cloud_address().is_some() || matches!(loc, Location::Tag(_) | Location::Library { .. })
        };
        let dur_enabled = cx.global::<crate::settings::Settings>().statusbar_media_duration;
        self.active_tab().update(cx, |tab, cx| tab.sync_selection_duration(in_folder && dur_enabled, cx));
        let tab = self.active_tab().read(cx);
        let count = tab.item_count();
        let (sel, sel_size, has_dir) = tab.selection_summary();
        let sel_dur = if dur_enabled { tab.selection_duration() } else { None };
        let loading = tab.loading;
        let ms = tab.load_ms;
        let git = tab.git.clone();
        // Settings → Developer tools → "Open in editor" button
        let ide_button = {
            let prefs = cx.global::<crate::settings::Settings>();
            let show = match prefs.ide_button {
                crate::settings::IdePref::Always => true,
                crate::settings::IdePref::GitRepos => git.is_some(),
                crate::settings::IdePref::Never => false,
            };
            let dir = tab.location().path().map(Path::to_path_buf);
            let ide = prefs.ide_path.clone();
            (show && dir.is_some()).then(|| {
                let dir = dir.unwrap();
                h_flex()
                    .id("open-ide")
                    .h(px(22.))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .hover(|s| s.bg(p.hover).text_color(p.text))
                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Klasörü düzenleyicide aç"), cx))
                    .child(Icon::new(L::Code).size(icon::XS))
                    .child(t!("Aç"))
                    .on_click(move |_, _, _| open_in_ide(dir.clone(), ide.clone()))
            })
        };
        let mut left = h_flex().gap_3();
        let mut busy = false;
        let mut has_dur = false;
        if in_folder {
            left = left.child(crate::i18n::items(count));
            if sel > 0 {
                let (s, dur_shown) = format_selection_status(sel, sel_size, has_dir, sel_dur);
                has_dur = dur_shown;
                left = left.child(div().text_color(p.text).child(s));
            }
            // a compared split tab (Shift+F2): what this pane's marks count, and the way to end the comparison
            if let Some(marks) = tab.compare_marks(cx) {
                left = left.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(L::GitCompareArrows).size(icon::XS))
                        .children(crate::folder_view::compare::summary_chips(&marks.summary, tab.compare_tree_busy(), p))
                        .children(tab.compare_tree_chips(p))
                        .child(
                            div()
                                .id("cmp-end")
                                .p_0p5()
                                .rounded(theme::RADIUS_SM)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Karşılaştırmayı bitir"), cx))
                                .child(Icon::new(L::X).size(icon::XS))
                                .on_click(|_, window, cx| window.dispatch_action(Box::new(ComparePanes), cx)),
                        ),
                );
            }
            if loading {
                // a search says which step it is on (issue 67)
                let text = tab.search_stage.map_or_else(|| t!("Yükleniyor…").to_string(), |s| s.text().to_string());
                left = left.child(text);
                busy = true;
            }
            // values being read for a sort or grouping by a property column
            if let Some(s) = tab.prop_status() {
                left = left.child(s);
                busy = true;
            }
        }
        // a running operation's strip, given what else this bar holds (it takes the room that is left)
        let strip = strip_bar_w.and_then(|bar_w| {
            let held = rf_core::transfer::BarContents {
                items: in_folder,
                selected: in_folder && sel > 0,
                duration: in_folder && sel > 0 && has_dur,
                busy,
                git: git.is_some(),
                ide: ide_button.is_some(),
                update: matches!(crate::installer::state(), crate::installer::State::Ready(_)) || crate::addons_page::update_waiting().is_some(),
            };
            crate::transfer_view::strip(&self.ops, p, rf_core::transfer::strip_room(bar_w, held), window, cx)
        });
        let perf = cx.global::<crate::settings::Settings>().show_perf_info;
        h_flex()
            .h(px(32.))
            .flex_shrink_0()
            .px_3()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(p.divider)
            .text_xs()
            .text_color(p.text_secondary)
            .child(left)
            // a running operation's progress (Settings → Aktarım ilerlemesi → Durum çubuğu)
            .children(strip)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .children(git.map(|g| {
                        // Files-style git controls: ↑↓ (sync menu) and the branch (branch menu)
                        let view = self.active_tab().downgrade();
                        let (root, ahead, behind) = (g.root.clone(), g.ahead, g.behind);
                        let pill = |id: &'static str| {
                            h_flex()
                                .id(id)
                                .h(px(22.))
                                .px_2()
                                .gap_1()
                                .items_center()
                                .rounded(theme::RADIUS_SM)
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .active(|s| s.bg(p.pressed))
                        };
                        let (v1, r1) = (view.clone(), root.clone());
                        let changes = (!g.is_clean()).then(|| {
                            div().text_color(p.text_tertiary).child(format!("{} {}", g.files.len(), t!("değişiklik")))
                        });
                        h_flex()
                            .gap_1()
                            .items_center()
                            .children(changes)
                            .child(
                                pill("git-sync")
                                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Çek / Gönder / Eşitle"), cx))
                                    .child(Icon::new(L::ArrowDownUp).size(icon::XS))
                                    .child(format!("{behind} / {ahead}"))
                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                        crate::git_ui::sync_menu(v1.clone(), r1.clone(), ahead, behind, ev.position(), window, cx)
                                    }),
                            )
                            .child(
                                pill("git-branch")
                                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Dallar"), cx))
                                    .child(Icon::new(L::GitBranch).size(icon::XS))
                                    .child(g.branch.clone())
                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                        crate::git_ui::branch_menu(view.clone(), root.clone(), ev.position(), window, cx)
                                    }),
                            )
                    }))
                    .children(ide_button)
                    // a downloaded update: one click restarts into it
                    .children(matches!(crate::installer::state(), crate::installer::State::Ready(_)).then(|| {
                        h_flex()
                            .id("update-ready")
                            .h(px(22.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_color(p.accent)
                            .hover(|s| s.bg(p.hover))
                            .child(Icon::new(L::RefreshCw).size(icon::XS))
                            .child(t!("Güncelleme hazır"))
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yeniden başlat ve güncelle"), cx))
                            .on_click(|_, _, cx| {
                                crate::installer::restart_to_update_saving(cx);
                            })
                    }))
                    // an add-on's new version: one click installs it (Settings › Add-ons can do it by itself)
                    .children(crate::addons_page::update_waiting().map(|what| {
                        h_flex()
                            .id("addon-update")
                            .h(px(22.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_color(p.accent)
                            .hover(|s| s.bg(p.hover))
                            .child(Icon::new(L::ArrowDownToLine).size(icon::XS))
                            .child(what)
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Eklentinin yeni sürümünü kur"), cx))
                            .on_click(|_, _, cx| crate::addons_page::update_waiting_now(cx))
                    }))
                    .children(ms.filter(|_| in_folder && perf).map(|ms| format!("{ms} ms")))
                    .children(perf.then(|| render_backend_badge(p))),
            )
    }
}

/// Formats the status bar's selection summary (`"50 items selected · 4.20 GB · Total duration 1:24:15"`),
/// returning `(text, has_duration)`. Media duration still displays when folders are mixed into
/// the selection (even though byte size is omitted while `has_dir` is true).
fn format_selection_status(
    sel: usize,
    sel_size: u64,
    has_dir: bool,
    sel_dur: Option<crate::folder_view::SelectionDuration>,
) -> (String, bool) {
    let mut s = crate::i18n::items_selected(sel);
    if !has_dir && sel_size > 0 {
        s.push_str(" · ");
        s.push_str(&format::size(sel_size));
    }
    let dur_text = sel_dur.and_then(|d| {
        let secs = format::duration_secs_from_100ns(d.total_100ns)?;
        let label = if d.counted == 1 && d.total_media == 1 { t!("Süre") } else { t!("Toplam süre") };
        let mut out = format!("{label} {}", format::duration(secs));
        if d.loading {
            out.push('…');
            if d.total_media > 1 {
                out.push_str(&format!(" ({}/{})", d.counted.min(d.total_media), d.total_media));
            }
        } else if d.counted < d.total_media {
            out.push_str(&format!(" ({}/{})", d.counted, d.total_media));
        }
        Some(out)
    });
    if let Some(d) = dur_text {
        s.push_str(" · ");
        s.push_str(&d);
        (s, true)
    } else {
        (s, false)
    }
}

/// Title bar: width of the leading corner button, tab width range.
const TITLEBAR_LEAD: f32 = 32.;
const TITLEBAR_WINDOW_BUTTONS_W: f32 = 150.;
const TITLEBAR_NEW_TAB_SIZE: f32 = 28.;
const SESSION_LABEL_MAX_W: f32 = 180.;
const SESSION_ICON_SIZE: f32 = 13.;
/// New tab: the "+" box grows to a tab, then the next "+" slides out from behind it.
const TAB_ANIM_MS: u64 = 200;
const PLUS_ANIM_MS: u64 = 160;
/// Dragged files held over a tab this long open it (Explorer uses about the same).
const DRAG_HOVER_MS: u64 = 500;
const TAB_MIN_W: f32 = 72.;
/// A pinned tab: its icon and little else.
const TAB_PINNED_W: f32 = 36.;
/// A named pinned tab: its padding, icon and gap beside the name, and the most it may take (issue 1724).
const TAB_PINNED_NAMED_CHROME_W: f32 = 8. + 14. + 8. + 8.;
const TAB_PINNED_NAMED_MAX_W: f32 = 160.;
const TAB_MAX_W: f32 = 220.;
/// The column of tabs at the left (issue 1790): its width when collapsed, and the limits of the width its edge is dragged to.
const VTAB_COLLAPSED_W: f32 = 56.;
const VTAB_MIN_W: f32 = 160.;
const VTAB_MAX_W: f32 = 360.;
/// The height of one row of that column (its tabs and its "+").
const VTAB_ROW_H: f32 = 32.;

/// How wide the column of tabs at the left stands (issue 1790): the narrow strip of icons when collapsed, else the dragged width.
fn vertical_tabs_width(setting: f32, collapsed: bool) -> f32 {
    if collapsed { VTAB_COLLAPSED_W } else { setting.clamp(VTAB_MIN_W, VTAB_MAX_W) }
}
/// A tab's width besides its name: the padding, the icon and its gap, the close button and its gap.
const TAB_CHROME_W: f32 = 12. + 14. + 8. + 8. + 22. + 4. + 2.;
/// The close button and its gap, in [`TAB_CHROME_W`]: taken off when the setting hides the button.
const TAB_CLOSE_W: f32 = 22. + 8.;
/// The terminal button and its gap, on a tab that has one.
const TAB_TERMINAL_W: f32 = 22. + 8.;
const SIDEBAR_MIN: f32 = 160.;
/// Where a drag over a pinned place's row (`top`..`bottom`, pointer at `y`) would pin: before it in the top quarter (`false`),
/// after it in the bottom quarter (`true`), nowhere in between (there the drop goes into the folder).
fn pin_insert_zone(top: f32, bottom: f32, y: f32) -> Option<bool> {
    let edge = (bottom - top) / 4.;
    if y < top + edge {
        Some(false)
    } else if y >= bottom - edge {
        Some(true)
    } else {
        None
    }
}

/// `pins` with `dirs` pinned before or after `at`; a folder pinned already moves there, in the order dropped. `None` when nothing
/// changes (no folders, `at` is not pinned or is one of the dropped folders, or they are there already).
fn pins_with_inserted(pins: &[PathBuf], dirs: &[PathBuf], at: &Path, after: bool) -> Option<Vec<PathBuf>> {
    if dirs.is_empty() || dirs.iter().any(|d| d == at) {
        return None;
    }
    let mut out: Vec<PathBuf> = pins.iter().filter(|p| !dirs.contains(p)).cloned().collect();
    let ix = out.iter().position(|p| p == at)? + usize::from(after);
    let mut seen = Vec::new();
    for d in dirs {
        if !seen.contains(d) {
            seen.push(d.clone());
        }
    }
    out.splice(ix..ix, seen);
    (out != pins).then_some(out)
}

/// Where a command bar button's menu opens: under the bar (the bar's bottom edge) and at the button's left edge, whichever part of the
/// button the click landed on. The click's own x placed it before, so the menu slid along the button with the cursor (issue 1876).
///
/// `button` is the button's place in the window; each button reports it from the canvas inside it, since a mouse click carries none.
fn bar_menu_pos(button: Bounds<Pixels>, windows_theme: bool) -> Point<Pixels> {
    let bars = theme::address_row_h(windows_theme) + theme::command_bar_h(windows_theme);
    point(button.left(), theme::titlebar_h() + px(bars))
}

#[cfg(test)]
mod bar_menu_tests {
    // (not `use super::*` nor `use gpui::*`: either brings gpui's `test` attribute in, and `#[test]` expands into itself)
    use super::{bar_menu_pos, button_name, crumb_width};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn toolbar_names_leave_the_shortcut_in_the_hint() {
        assert_eq!(button_name("Çift panel  (Ctrl+Shift+D)"), "Çift panel");
        assert_eq!(button_name("لوحة المعاينة  (Alt+P)"), "لوحة المعاينة");
        assert_eq!(button_name("Filter (active)"), "Filter (active)");
    }

    /// Issue 1876: the menu of the bar's "More" and "New" buttons used to open where the cursor was, so clicking the button's right
    /// end put the menu there. It stands on the button's left edge, so the same button always opens the menu in the same place.
    #[test]
    fn a_command_bar_menu_opens_on_its_buttons_left_edge() {
        let more = Bounds::new(point(px(512.), px(100.)), size(px(46.), px(32.)));
        assert_eq!(f32::from(bar_menu_pos(more, false).x), 512., "the menu's left edge is the button's, not the click's");
        // (a button further right, and the bar's other look: still its own left edge, under the bar)
        let new = Bounds::new(point(px(96.), px(100.)), size(px(84.), px(32.)));
        assert_eq!(f32::from(bar_menu_pos(new, true).x), 96., "each button opens its own menu on its own edge");
    }

    /// Issue 895: a folder name is measured as drawn, so a name of wide letters takes its real room in the address bar.
    #[test]
    fn a_crumb_takes_its_measured_name_and_its_chevron() {
        assert_eq!(crumb_width(84.), 114.);
        assert_eq!(crumb_width(0.), 30.);
    }
}

#[cfg(test)]
mod pin_insert_tests {
    // (not `use super::*`: that brings gpui's `test` attribute into scope and #[test] expands into itself)
    use super::{pin_insert_zone, pins_with_inserted};
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn the_quarters_of_a_row_pin_before_and_after_it() {
        assert_eq!(pin_insert_zone(100., 132., 100.), Some(false));
        assert_eq!(pin_insert_zone(100., 132., 107.9), Some(false));
        assert_eq!(pin_insert_zone(100., 132., 108.), None);
        assert_eq!(pin_insert_zone(100., 132., 123.9), None);
        assert_eq!(pin_insert_zone(100., 132., 124.), Some(true));
        assert_eq!(pin_insert_zone(100., 132., 131.9), Some(true));
    }

    #[test]
    fn folders_are_pinned_where_they_are_dropped() {
        let pins = [p(r"C:\a"), p(r"C:\b"), p(r"C:\c")];
        assert_eq!(pins_with_inserted(&pins, &[p(r"D:\x")], &p(r"C:\b"), false), Some(vec![p(r"C:\a"), p(r"D:\x"), p(r"C:\b"), p(r"C:\c")]));
        assert_eq!(pins_with_inserted(&pins, &[p(r"D:\x")], &p(r"C:\b"), true), Some(vec![p(r"C:\a"), p(r"C:\b"), p(r"D:\x"), p(r"C:\c")]));
        assert_eq!(pins_with_inserted(&pins, &[p(r"D:\x")], &p(r"C:\a"), false), Some(vec![p(r"D:\x"), p(r"C:\a"), p(r"C:\b"), p(r"C:\c")]));
        assert_eq!(pins_with_inserted(&pins, &[p(r"D:\x")], &p(r"C:\c"), true), Some(vec![p(r"C:\a"), p(r"C:\b"), p(r"C:\c"), p(r"D:\x")]));
        // two at once keep their order
        assert_eq!(
            pins_with_inserted(&pins, &[p(r"D:\x"), p(r"D:\y")], &p(r"C:\a"), true),
            Some(vec![p(r"C:\a"), p(r"D:\x"), p(r"D:\y"), p(r"C:\b"), p(r"C:\c")])
        );
    }

    #[test]
    fn a_pinned_folder_moves_and_nothing_else_changes() {
        let pins = [p(r"C:\a"), p(r"C:\b"), p(r"C:\c")];
        assert_eq!(pins_with_inserted(&pins, &[p(r"C:\c")], &p(r"C:\a"), false), Some(vec![p(r"C:\c"), p(r"C:\a"), p(r"C:\b")]));
        assert_eq!(pins_with_inserted(&pins, &[p(r"C:\b")], &p(r"C:\a"), true), None, "already there");
        assert_eq!(pins_with_inserted(&pins, &[p(r"C:\b")], &p(r"C:\b"), true), None, "onto itself");
        assert_eq!(pins_with_inserted(&pins, &[], &p(r"C:\a"), true), None, "no folders");
        assert_eq!(pins_with_inserted(&pins, &[p(r"D:\x")], &p(r"D:\gone"), true), None, "not pinned");
    }
}

/// Which sidebar slots hold the Recycle Bin and unpinned HyperDownload (PR 847).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SidebarBinLayout {
    recycle_in_pinned: bool,
    recycle_in_list: bool,
    recycle_at_bottom: bool,
    hd_in_list: bool,
    hd_at_bottom: bool,
}

fn sidebar_bin_layout(
    place: crate::settings::SidebarRecyclePlace,
    recycle_shown: bool,
    hd_installed: bool,
    hd_top: bool,
) -> SidebarBinLayout {
    use crate::settings::SidebarRecyclePlace as P;
    let hd_unpinned = hd_installed && !hd_top;
    SidebarBinLayout {
        recycle_in_pinned: recycle_shown && place == P::Pinned,
        recycle_in_list: recycle_shown && place == P::List,
        recycle_at_bottom: recycle_shown && place == P::Bottom,
        hd_in_list: hd_unpinned && place == P::List,
        hd_at_bottom: hd_unpinned && place != P::List,
    }
}

/// What a drop on the sidebar's Recycle Bin sends into it (issue 1936): local items only. A remote item has no bin here
/// and an item already in the bin stays where it is.
fn recycle_drop_items(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|p| !rf_win::ftp::is_remote(p) && !rf_win::recycle::in_bin(p)).cloned().collect()
}

/// `None` is the virtual bin, never a path passed to file or bookmark operations.
/// Resolve identities again at drop time because Places refreshes asynchronously.
fn reordered_sidebar_pins(
    pins: &[PathBuf], bin: bool, position: Option<usize>, from: Option<&Path>, to: Option<&Path>,
) -> Option<(Vec<PathBuf>, Option<usize>)> {
    let mut rows: Vec<Option<PathBuf>> = pins.iter().cloned().map(Some).collect();
    if bin {
        rows.insert(position.unwrap_or(rows.len()).min(rows.len()), None);
    }
    let from = rows.iter().position(|p| p.as_deref() == from)?;
    let to = rows.iter().position(|p| p.as_deref() == to)?;
    if from == to { return None; }
    let row = rows.remove(from);
    rows.insert(to, row);
    let position = rows.iter().position(Option::is_none).filter(|i| *i + 1 < rows.len());
    Some((rows.into_iter().flatten().collect(), position))
}

#[cfg(test)]
mod recycle_pin_order_tests {
    use super::{recycle_drop_items, reordered_sidebar_pins, sidebar_bin_layout, SidebarBinLayout};
    use crate::settings::SidebarRecyclePlace;
    use std::path::{Path, PathBuf};

    #[test]
    fn recycle_bin_appears_in_exactly_one_place_or_nowhere_when_hidden() {
        assert_eq!(
            sidebar_bin_layout(SidebarRecyclePlace::Bottom, true, true, false),
            SidebarBinLayout { recycle_in_pinned: false, recycle_in_list: false, recycle_at_bottom: true, hd_in_list: false, hd_at_bottom: true },
        );
        assert_eq!(
            sidebar_bin_layout(SidebarRecyclePlace::List, true, true, false),
            SidebarBinLayout { recycle_in_pinned: false, recycle_in_list: true, recycle_at_bottom: false, hd_in_list: true, hd_at_bottom: false },
        );
        assert_eq!(
            sidebar_bin_layout(SidebarRecyclePlace::Pinned, true, true, false),
            SidebarBinLayout { recycle_in_pinned: true, recycle_in_list: false, recycle_at_bottom: false, hd_in_list: false, hd_at_bottom: true },
        );
        assert_eq!(
            sidebar_bin_layout(SidebarRecyclePlace::Pinned, true, false, false),
            SidebarBinLayout { recycle_in_pinned: true, recycle_in_list: false, recycle_at_bottom: false, hd_in_list: false, hd_at_bottom: false },
        );
        for place in [SidebarRecyclePlace::Bottom, SidebarRecyclePlace::List, SidebarRecyclePlace::Pinned] {
            let layout = sidebar_bin_layout(place, false, true, true);
            assert!(!layout.recycle_in_pinned && !layout.recycle_in_list && !layout.recycle_at_bottom);
            assert!(!layout.hd_in_list && !layout.hd_at_bottom);
        }
    }

    #[test]
    fn a_drop_on_the_bin_takes_local_items_only() {
        let paths = vec![
            PathBuf::from(r"C:\Users\a\Desktop\report.txt"),
            PathBuf::from("ftp://example.com/report.txt"),
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21\$RABC123.txt"),
        ];
        assert_eq!(recycle_drop_items(&paths), [PathBuf::from(r"C:\Users\a\Desktop\report.txt")]);
        assert!(recycle_drop_items(&[]).is_empty());
    }

    #[test]
    fn recycle_bin_moves_to_top_middle_and_back_to_bottom() {
        let pins: Vec<_> = ["A", "B", "C"].into_iter().map(PathBuf::from).collect();
        let (same, top) = reordered_sidebar_pins(&pins, true, None, None, Some(Path::new("A"))).unwrap();
        assert_eq!(same, pins);
        assert_eq!(top, Some(0));
        let (same, middle) = reordered_sidebar_pins(&pins, true, top, None, Some(Path::new("B"))).unwrap();
        assert_eq!(same, pins);
        assert_eq!(middle, Some(2));
        let (same, bottom) = reordered_sidebar_pins(&pins, true, middle, None, Some(Path::new("C"))).unwrap();
        assert_eq!(same, pins);
        assert_eq!(bottom, None);
    }

    #[test]
    fn folders_can_move_across_or_onto_the_bin() {
        let pins: Vec<_> = ["A", "B", "C"].into_iter().map(PathBuf::from).collect();
        let (moved, position) = reordered_sidebar_pins(&pins, true, Some(1), Some(Path::new("A")), Some(Path::new("C"))).unwrap();
        assert_eq!(moved, [PathBuf::from("B"), PathBuf::from("C"), PathBuf::from("A")]);
        assert_eq!(position, Some(0));
        let (moved, position) = reordered_sidebar_pins(&pins, true, None, Some(Path::new("A")), None).unwrap();
        assert_eq!(moved, [PathBuf::from("B"), PathBuf::from("C"), PathBuf::from("A")]);
        assert_eq!(position, Some(2));
    }

    #[test]
    fn stale_positions_and_missing_targets_are_safe() {
        let pins: Vec<_> = ["A", "B"].into_iter().map(PathBuf::from).collect();
        assert_eq!(reordered_sidebar_pins(&pins, true, Some(99), None, Some(Path::new("A"))).unwrap().1, Some(0));
        assert!(reordered_sidebar_pins(&pins, true, None, None, Some(Path::new("gone"))).is_none());
        assert!(reordered_sidebar_pins(&pins, true, None, None, None).is_none());
        assert!(reordered_sidebar_pins(&[], true, None, None, None).is_none());
        assert!(reordered_sidebar_pins(&pins, false, None, None, Some(Path::new("A"))).is_none());
        assert_eq!(reordered_sidebar_pins(&pins, false, None, Some(Path::new("A")), Some(Path::new("B"))).unwrap().0,
            [PathBuf::from("B"), PathBuf::from("A")]);
    }
}

/// The four density choices reduce the look's base height by 0, 4, 8 or 12 px.
fn sidebar_row_height(base: f32, compact: bool, medium: bool, extra_compact: bool) -> f32 {
    base - if extra_compact { 12. } else if compact { 8. } else if medium { 4. } else { 0. }
}

#[cfg(test)]
mod sidebar_density_tests {
    use super::sidebar_row_height;

    #[test]
    fn all_four_densities_keep_their_spacing_in_each_look() {
        for base in [32., 36.] {
            assert_eq!(sidebar_row_height(base, false, false, false), base);
            assert_eq!(sidebar_row_height(base, false, true, false), base - 4.);
            assert_eq!(sidebar_row_height(base, true, false, false), base - 8.);
            assert_eq!(sidebar_row_height(base, false, false, true), base - 12.);
            assert_eq!(sidebar_row_height(base, true, true, true), base - 12.);
        }
    }
}
/// The icons-only sidebar, and the width below which a drag collapses to it.
const RAIL_W: f32 = 56.;
/// The full sidebar's way out of the rail: the spring's time and how far it swings past its place (a little: it is a panel, not a
/// toy); and the time of its way back in, which has no swing.
const RAIL_OUT_MS: u64 = 240;
const RAIL_BOUNCE: f32 = 0.18;
const RAIL_IN_MS: u64 = 130;

fn titlebar_content_width(viewport_width: f32, vertical_tabs_width: f32) -> f32 {
    (viewport_width - vertical_tabs_width - TITLEBAR_WINDOW_BUTTONS_W).max(0.)
}

fn session_label_max_width(viewport_width: f32, control_margin: f32) -> f32 {
    (titlebar_tabs_width(viewport_width, None, control_margin) - TAB_MIN_W - control_margin).clamp(0., SESSION_LABEL_MAX_W)
}

fn titlebar_session_label_max_width(
    viewport_width: f32,
    vertical_tabs_width: f32,
    vertical_tabs: bool,
    control_margin: f32,
) -> f32 {
    if vertical_tabs {
        (titlebar_content_width(viewport_width, vertical_tabs_width) - TITLEBAR_LEAD - control_margin).clamp(0., SESSION_LABEL_MAX_W)
    } else {
        session_label_max_width(viewport_width, control_margin)
    }
}

fn session_label_natural_width(text_width: f32, padding: f32, gap: f32) -> f32 {
    text_width + SESSION_ICON_SIZE + gap + 2. * padding + 2.
}

fn equal_tab_width(strip_width: f32, tabs: usize, gap: f32) -> f32 {
    (strip_width / tabs.max(1) as f32 - gap).clamp(TAB_MIN_W, TAB_MAX_W)
}

fn titlebar_tabs_width(viewport_width: f32, session_label_width: Option<f32>, control_margin: f32) -> f32 {
    let titlebar_width = titlebar_content_width(viewport_width, 0.);
    let session_label_width = session_label_width.map_or(0., |width| width + control_margin);
    (titlebar_width - TITLEBAR_LEAD - TITLEBAR_NEW_TAB_SIZE - control_margin - session_label_width).max(0.)
}

fn should_scroll_active_tab(last_scrolled_tab: Option<usize>, active_tab: usize, last_strip_width: f32, strip_width: f32) -> bool {
    last_scrolled_tab != Some(active_tab) || strip_width < last_strip_width
}

/// The width of the sidebar that is coming out of the rail, for how far out it is (0: the rail's own width, 1: the full width;
/// past 1 while the spring swings, by a few px). Never narrower than the rail.
impl Workspace {
    /// One look at the pointer on the rail (`pos`: window coordinates): the full sidebar opens once it has kept within
    /// `INTENT_SLACK` units of one place for `INTENT_MS` (`rf_win::dock::thin::Intent`, the Dock's rule).
    fn rail_intent_look(&mut self, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let s = window.scale_factor();
        let (x, y) = ((f32::from(pos.x) * s) as i32, (f32::from(pos.y) * s) as i32);
        let slack = (rf_win::dock::thin::INTENT_SLACK * s).round() as i32;
        if self.rail_intent.inside(rf_win::process_age_ms(), x, y, slack) {
            self.open_rail_peek(window, cx);
        }
    }

    /// The full sidebar comes out over the content.
    fn open_rail_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.rail_peek[1] {
            // before the sidebar covers it: a column near the rail's left edge, clear of the icons
            let s = window.scale_factor();
            let height = f32::from(window.viewport_size().height);
            let at = |v: f32| (v * s) as i32;
            let dark = Palette::for_window(window).dark;
            // (over glass the screen shows the desktop behind the window, not the window's tint; before a new dialog finishes
            // presenting, it can show the caller app behind it, issue 851)
            self.rail_peek_bg = rf_win::window::screen_color(crate::look::window::hwnd_of(window), at(3.), at(110.), at(height - 60.))
                .filter(|_| self.glass_hwnd == 0)
                .map(|[r, g, b]| Hsla::from(gpui::rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))))
                .filter(|c| rail_peek_color_matches(*c, dark));
        }
        self.rail_peek[0] = true;
        cx.notify();
    }
}

fn rail_peek_width(full: f32, shown: f32) -> f32 {
    (RAIL_W + (full - RAIL_W) * shown).max(RAIL_W)
}

/// Whether a colour sampled off the screen behind the rail matches this window's theme.
/// When a file dialog opens over an app of the opposite theme and the pointer is already over the rail
/// before DWM finishes presenting the dialog, `screen_color` can read the caller app behind it (issue 851).
fn rail_peek_color_matches(c: Hsla, dark: bool) -> bool {
    if dark { c.l < 0.45 } else { c.l > 0.55 }
}

/// How far the floating sidebar (`rail-peek`) extends past the rail over the content area.
fn rail_peek_overlap(full: f32, shown: f32) -> f32 {
    (rail_peek_width(full, shown) - RAIL_W).max(0.)
}

/// Background of the floating sidebar (`rail-peek`): over HyperGlass it keeps `content_bg`'s surface wash so the glass shows through;
/// over Mica / Solid it stays opaque (`sampled` from the rail, or opaque `content_bg`) so the content underneath does not bleed through.
fn rail_peek_bg_color(glass_on: bool, sampled: Option<Hsla>, content_bg: Hsla) -> Hsla {
    if glass_on {
        content_bg
    } else {
        sampled.unwrap_or(Hsla { a: 1., ..content_bg })
    }
}
const RAIL_SNAP: f32 = 120.;
/// The widest a saved sidebar width is taken; while it is dragged it may grow as far as the list keeps its minimum width.
const SIDEBAR_MAX: f32 = 2400.;
/// How wide the sidebar may be dragged in a window this wide: the list keeps its minimum width (issue 3177).
fn sidebar_drag_max(viewport_w: f32) -> f32 {
    (viewport_w - rf_core::previewpane::LIST_MIN_W).clamp(SIDEBAR_MIN, SIDEBAR_MAX)
}
const PREVIEW_MIN: f32 = 220.;
/// The widest a saved preview width is taken. While it is dragged the pane may grow as far as the list keeps its own minimum width
/// (720 px used to be the end: too narrow to read a whole PDF page, a user asked on Threads, 2026-11-18).
const PREVIEW_MAX: f32 = 2400.;

/// Drag payloads for the pane edges.
#[derive(Clone)]
struct ResizeSidebar;
/// The right edge of the column of tabs at the left (issue 1790).
#[derive(Clone)]
struct ResizeVtabs;
#[derive(Clone)]
struct ResizePreview;
/// The divider between the two panes of a split tab.
#[derive(Clone)]
struct ResizeSplit;

/// The least and the most of a split tab the first pane may take.
const SPLIT_MIN: f32 = 0.15;
const SPLIT_MAX: f32 = 0.85;

/// The first pane's share for a pointer at `at` between `start` and `start + size` (the tab's left and width, or top and height).
fn split_share(at: f32, start: f32, size: f32) -> f32 {
    if size <= 0.0 { 0.5 } else { ((at - start) / size).clamp(SPLIT_MIN, SPLIT_MAX) }
}

struct ResizeGhost;
impl Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A thin invisible strip on a pane edge (`left` = on the pane's left edge) that starts a resize.
fn resize_handle<T: Clone + 'static>(id: &'static str, payload: T, left: bool) -> impl IntoElement {
    div()
        .id(id)
        .absolute()
        .top_0()
        .h_full()
        .w(px(6.))
        .when(left, |d| d.left(px(-3.)))
        // the sidebar's right edge: stay inside it, the content card is painted on top
        .when(!left, |d| d.right_0())
        .cursor_col_resize()
        // the press is the handle's alone: it reached the list and the preview under the handle too, which started a selection box
        // and dropped the previewed file (issue 202: "Resizing the preview pane ... starts selecting things and cancels the preview")
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_drag(payload, |_, _, _, cx| cx.new(|_| ResizeGhost))
}

/// Format the full path only when the pointer rests on a tab (issue 162).
fn tab_tip(path: Option<&Path>, pinned: bool, custom: Option<&str>, shown: &SharedString) -> SharedString {
    match (path, pinned, custom) {
        (Some(dir), true, Some(name)) => format!("{name} - {}", dir.display()).into(),
        (Some(dir), _, _) => dir.to_string_lossy().as_ref().into(),
        (None, _, _) => shown.clone(),
    }
}

/// A folder path as a tab shows it (issue 3323): whole while it fits, else its root and as much of its end as fits, with an
/// ellipsis for the folders left out. Whole folder names are kept while they fit; a last folder wider than the tab is cut from
/// its front too, so the end of the name still shows. The drive or share stays, so two tabs can still be told by where they are.
fn tab_path_shown(path: &str, max_w: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(path) <= max_w {
        return path.to_string();
    }
    let root_end = if path.starts_with(r"\\") {
        // a share: \\server\share\ keeps both names
        let mut ends = path.match_indices('\\').map(|(i, _)| i + 1);
        ends.nth(3).unwrap_or(path.len())
    } else if path.as_bytes().get(1) == Some(&b':') {
        // a drive: C:\ keeps the letter and its slash
        if path.as_bytes().get(2) == Some(&b'\\') { 3 } else { 2 }
    } else if path.starts_with('/') {
        1
    } else {
        0
    };
    let root = &path[..root_end.min(path.len())];
    let shown = |suffix: &str| format!("{root}…{suffix}");
    // the longest run of whole folders from the end that fits
    for (i, _) in path.match_indices(|c| c == '\\' || c == '/') {
        if i < root_end {
            continue;
        }
        let candidate = shown(&path[i..]);
        if measure(&candidate) <= max_w {
            return candidate;
        }
    }
    // even the last folder is too wide: keep the longest end of the path that fits, on a character boundary
    let starts: Vec<usize> = path.char_indices().map(|(i, _)| i).filter(|&i| i >= root_end).collect();
    let (mut lo, mut hi) = (0usize, starts.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if measure(&shown(&path[starts[mid]..])) <= max_w {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    match starts.get(lo) {
        Some(&i) => shown(&path[i..]),
        None => shown(""),
    }
}

/// For each tab's folder, the name of a folder above it that tells it apart from the other tabs' folders of the same name (issue 243:
/// two "Programs" tabs, one under ProgramData and one under the user's AppData): the nearest level whose name differs, up to five
/// levels; `None` for a tab whose folder name no other tab has, and for places that are no folder.
pub(crate) fn tab_hints(paths: &[Option<PathBuf>]) -> Vec<Option<String>> {
    use std::collections::HashMap;
    let mut hints = vec![None; paths.len()];
    if paths.len() < 2 {
        return hints;
    }
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let level = |p: &Path, up: usize| -> Option<String> { p.ancestors().nth(up).and_then(|a| a.file_name().or_else(|| a.to_str().map(std::ffi::OsStr::new))).map(|n| n.to_string_lossy().trim_end_matches('\\').to_string()) };
    // Group same-named folders once instead of folding every other name for every tab on every render.
    let mut groups: HashMap<String, Vec<(usize, &Path)>> = HashMap::new();
    for (i, path) in paths.iter().enumerate() {
        if let Some(path) = path.as_deref() {
            if let Some(key) = name(path) {
                groups.entry(key).or_default().push((i, path));
            }
        }
    }
    for group in groups.into_values().filter(|g| g.len() > 1) {
        // Repeated tabs of the same path do not need to distinguish one another.
        // The original path comparison ignores ASCII case only; the encoded byte key does too.
        let mut distinct: HashMap<Vec<u8>, Vec<(usize, &Path)>> = HashMap::new();
        for (i, path) in group {
            distinct.entry(path.as_os_str().as_encoded_bytes().to_ascii_lowercase()).or_default().push((i, path));
        }
        if distinct.len() < 2 {
            continue;
        }
        let mut unresolved = distinct.len();
        for up in 1..=5 {
            let mut counts: HashMap<String, usize> = HashMap::new();
            let levels: Vec<_> = distinct.values().map(|tabs| {
                let key = level(tabs[0].1, up).map(|s| s.to_ascii_lowercase());
                if let Some(key) = &key {
                    *counts.entry(key.clone()).or_default() += 1;
                }
                (tabs, key)
            }).collect();
            for (tabs, key) in levels {
                if hints[tabs[0].0].is_none() && key.as_ref().is_some_and(|key| counts.get(key) == Some(&1)) {
                    // Keep each tab's own spelling, even if another tab of the same path has different case.
                    for &(i, path) in tabs {
                        hints[i] = level(path, up);
                    }
                    unresolved -= 1;
                }
            }
            if unresolved == 0 {
                break;
            }
        }
    }
    hints
}

/// What a screen reader says for an icon-only button: its tooltip without the key ("Geri  (Alt+←)" is "Geri"), the same words a
/// sighted user gets on hover.
fn button_name(tooltip: &str) -> &str {
    tooltip.split("  (").next().unwrap_or_default().trim()
}

fn accessible_name(tooltip: &str) -> SharedString {
    SharedString::new(button_name(tooltip))
}

/// Toolbar tooltips (with shortcuts).
fn tooltip_text(id: &str) -> &'static str {
    match id {
        "back" => t!("Geri  (Alt+←)"),
        "fwd" => t!("İleri  (Alt+→)"),
        "up" => t!("Üst klasör  (Alt+↑)"),
        "refresh" => t!("Yenile  (F5)"),
        "settings" => t!("Ayarlar"),
        "hidden" => t!("Gizli öğeleri göster/gizle  (Ctrl+H)"),
        "terminal" => t!("Terminalde aç"),
        "terminaladmin" => t!("Terminalde yönetici olarak aç"),
        "sort" => t!("Sıralama ve gruplama"),
        "v-details" => t!("Detaylar  (Ctrl+Shift+1)"),
        "v-grid" => t!("Izgara  (Ctrl+Shift+2)"),
        "v-cols" => t!("Sütunlar  (Ctrl+Shift+3)"),
        "v-dual" => t!("Çift panel  (Ctrl+Shift+D)"),
        "v-preview" => t!("Önizleme paneli  (Alt+P)"),
        "v-shelf" => t!("Raf"),
        _ => "",
    }
}

/// Opens the files among `paths` in the text editor `editor` (Settings; empty: Notepad). Folders are left out. Notepad takes one
/// file a run, so it is started once per file (at most 20); any other editor gets them all in one run (they open as its tabs).
pub fn edit_in_text_editor(paths: Vec<PathBuf>, editor: String) {
    std::thread::spawn(move || {
        let files: Vec<PathBuf> = paths.into_iter().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file())).collect();
        if files.is_empty() {
            return;
        }
        // (Linux has no Notepad: the desktop's program for plain text; before, F4 started notepad.exe there and nothing opened, and
        // a "notepad.exe" picked then from Settings' old button counts as no choice)
        #[cfg(target_os = "linux")]
        if editor.is_empty() || Path::new(&editor).file_name().is_some_and(|n| n.eq_ignore_ascii_case("notepad.exe")) {
            if let Err(e) = rf_win::openwith::open_in_text_editor(&files) {
                log::warn!("edit in text editor: {e:#}");
            }
            return;
        }
        let notepad = editor.is_empty() || Path::new(&editor).file_name().is_some_and(|n| n.eq_ignore_ascii_case("notepad.exe"));
        let program = if editor.is_empty() { "notepad.exe".to_string() } else { editor };
        let runs: Vec<Vec<PathBuf>> = if notepad { files.into_iter().take(20).map(|f| vec![f]).collect() } else { vec![files] };
        for run in runs {
            // (the folder of the first file is the editor's working folder, as Explorer gives it)
            let dir = run[0].parent().map(Path::to_path_buf);
            let mut cmd = std::process::Command::new(&program);
            cmd.args(&run);
            if let Some(d) = dir {
                cmd.current_dir(d);
            }
            if let Err(e) = cmd.spawn() {
                log::warn!("edit in text editor ({program}): {e}");
                return;
            }
        }
    });
}

/// VS Code's `code` launcher as the PATH has it (`code.cmd`, `code.exe`, `code.bat`, in that order within each folder): only the PATH's
/// absolute folders, never the current folder.
fn code_on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).find_map(|d| ["code.cmd", "code.exe", "code.bat"].iter().map(|n| d.join(n)).find(|p| p.is_file()))
}

/// Drop onto a sidebar entry / breadcrumb segment: Explorer rules (same volume = move).
/// Opens `dir` in the user's editor (`ide` path, else VS Code's `code` launcher).
pub fn open_in_ide(dir: PathBuf, ide: String) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        #[cfg(windows)]
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let r = if ide.is_empty() {
            // "automatic": the first of the editors we know that is installed (`rf_win::editors`; looked for here, on this thread)
            match rf_win::editors::installed().first() {
                Some(editor) => std::process::Command::new(&editor.exe).arg(&dir).spawn(),
                // None of them: `code` on the PATH, as it always was. Looked for on the PATH only and started by its full path, with the
                // folder as an argument: `cmd /c code .` run inside the folder found a `code.cmd` or `code.exe` IN that folder first (cmd
                // searches the current folder before the PATH), so opening a downloaded folder could run a program it carried
                // (reported privately).
                None => match code_on_path() {
                    Some(code) => {
                        let mut command = std::process::Command::new(code);
                        command.arg(&dir);
                        #[cfg(windows)]
                        command.creation_flags(CREATE_NO_WINDOW);
                        command.spawn()
                    }
                    None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no editor found and no `code` on the PATH")),
                },
            }
        } else {
            std::process::Command::new(&ide).arg(&dir).spawn()
        };
        if let Err(e) = r {
            log::warn!("open in editor: {e}");
        }
    });
}

/// The height of every part of the address bar's path (the home button, the chevrons, the folders): one height, so each is clickable over
/// all it lights up (issue 835: the home button and the chevrons were shorter than the folders).
const CRUMB_H: f32 = 24.0;

/// The room one address bar folder takes: its measured name plus the chevron before it and the padding around it (issue 895).
fn crumb_width(text_width: f32) -> f32 {
    text_width + 30.
}

pub(crate) fn drop_files(paths: &ExternalPaths, dest: PathBuf, cx: &mut App) {
    drop_files_then(paths, dest, cx, |_| {});
}

/// [`drop_files`], then `after` once the transfer is over (a phone's folder is read again: nothing watches it).
pub(crate) fn drop_files_then(paths: &ExternalPaths, dest: PathBuf, cx: &mut App, after: impl FnOnce(&mut App) + 'static) {
    let sources: Vec<PathBuf> = paths.paths().to_vec();
    if sources.is_empty() {
        return;
    }
    // Members dragged out of an archive arrive as the copies they were extracted to in TEMP, so the check for a drop into the items'
    // own folder (`drop_with_keys`) did not know them: let go in the archive folder they came from, they were added to it a second
    // time as "x (2)". Told by the members themselves, such a drop does nothing, as it does for files in a plain folder.
    if crate::archive_view::dragged_members(&sources).is_some_and(|m| rf_win::dnd::is_invalid_drop(&m, &dest)) {
        return;
    }
    // items of the Recycle Bin, dragged from our bin page or from File Explorer's (issue 1817): the drop names their `$R` entries, so
    // the shell restores them here under their own names (`rf_win::recycle::drop_into`); our engine would move them as `$R…`
    if sources.iter().any(|p| rf_win::recycle::in_bin(p)) {
        rf_win::sta::run(move |owner| {
            if let Err(e) = rf_win::recycle::drop_into(owner, &dest, &sources) {
                log::warn!("drop from the Recycle Bin: {e:#}");
            }
        });
        after(cx);
        return;
    }
    // dragged with the right button: asked first, as File Explorer asks (discussion 528)
    #[cfg(windows)]
    if gpui_platform_windows::dnd_hint::right_button() {
        ask_drop(sources, dest, Box::new(after), cx);
        return;
    }
    #[cfg(windows)]
    let (ctrl, shift, alt) = unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
        (GetAsyncKeyState(VK_CONTROL.0 as i32) < 0, GetAsyncKeyState(VK_SHIFT.0 as i32) < 0, GetAsyncKeyState(VK_MENU.0 as i32) < 0)
    };
    #[cfg(not(windows))]
    let (ctrl, shift, alt) = (false, false, false);
    drop_with_keys(sources, dest, ctrl, shift, alt, after, cx);
}

/// What a right-button drop asks for, File Explorer's choices: Copy here, Move here, Create shortcuts here, Cancel. The menu opens
/// where the items were let go; the source's allowed effects are kept for the choice (a copy-only source cannot be moved).
#[cfg(windows)]
fn ask_drop(sources: Vec<PathBuf>, dest: PathBuf, after: Box<dyn FnOnce(&mut App)>, cx: &mut App) {
    use crate::fluent_menu::{self, MenuIcon};
    let allowed = gpui_platform_windows::dnd_hint::allowed();
    let after = std::rc::Rc::new(std::cell::RefCell::new(Some(after)));
    let item = |label: &'static str, icon: L, keys: (bool, bool, bool)| {
        let (sources, dest, after) = (sources.clone(), dest.clone(), after.clone());
        fluent_menu::Item::action(label, MenuIcon::Lucide(icon), move |_, cx| {
            let Some(after) = after.borrow_mut().take() else { return };
            let (ctrl, shift, alt) = keys;
            drop_with_keys(sources.clone(), dest.clone(), ctrl, shift, alt, after, cx);
        })
    };
    let mut items = vec![item(t!("Buraya kopyala"), L::Copy, (true, false, false))];
    if allowed & gpui_platform_windows::dnd_hint::MOVE != 0 {
        items.push(item(t!("Buraya taşı"), L::Scissors, (false, true, false)));
    }
    if allowed & gpui_platform_windows::dnd_hint::LINK != 0 && !rf_win::ftp::is_remote(&dest) {
        items.push(item(t!("Kısayolları burada oluştur"), L::Link, (false, false, true)));
    }
    items.push(fluent_menu::Item::Separator);
    items.push(fluent_menu::Item::action(t!("İptal"), MenuIcon::Lucide(L::X), |_, _| {}));
    // The drop is handled while our own drag may still be ending on its thread. The menu waits for that thread to part from the
    // window input and then for one more frame. A menu opened sooner is closed by the parting (issue 2714).
    cx.spawn(async move |cx| {
        let began = std::time::Instant::now();
        while rf_win::dnd::our_drag_running() && began.elapsed() < std::time::Duration::from_secs(5) {
            cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
        }
        cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
        let _ = cx.update(|cx| {
            // The window under the cursor is found here rather than at drop time: while the drop is
            // being handled this window is mid-update and taken out of the window map, so updating it
            // then fails. With only one window open that meant the menu never appeared. Once the drag
            // has parted the window is back in the map and can be updated.
            if let Some((handle, at)) = window_under_cursor(cx) {
                let _ = handle.update(cx, |_, window, cx| {
                    fluent_menu::show(fluent_menu::Menu { quick: Vec::new(), items }, at, window, cx);
                });
            }
        });
    })
    .detach();
}

/// The window under the pointer and the pointer's place in it (window coordinates).
#[cfg(windows)]
fn window_under_cursor(cx: &mut App) -> Option<(AnyWindowHandle, Point<Pixels>)> {
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.ok()?;
    // The menu belongs to the window that is really on top under the pointer. The bounds test alone returns
    // whichever window comes first in the list, so with two windows overlapping under the cursor the one
    // behind was chosen and showing its menu took that window's focus. WindowFromPoint respects the z-order;
    // a window is the target only when it is that window. When none of ours is on top (an overlay or another
    // app took the point) the old bounds-based choice is kept as a fallback so the menu still appears.
    let top = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(p) };
    let mut fallback: Option<(AnyWindowHandle, Point<Pixels>)> = None;
    for h in cx.windows() {
        let hit = h
            .update(cx, |_, window, _| {
                // A hidden window cannot take the drop or show the menu (issue 2714).
                let hwnd = crate::look::window::hwnd_of(window);
                let shown = hwnd == 0
                    || unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(windows::Win32::Foundation::HWND(hwnd as *mut _)) }.as_bool();
                let s = window.scale_factor().max(0.01);
                let b = window.bounds();
                let at = point(px(p.x as f32 / s) - b.origin.x, px(p.y as f32 / s) - b.origin.y);
                let inside = shown && at.x >= px(0.) && at.y >= px(0.) && at.x < b.size.width && at.y < b.size.height;
                let is_top = hwnd != 0 && windows::Win32::Foundation::HWND(hwnd as *mut _) == top;
                (inside, is_top, at)
            })
            .ok();
        if let Some((inside, is_top, at)) = hit {
            if !inside {
                continue;
            }
            if is_top {
                return Some((h, at));
            }
            if fallback.is_none() {
                fallback = Some((h, at));
            }
        }
    }
    fallback
}

/// [`drop_files_then`] with the keys decided: Ctrl copies, Shift moves, Alt (or Ctrl+Shift) makes shortcuts, none: the usual rule.
fn drop_with_keys(sources: Vec<PathBuf>, dest: PathBuf, ctrl: bool, shift: bool, alt: bool, after: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    // Alt or Ctrl+Shift: shortcuts to the items, made in the folder (a phone's or an FTP folder takes no shortcut: the items go as usual)
    if crate::ops::drop_makes_links(ctrl, shift, alt, gpui_platform_windows::dnd_hint::allowed()) && !rf_win::ftp::is_remote(&dest) && dest.is_dir() {
        cx.spawn(async move |cx| {
            cx.background_spawn(async move { crate::ops::make_shortcuts(&sources, &dest) }).await;
            cx.update(after);
        })
        .detach();
        return;
    }
    // (a copy into the items' own folder is a duplicate of them, issue 219; a move there is nothing)
    if rf_win::dnd::is_invalid_drop_as(&sources, &dest, crate::ops::drop_transfer(&sources, &dest, ctrl, shift)) {
        return;
    }
    let staged = staged_drop_dir(&sources, &std::env::temp_dir());
    let (sources, held) = hold_archiver_drop(sources, &std::env::temp_dir());
    let held = held.or(staged);
    let kind = crate::ops::drop_transfer(&sources, &dest, ctrl, shift);
    let count = sources.len();
    crate::status_center::transfer_then(cx, kind, sources, dest, move |arrived, cx| {
        // what was kept for the transfer goes once every item has arrived (a Discord report, 2026-12-01: 20.7 GB of a game's
        // extracted files stayed in TEMP after they had been copied to another drive). A transfer that did not finish leaves them
        // for a day (`sweep_old_drops`): the archiver's own copy is gone by then.
        if let Some(here) = held.filter(|_| arrived.len() >= count) {
            std::thread::spawn(move || match std::fs::remove_dir_all(&here) {
                Ok(()) => log::info!("drop staging: {} cleaned up", here.display()),
                Err(e) => log::warn!("drop staging: could not clean up {}: {e}", here.display()),
            });
        }
        after(cx)
    });
}

/// The one staging folder under TEMP\rustyfiles-drop that every source sits in. Virtual files are written there at the drop
/// (issue 2705) and only swept a day later. The transfer is their last use once every item has arrived. Anything mixed or
/// elsewhere returns None so a folder the user owns is never removed.
fn staged_drop_dir(sources: &[PathBuf], temp: &Path) -> Option<PathBuf> {
    let root = temp.join("rustyfiles-drop");
    let mut dir: Option<PathBuf> = None;
    for source in sources {
        let rest = source.strip_prefix(&root).ok()?;
        let mut parts = rest.components();
        let first = match parts.next()? {
            std::path::Component::Normal(name) => name,
            _ => return None,
        };
        parts.next()?;
        let here = root.join(first);
        match &dir {
            None => dir = Some(here),
            Some(known) if *known == here => {}
            Some(_) => return None,
        }
    }
    dir
}

/// The folder under TEMP where drops from archivers are kept (see [`hold_archiver_drop`]).
fn drops_dir(temp: &Path) -> PathBuf {
    temp.join("rustyfiles-drops")
}

/// Removes the drops kept more than a day ago: what a transfer that never finished left there (at every start and before a new
/// drop is kept).
pub(crate) fn sweep_old_drops(temp: &Path) {
    let Ok(old) = std::fs::read_dir(drops_dir(temp)) else { return };
    for e in old.flatten() {
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > std::time::Duration::from_secs(24 * 3600))) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Archivers hand a drop the files they extracted into a folder of their own under TEMP (7-Zip `7zE…`, WinRAR `Rar$DRa…`) and delete
/// that folder as soon as the drop returns. Our transfer starts after it (and after a "replace?" question) and found nothing: "The
/// system cannot find the file specified" (issue 139, 131). So while the drop is still going on such files are kept in rustyfiles'
/// own folder under TEMP, hard-linked (instant on the same volume, and the file lives on when the archiver deletes its name) or else
/// copied, and the transfer takes them from there. Anything else is returned as it was: a user's own files are never touched.
/// Returns the items to transfer and the folder they were kept in (to remove once they have arrived), if any.
fn hold_archiver_drop(sources: Vec<PathBuf>, temp: &Path) -> (Vec<PathBuf>, Option<PathBuf>) {
    // (TEMP can be written short, `C:\Users\ALEXAN~1\...`, by one side and long by the other: both are compared in their long form)
    let long = |p: &Path| -> PathBuf {
        std::fs::canonicalize(p).map_or_else(|_| p.to_path_buf(), |c| PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\").to_string()))
    };
    let temp_long = long(temp);
    let from_archiver = |p: &Path| {
        let p_long = long(p);
        [(p, temp), (p_long.as_path(), temp_long.as_path())].iter().any(|(p, t)| {
            p.strip_prefix(t).ok().and_then(|rest| rest.components().next()).is_some_and(|c| {
                let n = c.as_os_str().to_string_lossy().to_ascii_lowercase();
                n.starts_with("7z") || n.starts_with("rar$")
            })
        })
    };
    if sources.is_empty() || !sources.iter().all(|p| from_archiver(p)) {
        return (sources, None);
    }
    let base = drops_dir(temp);
    sweep_old_drops(temp);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let here = base.join(stamp.to_string());
    let mut held = Vec::with_capacity(sources.len());
    for src in &sources {
        let Some(name) = src.file_name() else {
            let _ = std::fs::remove_dir_all(&here);
            return (sources, None);
        };
        let to = here.join(name);
        if let Err(e) = keep_tree(src, &to) {
            log::warn!("drop from an archiver: could not keep {}: {e}; the transfer takes it from where it is", src.display());
            // (what was kept so far would only take room)
            let _ = std::fs::remove_dir_all(&here);
            return (sources, None);
        }
        held.push(to);
    }
    log::info!("drop from an archiver: {} item(s) kept in {}", held.len(), here.display());
    (held, Some(here))
}

/// `from` (a file or a folder) at `to`: files hard-linked, else copied; folders made and filled.
fn keep_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            keep_tree(&e.path(), &to.join(e.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(|_| ()))
}

/// How near the top or bottom edge of the sidebar's list a drag starts scrolling it, and how far a step goes (one every 16 ms).
const EDGE_ZONE: f32 = 36.0;
const EDGE_STEP: f32 = 12.0;

/// Which way the sidebar's list scrolls for a drag at `y`: -1 up, 1 down, 0 not at all (outside the list, or away from its edges).
fn drag_edge(inside: bool, top: f32, bottom: f32, y: f32) -> i8 {
    if !inside {
        0
    } else if y - top < EDGE_ZONE {
        -1
    } else if bottom - y < EDGE_ZONE {
        1
    } else {
        0
    }
}

impl Workspace {
    /// A file drag is at an edge of the sidebar's list (`dir`: -1 top, 1 bottom) or has left it (0). While it rests there the list
    /// scrolls a step every 16 ms: the pointer need not move, as in Explorer. It ends when the drag does.
    fn sidebar_drag_edge(&mut self, dir: i8, cx: &mut Context<Self>) {
        let was = std::mem::replace(&mut self.sidebar_edge, dir);
        if dir == 0 || was != 0 {
            return;
        }
        self._sidebar_edge_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let go = this
                    .update(cx, |this, cx| {
                        let dir = this.sidebar_edge;
                        if dir == 0 || !cx.has_active_drag() {
                            this.sidebar_edge = 0;
                            return false;
                        }
                        let scroll = this.side_tree.scroll_handle().clone();
                        let (now, most) = (scroll.offset(), scroll.max_offset());
                        // (the offset runs from 0 down to minus the most)
                        let y = (now.y - px(EDGE_STEP * dir as f32)).clamp(-most.y, px(0.));
                        if y != now.y {
                            scroll.set_offset(point(now.x, y));
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }
}

#[cfg(test)]
mod split_tests {
    use super::{SPLIT_MAX, SPLIT_MIN, split_share};

    #[test]
    fn the_divider_follows_the_pointer_and_stops_before_a_pane_is_gone() {
        assert_eq!(split_share(600.0, 100.0, 1000.0), 0.5);
        assert_eq!(split_share(350.0, 100.0, 1000.0), 0.25);
        assert_eq!(split_share(0.0, 100.0, 1000.0), SPLIT_MIN);
        assert_eq!(split_share(5000.0, 100.0, 1000.0), SPLIT_MAX);
        assert_eq!(split_share(10.0, 0.0, 0.0), 0.5, "a tab with no size yet");
    }
}

#[cfg(test)]
mod sidebar_edge_tests {
    use super::drag_edge;

    #[test]
    fn a_drag_near_an_edge_of_the_list_scrolls_it_and_one_elsewhere_does_not() {
        assert_eq!(drag_edge(true, 100.0, 700.0, 110.0), -1);
        assert_eq!(drag_edge(true, 100.0, 700.0, 690.0), 1);
        assert_eq!(drag_edge(true, 100.0, 700.0, 400.0), 0);
        assert_eq!(drag_edge(false, 100.0, 700.0, 110.0), 0, "over the file list, not the sidebar");
    }
}

#[cfg(test)]
mod archiver_drop_tests {
    use super::hold_archiver_drop;

    #[test]
    fn an_archivers_extracted_files_are_kept_after_it_deletes_them_and_other_files_are_left_alone() {
        let temp = std::env::temp_dir().join(format!("rf-archdrop-{}", std::process::id()));
        let seven = temp.join("7zE5A1B2C3D");
        std::fs::create_dir_all(seven.join("folder")).unwrap();
        std::fs::write(seven.join("doc.txt"), b"inside the archive").unwrap();
        std::fs::write(seven.join("folder").join("deep.txt"), b"deeper").unwrap();
        let (held, here) = hold_archiver_drop(vec![seven.join("doc.txt"), seven.join("folder")], &temp);
        assert!(held.iter().all(|p| p.starts_with(temp.join("rustyfiles-drops"))), "{held:?}");
        let here = here.expect("kept in a folder of its own");
        assert!(held.iter().all(|p| p.starts_with(&here)), "the folder to clean up holds them all");
        // the archiver deletes its folder when the drop returns: what the transfer will read is still there
        std::fs::remove_dir_all(&seven).unwrap();
        assert_eq!(std::fs::read(&held[0]).unwrap(), b"inside the archive");
        assert_eq!(std::fs::read(held[1].join("deep.txt")).unwrap(), b"deeper");
        // a user's own files (even under TEMP) go to the transfer as they are
        let own = temp.join("mine").join("notes.txt");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, b"x").unwrap();
        assert_eq!(hold_archiver_drop(vec![own.clone()], &temp), (vec![own.clone()], None));
        // and so does a drop that mixes the two
        assert_eq!(hold_archiver_drop(vec![own.clone(), temp.join("7zEother").join("a")], &temp).0.len(), 2);
        let _ = std::fs::remove_dir_all(&temp);
    }

    /// Issue 2705: virtual files staged for one drop are recognised for cleanup after the transfer. Mixed sources are not.
    #[test]
    fn one_staging_folder_is_recognised_and_mixed_sources_are_left_alone() {
        let temp = std::env::temp_dir().join(format!("rfstaged{}", std::process::id()));
        let here = temp.join("rustyfiles-drop").join("123-456-0");
        let sources = vec![here.join("a.txt"), here.join("folder").join("b.txt")];
        assert_eq!(super::staged_drop_dir(&sources, &temp), Some(here.clone()));
        assert_eq!(super::staged_drop_dir(&[here.join("a.txt"), temp.join("mine.txt")], &temp), None);
        assert_eq!(super::staged_drop_dir(&[here.clone()], &temp), None);
        assert_eq!(super::staged_drop_dir(&[temp.join("rustyfiles-drop").join("..").join("mine.txt")], &temp), None);
    }

    /// A drop kept more than a day ago goes at the next sweep (every start); today's stays.
    #[test]
    fn drops_older_than_a_day_are_swept() {
        let temp = std::env::temp_dir().join(format!("rf-archsweep-{}", std::process::id()));
        let (old, new) = (super::drops_dir(&temp).join("1"), super::drops_dir(&temp).join("2"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("big.bin"), b"x").unwrap();
        let two_days = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // (a folder opens only with FILE_FLAG_BACKUP_SEMANTICS; FILE_WRITE_ATTRIBUTES is what setting its time needs)
            std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(&old).unwrap().set_modified(two_days).unwrap();
        }
        #[cfg(not(windows))]
        {
            let _ = two_days;
            return;
        }
        super::sweep_old_drops(&temp);
        assert!(!old.exists(), "the old drop is gone");
        assert!(new.exists(), "today's stays");
        let _ = std::fs::remove_dir_all(&temp);
    }
}

/// Shows which device draws the window (hybrid renderer) and cycles Auto → GPU → CPU on click.
fn render_backend_badge(p: &Palette) -> impl IntoElement + use<> {
    use gpui_platform_windows::hybrid::{self, RendererMode};
    let mode = hybrid::mode();
    let backend = hybrid::current_backend_label();
    let mode_label = match mode {
        RendererMode::Auto => t!("Oto"),
        RendererMode::Gpu => t!("Sabit"),
        RendererMode::Cpu => t!("Sabit"),
    };
    let is_cpu = backend == "CPU";
    h_flex()
        .id("renderer-badge")
        .px_2()
        .py_0p5()
        .gap_1()
        .items_center()
        .rounded_full()
        .bg(p.hover)
        .hover(|s| s.bg(p.pressed))
        .cursor_pointer()
        .child(Icon::new(if is_cpu { L::Cpu } else { L::Gauge }).size(icon::XS).text_color(if is_cpu { p.danger } else { p.accent }))
        .child(format!("{backend} · {mode_label}"))
        .on_click(|_, _, cx| {
            use crate::settings::RendererPref;
            let next = match hybrid::mode() {
                RendererMode::Auto => RendererPref::Gpu,
                RendererMode::Gpu => RendererPref::Cpu,
                RendererMode::Cpu => RendererPref::Auto,
            };
            crate::settings::update(cx, |s| s.renderer = next);
        })
}

/// "C:\Users\x" → [("C:", C:\), ("Users", C:\Users), ("x", C:\Users\x)]
/// The address bar's crumbs: one per folder of `path`, named as Explorer names them, or with `real` as on the disk (issue 442).
fn breadcrumbs(path: &Path, real: bool) -> Vec<(String, Location)> {
    if rf_core::hyperdrive::is_cloud(path) {
        let mut crumbs = Vec::new();
        let mut folder = rf_core::hyperdrive::CloudPath::parse(path);
        while let Some(c) = folder {
            crumbs.push((c.name().to_string(), Location::Path(c.address())));
            folder = c.parent();
        }
        crumbs.reverse();
        return crumbs;
    }
    // A server without a share (`\\synology`) is no UNC prefix to Rust: its parts are a root and a name, and rebuilt from them
    // the crumb led to `\synology`, which a pin then kept (discussion 737). It is one crumb, the server itself.
    if let Some(server) = rf_win::network::server_root(path) {
        return vec![(rf_core::history::redact_credentials(&server), Location::Path(path.to_path_buf()))];
    }
    if rf_win::ftp::is_remote(path) {
        return remote_breadcrumbs(path);
    }
    let mut out = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp.as_os_str());
        if matches!(comp, std::path::Component::RootDir) {
            // merge the root separator into the drive crumb
            if let Some(last) = out.last_mut() {
                let (_, loc): &mut (String, Location) = last;
                *loc = Location::Path(acc.clone());
            }
            continue;
        }
        // (the cache only: this runs while drawing; FolderView::warm_labels fills it from a worker)
        let label = match rf_win::localized::label_if_known(&acc).filter(|_| !real) {
            Some(l) => l.to_string(),
            None => rf_core::history::redact_credentials(comp.as_os_str().to_string_lossy().trim_end_matches('\\')),
        };
        out.push((label, Location::Path(acc.clone())));
    }
    out
}

/// The crumbs of an ftp or sftp folder are made from its address.
/// The server comes first and each folder follows it.
/// The password never shows in a label.
/// Taken apart as a path the address loses its two slashes.
/// A pin made from such a crumb then kept a broken address (issue 1800).
fn remote_breadcrumbs(path: &Path) -> Vec<(String, Location)> {
    let s = path.to_string_lossy().replace('\\', "/");
    let Some(i) = s.find("://") else { return Vec::new() };
    let (scheme, rest) = s.split_at(i + 3);
    let authority = rest.split('/').next().unwrap_or_default();
    let mut acc = format!("{scheme}{authority}");
    let mut out = vec![(rf_core::history::redact_credentials(authority), Location::Path(PathBuf::from(&acc)))];
    for seg in rest[authority.len()..].split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(seg);
        out.push((seg.to_string(), Location::Path(PathBuf::from(&acc))));
    }
    out
}

pub(crate) fn untargeted_launch_tab(settings: &crate::settings::Settings) -> Location {
    if settings.startup == crate::settings::StartupPref::Pages {
        return settings.startup_pages.first().and_then(|page| parse_location(page)).unwrap_or(Location::Home);
    }
    Location::Home
}

fn parse_location(text: &str) -> Option<Location> {
    let t = text.trim().trim_matches('"');
    if cfg!(windows) && rf_core::hyperdrive::is_cloud(Path::new(t)) {
        return rf_core::hyperdrive::CloudPath::parse(Path::new(t)).map(|p| Location::Path(p.address()));
    }
    if t.is_empty() {
        return None;
    }
    let lower = t.to_lowercase();
    if lower == "home" || lower == "ana sayfa" {
        return Some(Location::Home);
    }
    if t.starts_with(SHELL_PREFIX) {
        return Some(parse_launch(t).0);
    }
    if let Some(place) = Location::from_shell_name(t) {
        return Some(place);
    }
    // Environment variables like %USERPROFILE%; a drive or server path written as Explorer writes it (e:/ -> E:\)
    let expanded = rf_core::addrcmd::tidy_typed_path(&expand_env(t));
    let mut p = PathBuf::from(&expanded);
    if expanded.starts_with(crate::aliases::PREFIX) {
        // "@name\sub": a folder alias; unknown names fall through as a plain path
        if let Some(r) = crate::aliases::resolve(&expanded) {
            p = PathBuf::from(r);
        }
    }
    if expanded.len() == 2 && expanded.ends_with(':') {
        p = PathBuf::from(format!("{expanded}\\"));
    }
    Some(Location::Path(p))
}

fn expand_env(s: &str) -> String {
    if let Some(r) = crate::aliases::resolve(s) {
        return r;
    }
    // "~\Downloads": the user's folder, as in a shell (issue 212)
    if let Some(r) = std::env::var("USERPROFILE").ok().and_then(|home| rf_core::addrcmd::expand_home(s, &home)) {
        return r;
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            match std::env::var(name) {
                Ok(v) => out.push_str(&v),
                Err(_) => {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    // HOMEPATH expands with no drive letter (issue 2446)
    let home_drive = std::env::var("HOMEDRIVE").unwrap_or_default();
    rf_core::addrcmd::root_on_home_drive(&out, &home_drive)
}

/// The longest a window that opens with the glass waits cloaked for its first glass frame before it comes up with Mica.
const GLASS_REVEAL_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// How long after the glass is put on a window its first frame is looked for often.
const GLASS_FIRST_FRAME: std::time::Duration = std::time::Duration::from_millis(300);

impl Workspace {
    /// Gives this window the glass (the window is already set transparent). A failure to even start is treated like a failure later:
    /// the window goes to Mica and the settings page says why.
    fn start_glass(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = crate::look::window::hwnd_of(window);
        self.glass_gen = self.glass_gen.wrapping_add(1);
        let attached = hwnd != 0 && rf_win::glass::attach(hwnd, dark);
        if !attached {
            let why = match rf_win::glass::state(hwnd) {
                rf_win::glass::GlassState::Failed(why) => why,
                _ => "the window has no handle".into(),
            };
            self.glass_hwnd = hwnd;
            self.give_up_glass(why, cx);
            return;
        }
        self.glass_hwnd = hwnd;
        self.glass_dark = Some(dark);
        self.rail_peek_bg = None;
        // this is a window the user works in: its glass may freeze while it is not in front, if the setting is on (a dock island or a
        // menu never does)
        rf_win::glass::set_freezable(hwnd, true);
        // The engine reports from its own thread, so ask it: every 50 ms until it has drawn (then the window turns see-through), and
        // after that every 500 ms, so a glass that is lost later (a removed graphics device) is noticed within half a second.
        let generation = self.glass_gen;
        let started = std::time::Instant::now();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok((shown, cloaked)) = this.update_in(cx, |ws, _, _| (ws.glass_shown, ws.glass_cloaked)) else { break };
                if cloaked && started.elapsed() >= GLASS_REVEAL_WAIT {
                    // no glass in time: the window comes up with its Mica, as it did before
                    let _ = this.update_in(cx, |ws, window, _| ws.reveal_after_glass(window));
                }
                // (a quick look while the first frame is expected: 50 ms between looks left the window without its glass ~25 ms more,
                // measured 70 ms against 46 ms from the window's showing to its glass)
                let ms = if shown { 500 } else if started.elapsed() < GLASS_FIRST_FRAME { 8 } else { 50 };
                cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                let Ok(go_on) = this.update_in(cx, |ws, window, cx| ws.check_glass(generation, window, cx)) else { break };
                if !go_on {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the engine's report. False when there is nothing more to watch.
    fn check_glass(&mut self, generation: u32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if generation != self.glass_gen || self.glass_hwnd == 0 {
            return false;
        }
        match rf_win::glass::state(self.glass_hwnd) {
            rf_win::glass::GlassState::Failed(why) => {
                self.give_up_glass(why, cx);
                false
            }
            // taken off from elsewhere
            rf_win::glass::GlassState::Off => {
                self.reveal_after_glass(window);
                false
            }
            rf_win::glass::GlassState::Running => {
                if !self.glass_shown {
                    // the glass is on the window: now the scene may be see-through
                    self.glass_shown = true;
                    crate::glass::forget_window(self.glass_hwnd); // a glass that shows now has no lens yet: send them all again
                    crate::glass::set_shown(self.glass_hwnd, true); // the palette thins its washes over the glass
                    window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                    cx.notify();
                    self.reveal_after_glass(window);
                }
                let mode = rf_win::glass::capture_mode();
                if mode != self.glass_capture {
                    self.glass_capture = mode;
                    cx.notify(); // the settings page tells whether the windows show in screenshots
                }
                true
            }
            // still starting: the window keeps its Mica
            rf_win::glass::GlassState::Starting => true,
        }
    }

    /// Puts a window that waited cloaked for its glass on the screen (once).
    fn reveal_after_glass(&mut self, window: &mut Window) {
        if std::mem::take(&mut self.glass_cloaked) {
            let hwnd = crate::look::window::hwnd_of(window);
            rf_win::glass::set_opening(hwnd, false);
            rf_win::window::set_cloaked(hwnd, false);
            crate::start_mark(if self.glass_shown { "revealed with the glass" } else { "revealed without the glass" });
        }
    }

    /// The glass is not kept: the engine lets go of the window, the settings page gets the reason and the next render puts Mica on. The
    /// saved setting stays; choosing it again (or another one and back) tries again.
    fn give_up_glass(&mut self, why: String, cx: &mut Context<Self>) {
        log::warn!("glass: giving up on this window, Acrylic is used: {why}");
        crate::glass::note_failure(&why);
        if std::mem::take(&mut self.glass_cloaked) && self.glass_hwnd != 0 {
            rf_win::glass::set_opening(self.glass_hwnd, false);
            rf_win::window::set_cloaked(self.glass_hwnd, false);
        }
        if self.glass_hwnd != 0 {
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
        }
        self.glass_hwnd = 0;
        self.glass_dark = None;
        self.glass_shown = false;
        self.glass_failed = true;
        crate::glass::set_failure(Some(why));
        cx.notify();
    }

    /// Takes the glass off (the backdrop changed). Safe to call without glass.
    fn stop_glass(&mut self, window: &mut Window) {
        self.reveal_after_glass(window);
        self.glass_gen = self.glass_gen.wrapping_add(1);
        if self.glass_hwnd != 0 {
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
            self.glass_hwnd = 0;
            self.glass_dark = None;
        }
        self.glass_shown = false;
        // "Transparent" turns on a window accent policy that the Mica calls do not turn off: clear it first so the next material is clean
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // the window closed
        if self.glass_hwnd != 0 {
            rf_win::glass::set_opening(self.glass_hwnd, false);
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| crate::start_mark("first render"));
        }
        // each window's first render in the hand-over's time marks (a window now and then showed 115 ms later than the others
        // in twenty handed-over opens, 2026-12-11: whether its render or its showing is late)
        if rf_win::handover::tracing() {
            static SEEN: std::sync::Mutex<Vec<gpui::EntityId>> = std::sync::Mutex::new(Vec::new());
            let id = cx.entity_id();
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if !seen.contains(&id) {
                seen.push(id);
                rf_win::handover::trace("window: first render");
            }
        }
        crate::image_cache::set_ui_scale(window.scale_factor());
        // the text size (Settings > Appearance, issue 89): the window's base size, which the texts are given in
        let rem = crate::settings::text_rem();
        if f32::from(window.rem_size()) != rem {
            window.set_rem_size(px(rem));
        }
        let prefs = cx.global::<crate::settings::Settings>();
        if self.sidebar_width_explorer_mode != prefs.windows_file_explorer_theme {
            self.sidebar_width_explorer_mode = prefs.windows_file_explorer_theme;
            self.sidebar_w = if self.sidebar_width_explorer_mode {
                prefs.sidebar_width_for_explorer_look()
            } else {
                prefs.sidebar_width
            }
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        }
        // Shortcuts (Ctrl+T, Ctrl+W, …) only reach elements on the focus path: with nothing
        // focused (a window opened from a desktop icon, a closed popup took focus with it) they
        // would do nothing. The current folder takes focus back.
        if !self.tabs.is_empty() && address_edit_stale(self.editing_address, self.address_edit_loc.as_ref(), self.active_tab().read(cx).location()) {
            self.finish_address_edit();
            self.focus_active(window, cx);
        } else if window.focused(cx).is_none() && !self.tabs.is_empty() {
            self.focus_active(window, cx);
        }
        let p = Palette::for_window(window);
        // (the Open / Save window is matte, see `Palette::matte`, unless the material is Mica: Mica shows the wallpaper's colour, never
        // the program the window opens over, and a user missed it there, issue 226)
        // (or when the user wants the window's own material there too, HyperGlass included: Settings › Advanced)
        let picker_matte = self.picker.is_some()
            && !cx.global::<crate::settings::Settings>().picker_see_through
            && !matches!(cx.global::<crate::settings::Settings>().backdrop_in_use(), crate::settings::BackdropPref::Mica | crate::settings::BackdropPref::MicaAlt);
        let p = if picker_matte { p.matte() } else { p };
        // Mica / frame follow the app's theme, not only the system one (re-applied when either
        // changes: GPUI resets it on a system theme switch)
        let prefs = cx.global::<crate::settings::Settings>();
        let (backdrop, tint, bg_image, bg_opacity, show_toolbar, show_statusbar) = (
            prefs.backdrop_in_use(),
            prefs.tint,
            prefs.background_image.clone(),
            prefs.background_opacity,
            prefs.show_toolbar,
            prefs.show_statusbar,
        );
        let windows_theme = prefs.windows_file_explorer_theme;
        let compact = prefs.compact_window;
        // Home and Settings have nothing to count: no empty strip at the bottom
        // where a running operation's progress is shown; a strip brings the status bar up on Home and Settings too
        let surface = crate::transfer_view::surface(cx.global::<crate::settings::Settings>().transfer_progress, show_statusbar, self.picker.is_some());
        let handle = window.window_handle();
        let strip_due = surface == crate::transfer_view::Surface::Strip && crate::transfer_view::strip_due(&self.ops, handle, cx);
        let show_statusbar = show_statusbar && (strip_due || !matches!(self.active_tab().read(cx).location(), Location::Home | Location::Settings | Location::WhatsNew));
        use crate::settings::BackdropPref;
        // RUSTYFILES_GLASS=1 forces Glass for this run (nothing is saved); a window whose glass failed is on Mica until the setting changes
        if self.backdrop_pref_seen != Some(backdrop) {
            if self.backdrop_pref_seen.is_some() {
                // the user chose again: whatever was said about an earlier failure is old
                crate::glass::set_failure(None);
            }
            self.backdrop_pref_seen = Some(backdrop);
            self.glass_failed = false;
        }
        let backdrop = if crate::glass::forced() { BackdropPref::Glass } else { backdrop };
        // (a window whose glass failed, or HyperGlass without the graphics card: Acrylic, the nearest material, see `rf_settings::glass_gpu`)
        let backdrop = if backdrop == BackdropPref::Glass && (self.glass_failed || !crate::settings::glass_gpu()) { BackdropPref::Acrylic } else { backdrop };
        // (and it asks for no glass, Acrylic or tinted Mica of its own: the palette paints it; so does the pure black theme, whose
        // black must not let anything through)
        let black = crate::settings::theme_override() == crate::settings::ThemePref::Black;
        let backdrop = if picker_matte || black { BackdropPref::Solid } else { backdrop };
        if self.applied_backdrop != Some(backdrop) {
            let first_backdrop = self.applied_backdrop.is_none();
            let was_glass = self.applied_backdrop == Some(BackdropPref::Glass);
            self.applied_backdrop = Some(backdrop);
            if was_glass {
                self.stop_glass(window);
            }
            window.set_background_appearance(theme::main_window_material(match backdrop {
                BackdropPref::Mica => WindowBackgroundAppearance::MicaBackdrop,
                BackdropPref::MicaAlt => WindowBackgroundAppearance::MicaAltBackdrop,
                BackdropPref::Acrylic => WindowBackgroundAppearance::Blurred,
                // with "ClearType text" an opaque window, which is what lets GPUI draw ClearType text (from the next time it opens)
                BackdropPref::Solid if crate::settings::solid_cleartype() => WindowBackgroundAppearance::Opaque,
                // opaque surface painted by the palette; keep Mica under it so a switch back is instant
                BackdropPref::Solid => WindowBackgroundAppearance::MicaBackdrop,
                // The glass is a second DirectComposition target behind the scene, so the scene must become see-through, but only once the
                // engine has drawn (`check_glass` does that): until then, and for good if the engine gives up, the window has Mica.
                // (Not Windows' own blur in the meantime: a window opening with it showed black until the blur came, worse than Mica.
                // Nor off the screen: the engine draws for no window that is cloaked.)
                BackdropPref::Glass => WindowBackgroundAppearance::MicaBackdrop,
            }));
            // (a main window keeps the system's corners whatever the material: Acrylic asks for a popup's small ones, issue 385)
            rf_win::window::set_system_corners(crate::look::window::hwnd_of(window));
            if backdrop == BackdropPref::Glass {
                // A window that opens with the glass stays off the screen (cloaked by itself) until the glass has drawn, at most
                // `GLASS_REVEAL_WAIT`: it came up with its solid fill and turned to glass about 50-70 ms later, seen as a black flash.
                // The engine is told its own cloak does not hide it (`set_opening`), or it would never draw for it.
                if first_backdrop {
                    let hwnd = crate::look::window::hwnd_of(window);
                    if hwnd != 0 {
                        rf_win::glass::set_opening(hwnd, true);
                        rf_win::window::set_cloaked(hwnd, true);
                        self.glass_cloaked = true;
                    }
                }
                self.start_glass(p.dark, window, cx);
            }
        }
        // the theme changed: the glass changes its tint
        if self.glass_hwnd != 0 && self.glass_dark != Some(p.dark) {
            self.glass_dark = Some(p.dark);
            rf_win::glass::set_dark(self.glass_hwnd, p.dark);
        }
        // background color tint and picture (under everything)
        let mut backdrop_layers: Vec<AnyElement> = Vec::new();
        if let Some(c) = tint {
            let mut h: Hsla = rgb(c).into();
            h.a = if p.dark { 0.22 } else { 0.16 };
            backdrop_layers.push(div().absolute().inset_0().bg(h).into_any_element());
        }
        if let Some(path) = bg_image {
            backdrop_layers.push(
                img(path)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .opacity(bg_opacity.clamp(0.05, 0.6))
                    .into_any_element(),
            );
        }
        let frame_key = (p.dark, window.appearance());
        if self.frame_dark != Some(frame_key) {
            self.frame_dark = Some(frame_key);
            self.rail_peek_bg = None;
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = window.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    rf_win::window::set_dark_mode(w.hwnd.get(), p.dark);
                }
            }
        }
        self.viewport_w = f32::from(window.viewport_size().width);
        // (the tab strip's selected tab and "+" button are lenses over glass; they claim them while the strip is built)
        let glass_on = self.glass_shown && self.glass_hwnd != 0;
        self.tab_lens = glass_on;
        self.tab_lens_claimed = false;
        self.plus_lens_claimed = false;
        // The tabs stand in the column at the left (issue 1790): not in the small compact window. The Open / Save dialog follows
        // the same setting, so the folders it carries come up in the column instead of the strip at the top. The other strip
        // starts at the top of its list when the place changes.
        let vertical_tabs = cx.global::<crate::settings::Settings>().vertical_tabs && self.compact.is_none();
        if self.tabs_vertical != vertical_tabs {
            self.tabs_vertical = vertical_tabs;
            self.tab_scrolled_to = None;
            self.tab_scroll = ScrollHandle::new();
        }
        let vtab_w = if vertical_tabs {
            let s = cx.global::<crate::settings::Settings>();
            vertical_tabs_layout(s.vertical_tabs_width, s.vertical_tabs_collapsed, self.viewport_w).0
        } else {
            0.
        };
        // the accent wash of the selected tab (Settings › Appearance › Theme): only that colour changes, so the rest of the title bar is
        // drawn as before
        let titlebar = {
            let mut hp = p;
            if cx.global::<crate::settings::Settings>().accent_active_tab {
                hp.tab_active = theme::wash(p.tab_active, p.accent, theme::accent_wash_amount(&p) * 2.);
            }
            self.render_titlebar(&hp, window, cx)
        };
        self.tab_lens = false;
        let strip_frame = crate::glass::StripFrame {
            on_screen: true,
            tab_claimed: self.tab_lens_claimed,
            plus_claimed: self.plus_lens_claimed,
        };
        let toolbar = self.render_toolbar((self.viewport_w - vtab_w).max(0.), &p, window, cx);
        let bookmarks_bar = self.render_bookmarks_bar(&p, window, cx);
        // the command bar acts on the tab's list: not in Settings, nor on Home's shelves…
        // (the Windows look keeps it on Home too by default, greyed out as Explorer's is: it went away and the page jumped up,
        // issue 229; its own switch can hide it there, issue 1734)
        // (over the Recycle Bin it carries the bin's own commands: the page had a bar of its own and still jumped, as 229 did)
        let on_home = {
            let s = cx.global::<crate::settings::Settings>();
            if s.windows_file_explorer_theme { s.commandbar_on_home_explorer_look } else { s.commandbar_on_home }
        };
        let show_commandbar = matches!(self.active_tab().read(cx).location(), Location::Path(_) | Location::Search { .. } | Location::Library { .. } | Location::Tag(_) | Location::Shell { .. } | Location::RecycleBin)
            || (on_home && matches!(self.active_tab().read(cx).location(), Location::Home));
        let commandbar = (show_commandbar && show_toolbar).then(|| self.render_commandbar(&p, window, cx).into_any_element());
        // (Settings › "The command bar over the list only" keeps it over the list in the Windows look too, clear of the sidebar)
        let over_list = cx.global::<crate::settings::Settings>().commandbar_over_list;
        let (top_commandbar, content_commandbar) = if windows_theme && !over_list { (commandbar, None) } else { (None, commandbar) };
        let filter_strip = self.render_filter_bar(&p, window, cx);
        // Adaptive layout (as Files does): a narrow window gives the list its room first by
        // hiding the preview, then the sidebar. The settings themselves are not changed.
        let side_w = if self.sidebar_rail { RAIL_W } else { self.sidebar_w };
        let show_sidebar = main_sidebar_visible(self.sidebar_open, self.compact.is_some(), self.viewport_w, side_w, vtab_w);
        // (at the right this is the old rule, `viewport_w >= preview_w + LIST_MIN + sidebar`; at the bottom the height decides)
        let preview_bottom = self.preview_at_bottom(cx);
        let side_used = if show_sidebar { side_w } else { 0. };
        // The content card keeps its outer margin on both sides when there is no sidebar.
        let left_inset = if !windows_theme && !compact && !show_sidebar { 8. } else { 0. };
        let content_side_used = side_used + left_inset + vtab_w;
        // (the height and the split's shape matter only to the bottom position: the right one reads nothing else)
        let (viewport_h, preview_stacked) = if preview_bottom { (f32::from(window.viewport_size().height), self.preview_stacked(cx)) } else { (0., false) };
        let room_for_preview = self.preview_room(preview_bottom, preview_stacked, content_side_used, viewport_h);
        // Lenses (the selection pills of the sidebar and of the settings list) exist only while this window shows glass. The sidebar's
        // selected row claims its lens while it is built; a frame without a claim (no selected row, hidden sidebar, the rail) takes it
        // out. The settings lens belongs to the focused pane when that shows Settings: a split tab with Settings in both panes would
        // otherwise have two probes setting one slot to two places on every frame. The rail's peek is opaque, so its rows keep the
        // Fluent selection.
        self.sidebar_lens = glass_on && !self.sidebar_rail;
        self.sidebar_lens_claimed.set(false);
        self.ensure_side_tree(window, cx);
        // (Settings → "tab_focus_cycle": the sidebar's places have the keyboard, and their row Up and Down came to wears a ring)
        self.sidebar_kb_ring = (cx.global::<crate::settings::Settings>().tab_focus_cycle && self.sidebar_focus.is_focused(window)).then_some(self.sidebar_kb);
        let sidebar = show_sidebar.then(|| self.render_sidebar(&p, cx));
        self.sidebar_lens = false;
        let plan = crate::glass::lens_plan(
            glass_on,
            show_sidebar && !self.sidebar_rail,
            self.sidebar_lens_claimed.get(),
            matches!(self.active_tab().read(cx).location(), Location::Settings),
            strip_frame,
        );
        if let Some(fade) = plan.clear_sidebar {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_SIDEBAR, fade);
        }
        if let Some(fade) = plan.clear_tab {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_TAB, fade);
        }
        if let Some(fade) = plan.clear_new_tab {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_NEW_TAB, fade);
        }
        if glass_on && !plan.settings_owner {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_SETTINGS, false);
        }
        self.assign_settings_lens(plan.settings_owner, cx);
        // The full sidebar over the content, while the pointer is on the rail or on it. It comes out of the rail on a SPRING and goes
        // back in quickly: until then it was there, or not, from one frame to the next.
        let peek_wanted = show_sidebar && self.sidebar_rail && (self.rail_peek[0] || self.rail_peek[1]);
        if peek_wanted != self.rail_peek_open {
            self.rail_peek_open = peek_wanted;
            self.rail_peek_serial += 1;
            self.rail_peek_closing = !peek_wanted && crate::settings::animations();
            if self.rail_peek_closing {
                let serial = self.rail_peek_serial;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(RAIL_IN_MS)).await;
                    let _ = this.update(cx, |ws, cx| {
                        // (not when it was opened again meanwhile)
                        if ws.rail_peek_serial == serial {
                            ws.rail_peek_closing = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        let peek = (peek_wanted || self.rail_peek_closing).then(|| {
            self.sidebar_rail = false;
            self.set_tree_peek(true);
            let full = self.render_sidebar(&p, cx);
            self.set_tree_peek(false);
            self.sidebar_rail = true;
            let (full_w, opening, serial) = (self.sidebar_w, peek_wanted, self.rail_peek_serial);
            let panel = div()
                .id("rail-peek")
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(px(full_w))
                // (the sidebar inside keeps its full width while the panel's own width moves: nothing in it is laid out anew)
                .overflow_hidden()
                .bg(rail_peek_bg_color(glass_on, self.rail_peek_bg.filter(|c| rail_peek_color_matches(*c, p.dark)), p.content_bg))
                .border_r_1()
                .border_color(p.border)
                .rounded_r(theme::RADIUS)
                .shadow_lg()
                // the content under it gets no hover, drag or press while it is out (Discord, 2026-11-30: a folder's details card,
                // the splitter's cursor and a marquee showed through it)
                .occlude()
                .on_hover(cx.listener(|this, h: &bool, _, cx| {
                    this.rail_peek[1] = *h;
                    cx.notify();
                }))
                .child(div().h_full().w(px(full_w)).flex_shrink_0().child(full))
                // the rail's own handle lies under this panel while it is out: the panel's edge sizes the sidebar too, so a rail made by
                // dragging can be dragged wide again (a user on Discord, 2026-11-20: "now seems impossible")
                .child(resize_handle("rail-peek-resize", ResizeSidebar, false));
            if !crate::settings::animations() {
                return panel.into_any_element();
            }
            // out: a spring with a little swing past its place; in: the same curve with none, in less time
            let (ms, bounce) = if opening { (RAIL_OUT_MS, RAIL_BOUNCE) } else { (RAIL_IN_MS, 0.0) };
            panel
                .with_animation(
                    ("rail-peek-move", serial as usize),
                    Animation::new(std::time::Duration::from_millis(ms)).with_easing(move |t| rf_win::dock::spring::curve_with(t, bounce)),
                    move |el, t| {
                        let shown = if opening { t } else { 1.0 - t };
                        // (the width alone moves: over Mica/Solid the panel is matte; over HyperGlass the rail and overlapped content are hidden/clipped)
                        el.w(px(rail_peek_width(full_w, shown)))
                    },
                )
                .into_any_element()
        });
        let glass_peek = glass_on && peek.is_some();
        // (the status bar is the content panel's: the window less the sidebar when it is shown, and the panel's margin)
        let strip_bar_w = (surface == crate::transfer_view::Surface::Strip).then(|| (f32::from(window.viewport_size().width) - content_side_used - 10.0).max(0.0));
        let cards = (surface == crate::transfer_view::Surface::Card)
            .then(|| crate::transfer_view::cards(&self.ops, &p, if show_statusbar { 44.0 } else { 12.0 }, handle, cx))
            .flatten();
        let status = self.render_statusbar(&p, strip_bar_w, handle, cx);
        let picker_footer = self.picker.clone().map(|pk| crate::picker::footer(self, &pk, &p, window, cx));
        let star_strip = (self.picker.is_none() && crate::installer::star_due(cx.global::<crate::settings::Settings>())).then(|| {
            let action = |id: &'static str, label: &'static str, star: bool| {
                div()
                    .id(id)
                    .px_2()
                    .py_0p5()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .when(star, |d| d.text_color(p.accent))
                    .hover(|s| s.bg(p.hover))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        if star {
                            std::thread::spawn(|| {
                                let _ = rf_win::shell::open(std::path::Path::new(crate::installer::REPO));
                            });
                        }
                        crate::settings::update(cx, crate::suggest::star_answered);
                    })
            };
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(p.divider)
                .text_xs()
                .text_color(p.text_secondary)
                .child(Icon::new(L::Star).size(icon::XS).text_color(p.accent))
                .child(div().flex_1().child(t!("rustyfiles işinize yarıyor mu? GitHub'da bir yıldız, başkalarının da bulmasına yardım eder.")))
                .child(action("star-yes", t!("Yıldız ver"), true))
                .child(action("star-no", t!("Bir daha gösterme"), false))
        });
        // one suggestion at a time, when something on screen showed it would help (suggest.rs); never while a copy runs
        // (something rustyfiles turned on by itself is said first, once, in place of a tip: notices.rs)
        let tip_strip = if self.picker.is_none() {
            crate::notices::strip(&p, cx).or_else(|| {
                let busy = self.ops.read(cx).running() > 0;
                crate::suggest::strip(&p, busy, cx)
            })
        } else {
            None
        };
        // now and then, a note from the author; its message changes each time it is answered
        let donate_strip = (self.picker.is_none() && crate::installer::donate_due(cx.global::<crate::settings::Settings>())).then(|| {
            let s = cx.global::<crate::settings::Settings>();
            let all = crate::donate::messages(s.starts);
            let message = all[s.donate_seen as usize % all.len()].clone();
            let action = |id: &'static str, label: &'static str, kind: u8| {
                div()
                    .id(id)
                    .px_2()
                    .py_0p5()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .when(kind == 0, |d| d.text_color(p.accent))
                    .hover(|s| s.bg(p.hover))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        if kind == 0 {
                            std::thread::spawn(|| {
                                let _ = rf_win::shell::open(std::path::Path::new(crate::installer::DONATE));
                            });
                        }
                        crate::settings::update(cx, |s| {
                            s.strip_answered_ms = chrono::Utc::now().timestamp_millis();
                            match kind {
                                0 => crate::installer::donate_answered(s, true),
                                1 => crate::installer::donate_answered(s, false),
                                _ => s.donate_never = true,
                            }
                        });
                    })
            };
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(p.divider)
                .text_xs()
                .text_color(p.text_secondary)
                .child(Icon::new(L::Coffee).size(icon::XS).text_color(p.accent))
                .child(div().flex_1().min_w_0().child(message))
                .child(action("coffee-yes", t!("Kahve ısmarla"), 0))
                .child(action("coffee-later", t!("Sonra"), 1))
                .child(action("coffee-no", t!("Bir daha gösterme"), 2))
        });
        // Taskbar title follows the active folder. With a plain hyphen, as Windows' own titles have ("Downloads - File Explorer");
        // the em dash was the odd one out on the taskbar and in Alt+Tab (discussion 861).
        let title = format!("{} - rustyfiles", self.active_tab().read(cx).title(cx));
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        // Keep the saved session current (so it survives a crash or forced shutdown).
        let (session, panes, marks) = self.session_now(cx);
        let key = session_key(&session, &panes, &marks);
        if key != self.last_session && self.picker.is_none() {
            self.last_session = key;
            let active = self.active;
            cx.defer(move |cx| {
                cx.update_global::<crate::settings::Settings, _>(|s, _| {
                    s.session_tabs = session;
                    s.session_panes = panes;
                    s.session_tab_marks = marks;
                    s.session_active = active;
                });
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                std::thread::spawn(move || snapshot.save());
            });
        }
        let tab_state = self.tabs[self.active].clone();
        let content: AnyElement = match &tab_state.right {
            None => div().size_full().child(tab_state.left.clone()).into_any_element(),
            Some(right) => {
                let side_by_side = cx.global::<crate::settings::Settings>().dual_pane_vertical;
                // (a share the file holds that is no number, or out of range, is the middle)
                let split = Some(cx.global::<crate::settings::Settings>().dual_pane_split).filter(|s| s.is_finite()).map_or(0.5, |s| s.clamp(SPLIT_MIN, SPLIT_MAX));
                let show_paths = cx.global::<crate::settings::Settings>().dual_pane_paths;
                let pane = |view: Entity<FolderView>, is_right: bool, active: bool, cx: &mut Context<Self>| {
                    // the pane's own folder above it (Discussion 732): the address bar shows only the active pane's
                    // Each folder of the path is a step to click, as in the address bar (issue 1619): a folder above the one shown is
                    // gone up to as Up goes (`go_up_to`, keeping one's place in it). A place without a path is its name alone.
                    // Settings → `pane_nav_buttons`: the strip also has this pane's own Back and Up buttons (it is drawn then even
                    // with the paths off).
                    let pane_buttons = cx.global::<crate::settings::Settings>().pane_nav_buttons;
                    let path_strip = (show_paths || pane_buttons).then(|| {
                        let v = view.read(cx);
                        let (can_back, can_up) = (v.history.can_back(), v.location().parent().is_some());
                        let steps: Vec<(String, PathBuf)> = match v.location().path().filter(|_| show_paths) {
                            Some(path) => {
                                let mut steps: Vec<(String, PathBuf)> = path.ancestors().map(|a| (rf_core::history::display_name(a), a.to_path_buf())).collect();
                                steps.reverse();
                                steps
                            }
                            None => Vec::new(),
                        };
                        let title = steps.is_empty().then(|| v.title(cx));
                        // a deep path keeps its drive and its last three folders, the ones between fold into "…", which goes up to the
                        // last of them: the strip is a pane wide, and its end (the folder shown) must not be the part that is cut off
                        let steps: Vec<(String, PathBuf)> = if steps.len() > 5 {
                            let n = steps.len();
                            let mut kept = vec![steps[0].clone(), ("…".to_string(), steps[n - 4].1.clone())];
                            kept.extend(steps[n - 3..].iter().cloned());
                            kept
                        } else {
                            steps
                        };
                        let last = steps.len().saturating_sub(1);
                        let color = if active { p.text } else { p.text_secondary };
                        // this pane's own Back and Up (the buttons of the toolbar act on the pane in front): small, greyed out when
                        // there is nowhere to go
                        let nav_button = |id: &'static str, icon: L, enabled: bool, tip: &'static str, go: fn(&mut FolderView, &mut Context<FolderView>), cx: &mut Context<Self>| {
                            let view = view.clone();
                            div()
                                .id((id, usize::from(is_right)))
                                .role(Role::Button)
                                .aria_label(accessible_name(tip))
                                .tooltip(move |_, cx| rf_ui::tooltip::label(tip, cx))
                                .size(px(20.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.))
                                .text_color(if enabled { p.text } else { p.text_tertiary })
                                .when(enabled, |d| {
                                    d.cursor_pointer().hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        // (the pane the button is on is the one in front from now on: its list gets the keyboard too)
                                        this.set_active_pane(is_right, cx);
                                        view.update(cx, |v, cx| go(v, cx));
                                    }))
                                })
                                .child(Icon::new(icon).size(icon::SM))
                        };
                        let buttons = pane_buttons.then(|| {
                            h_flex()
                                .flex_none()
                                .gap_0p5()
                                .mr_1()
                                .child(nav_button("pane-back", L::ArrowLeft, can_back, t!("Geri"), |v, cx| v.back(cx), cx))
                                .child(nav_button("pane-up", L::ArrowUp, can_up, t!("Yukarı"), |v, cx| v.up(cx), cx))
                        });
                        div()
                            .flex_none()
                            .h(px(24.))
                            .px_2()
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(p.divider)
                            .text_xs()
                            .text_color(color)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .children(buttons)
                            .when_some(title, |d, t| d.px_3().text_ellipsis().child(t))
                            .children(steps.into_iter().enumerate().map(|(i, (name, dir))| {
                                let view = view.clone();
                                h_flex()
                                    .flex_none()
                                    .items_center()
                                    .when(i > 0, |d| d.child(div().px_0p5().text_color(p.text_tertiary).child("›")))
                                    .child(
                                        div()
                                            .id(("pane-step", usize::from(is_right) * 4096 + i))
                                            .px_1()
                                            .rounded(px(3.))
                                            .when(i == last, |d| d.font_weight(FontWeight::MEDIUM))
                                            .when(i < last, |d| d.cursor_pointer().hover(|s| s.bg(p.hover)))
                                            .child(name)
                                            .when(i < last, |d| {
                                                d.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                                    view.update(cx, |v, cx| v.go_up_to(Location::Path(dir.clone()), cx));
                                                }))
                                            }),
                                    )
                            }))
                    });
                    let has_strip = path_strip.is_some();
                    div()
                        // the first pane has its share, the second what is left
                        .map(|d| match (is_right, side_by_side) {
                            (true, _) => d.flex_1(),
                            (false, true) => d.flex_none().w(relative(split)),
                            (false, false) => d.flex_none().h(relative(split)),
                        })
                        .min_w_0()
                        .min_h_0()
                        .when(side_by_side, |d| d.h_full())
                        .when(!side_by_side, |d| d.w_full())
                        .relative()
                        .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            // (in the Open / Save dialog: a pick of the user's own from now on, see PickSession::touched)
                            if let Some(s) = this.picker() {
                                s.touched.set(true);
                            }
                            this.set_active_pane(is_right, cx)
                        }))
                        .when_some(path_strip, |d, strip| d.flex().flex_col().child(strip).child(div().flex_1().min_h_0().child(view.clone())))
                        .when(!has_strip, |d| d.child(view.clone()))
                        .when(active, |d| {
                            d.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(p.accent))
                        })
                };
                let left = pane(tab_state.left.clone(), false, !tab_state.right_active, cx);
                let right = pane(right.clone(), true, tab_state.right_active, cx);
                // The divider is dragged (issue 284). Its handle is a strip 7 px across laid over the line, the last child so that it is
                // above both panes; the press is the handle's alone (it must not start a selection box in the pane under it).
                let handle = div()
                    .id("split-resize")
                    .absolute()
                    .map(|d| {
                        if side_by_side {
                            d.top_0().bottom_0().left(relative(split)).ml(px(-3.)).w(px(7.)).cursor_col_resize()
                        } else {
                            d.left_0().right_0().top(relative(split)).mt(px(-3.)).h(px(7.)).cursor_row_resize()
                        }
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_drag(ResizeSplit, |_, _, _, cx| cx.new(|_| ResizeGhost));
                let follow = cx.listener(move |_, e: &DragMoveEvent<ResizeSplit>, _, cx| {
                    let share = if side_by_side {
                        split_share(f32::from(e.event.position.x), f32::from(e.bounds.left()), f32::from(e.bounds.size.width))
                    } else {
                        split_share(f32::from(e.event.position.y), f32::from(e.bounds.top()), f32::from(e.bounds.size.height))
                    };
                    if (share - cx.global::<crate::settings::Settings>().dual_pane_split).abs() > 0.001 {
                        crate::settings::update_live(cx, |s| s.dual_pane_split = share);
                    }
                });
                if side_by_side {
                    h_flex().size_full().relative().on_drag_move(follow).child(left).child(div().flex_none().w(px(1.)).h_full().bg(p.divider)).child(right).child(handle).into_any_element()
                } else {
                    v_flex().size_full().relative().on_drag_move(follow).child(left).child(div().flex_none().h(px(1.)).w_full().bg(p.divider)).child(right).child(handle).into_any_element()
                }
            }
        };
        // (a search started on Home has no folder (`Location::path` is None, issue 377), but its results are files like any other:
        // the pane shows them too, issue 2351)
        let previewable = {
            let loc = self.active_tab().read(cx).location();
            loc.path().is_some() || loc.cloud_address().is_some() || matches!(loc, Location::Search { .. })
        };
        let content_left_border_w = if windows_theme { 0. } else { CONTENT_BORDER_W };
        let content_right_inset_w = if !windows_theme && !compact { CONTENT_BORDER_W + CONTENT_CARD_RIGHT_MARGIN_W } else { 0. };
        let main_row_width = (self.viewport_w - content_side_used - content_left_border_w - content_right_inset_w).max(0.);
        let narrow_mode = cx.global::<crate::settings::Settings>().preview_narrow_mode;
        let floating_preview = !preview_bottom && !room_for_preview && narrow_mode == crate::settings::NarrowPreviewMode::Float;
        let force_normal_preview = narrow_mode == crate::settings::NarrowPreviewMode::Normal
            && normal_narrow_preview_fits(preview_bottom, room_for_preview, main_row_width);
        let has_room = room_for_preview || floating_preview || force_normal_preview;
        let pane_shown = self.preview_open && self.compact.is_none() && has_room && previewable;
        #[cfg(windows)]
        self.sync_cloud_preview(pane_shown, window.is_window_active(), cx);
        let right_preview_width = docked_right_preview_width(
            pane_shown,
            preview_bottom,
            floating_preview,
            force_normal_preview,
            self.preview_w,
            main_row_width,
        );
        let shelf_w = shelf_width(self.shelf_open, main_row_width, right_preview_width);
        let shelf = shelf_w.map(|width| {
            div()
                .w(px(width))
                .flex_shrink_0()
                .h_full()
                .border_l_1()
                .border_color(p.divider)
                .child(self.shelf.clone())
        });
        // the tabs in their column at the left (issue 1790), beside the toolbar and the file list
        let vertical_rail = vertical_tabs.then(|| self.render_vertical_tabs(&p, window, cx));
        // (the toolbar is drawn before this: a change of room draws once more, so its button follows)
        if self.preview_no_room == has_room {
            self.preview_no_room = !has_room;
            cx.notify();
        }
        // the hosted preview handler is a separate window: hide it whenever something of ours
        // could be under it (pane closed, a dialog or the Status Center open, palette, bulk rename)
        let overlay_open = self.dialog.is_some() || crate::prompt::current(window, cx).is_some() || crate::conflict_dialog::current(window, cx).is_some() || self.ops.read(cx).open || self.palette.is_some() || self.quick_jump.is_some() || self.bulk.is_some() || crate::organizer::is_open(window, cx) || crate::prop_chooser::is_open(window, cx) || crate::torrent_choice::is_open(window, cx);
        let covered = !pane_shown || overlay_open || self.quick_look.is_some();
        self.preview.update(cx, |pv, _| pv.set_occluded(covered));
        // the window the shell engine's questions belong to (issue 187: they opened behind it)
        if window.is_window_active() {
            rf_win::fileops::set_dialog_owner(crate::look::window::hwnd_of(window));
        }
        // an open QuickLook preview follows the focused item too (`quicklook::selection_is` sends only what changed)
        if cx.global::<crate::settings::Settings>().space_quicklook
            && window.is_window_active()
            && let Some((path, e)) = self.active_tab().read(cx).preview_target()
        {
            crate::quicklook::selection_is(&path, e.size);
        }
        // an open Seer preview follows the focused item too (`seer::selection_is` sends only what changed while Seer is visible)
        if cx.global::<crate::settings::Settings>().space_seer
            && window.is_window_active()
            && let Some((path, _)) = self.active_tab().read(cx).preview_target()
            && crate::archive_view::split_inside(&path).is_none()
        {
            crate::seer::selection_is(&path);
        }
        // Hızlı Bakış penceresi uygulamadan açıldıysa odaktaki öğeyi izler (oklar burada çalışır)
        let look_open = crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed);
        if look_open && window.is_window_active() {
            if let Some((path, e)) = self.active_tab().read(cx).preview_target() {
                let mut last = LOOK_FOLLOWED.lock().unwrap();
                if last.as_ref() != Some(&path) {
                    *last = Some(path.clone());
                    crate::archive_view::look_send(path, e.size, true);
                }
            }
        }
        // Quick Look follows the focused item (arrow keys keep working underneath)
        let ql_target = self.quick_look.as_ref().and_then(|_| self.active_tab().read(cx).preview_target());
        if self.quick_look.is_some() && ql_target.is_none() {
            self.close_quick_look(cx);
        }
        let quick_look_layer = self.quick_look.clone().map(|ql| {
            ql.update(cx, |pv, cx| {
                pv.set_occluded(overlay_open);
                pv.set_target(ql_target, cx);
            });
            div()
                .id("quick-look")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0., 0., 0., 0.45))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_quick_look(cx)))
                .child(
                    div()
                        .id("quick-look-card")
                        .w(relative(0.8))
                        .h(relative(0.82))
                        .p_4()
                        .rounded(theme::RADIUS)
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(ql)
                        .with_animation("ql-in", Animation::new(std::time::Duration::from_millis(140)).with_easing(ease_out_quint()), |el, t| {
                            el.opacity(t)
                        }),
                )
        });
        let preview = if pane_shown && !preview_bottom {
            // The pane keeps what it shows while a name is edited: a preview handler loading the next item (Tab goes on to its
            // name) takes the keyboard, and the rename box closed (issue 653: Tab renaming stopped with the preview pane open). It
            // follows once the rename ends.
            if self.active_tab().read(cx).renaming.is_none() {
                let target = self.pane_target(cx);
                self.preview.update(cx, |pv, cx| pv.set_target(target, cx));
            }
            let pair = self.preview_pair(cx);
            self.preview.update(cx, |pv, cx| pv.set_pair(pair, cx));
            if floating_preview {
                let pw = self.preview_w.min((main_row_width - 40.).max(PREVIEW_MIN)).min(main_row_width);
                Some(
                    div()
                        .w(px(pw))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .bg(p.window_bg)
                        .shadow_lg()
                        .border_l_1()
                        .border_color(p.divider)
                        .child(self.pane_content(&p, cx))
                        .on_key_down(cx.listener(Self::preview_key))
                        .child(resize_handle("preview-resize", ResizePreview, true)),
                )
            } else {
                Some(
                    div()
                        .w(px(right_preview_width))
                        .flex_shrink_0()
                        .h_full()
                        .relative()
                        .border_l_1()
                        .border_color(p.divider)
                        .child(self.pane_content(&p, cx))
                        .on_key_down(cx.listener(Self::preview_key))
                        .child(resize_handle("preview-resize", ResizePreview, true)),
                )
            }
        } else {
            None
        };
        let bottom_pane = self.preview_bottom_pane(preview_dock::BottomFrame { bottom: preview_bottom, shown: pane_shown, stacked: preview_stacked, side_w: content_side_used, viewport_h }, &p, cx);
        // the file list's slot, and the row that holds it with the shelf and the preview pane (at the right, or under them)
        let list_slot = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            // Drop a tab here: it moves into a new window (or merges into this window when dragged from another one).
            .when(self.ext_tab_drag_over, |d| d.bg(p.selection))
            .drag_over::<TabDrag>(move |s, _, _, _| s.bg(p.selection))
            .on_drop(cx.listener(|this, d: &TabDrag, window, cx| {
                hide_tab_drag_popup(cx);
                this.detach_tab(d.ix, window, cx)
            }))
            .child(content);
        let main_row: AnyElement = if preview_bottom {
            self.preview_bottom_row(list_slot, shelf, bottom_pane, cx)
        } else {
            h_flex().flex_1().min_h_0().relative().child(list_slot).children(shelf).children(preview).into_any_element()
        };

        let mut menu = crate::fluent_menu::current(window, cx);
        let workspace = v_flex()
            .id("workspace")
            // Release at the workspace level so navigation, redraws and focus changes
            // between the filter and list do not lose the press state.
            .capture_key_up(cx.listener(|this, ev: &KeyUpEvent, _, _| this.parent_backspace.release(&ev.keystroke)))
            // (and on any click in the window: issue 80)
            .capture_any_mouse_down(|_, _, _| rf_win::dnd::sweep_drag_images())
            // The mouse side buttons step through the history from anywhere in the window. They were heard only on the file
            // list so a press over the sidebar or the status bar did nothing (issue 3588). The list stops its own press so
            // one press there still steps once.
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|this, _: &MouseDownEvent, window, cx| this.nav_history(window, cx, |v, cx| v.back(cx))))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|this, _: &MouseDownEvent, window, cx| this.nav_history(window, cx, |v, cx| v.forward(cx))))
            .child(rf_ui::selection::Selection::for_window(window, cx))
            // a tab let go of outside the window goes into the window under the pointer, or into a new one (issue 305; the capture
            // phase's listeners run only for a pointer over the element, this one for a pointer outside it)
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, window, cx| this.tab_released_outside(ev, window, cx)))
            // and so does one let go of over the window where another rustyfiles window lies on top of it, or while it shows snapped into
            // one: this runs before the drop targets under the pointer, which leaves the release to them otherwise (issue 4266)
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                if ev.button == MouseButton::Left && TAB_DRAGGED.load(std::sync::atomic::Ordering::Relaxed) >= 0 {
                    this.tab_released_outside(ev, window, cx);
                }
            }))
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            // Windows 10 draws no top edge on a window without a title bar (Windows 11 does): the line is drawn here, as Windows
            // Terminal does (issue 990: "a line is missing from the top of the window"), but not on a maximized window, which has none
            .when(rf_win::osver::build() < 22000 && !window.is_maximized(), |d| d.border_t_1().border_color(p.border))
            // the pointer coming over the window gives its glass back the full rate (and thaws it): one event on entering, none while
            // it moves
            .on_hover(cx.listener(|this, over: &bool, _, _| {
                if *over && this.glass_hwnd != 0 {
                    rf_win::glass::pointer_over(this.glass_hwnd);
                }
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.nav_history(window, cx, |v, cx| v.back(cx))))
            // Windows' own dialogs (credentials, reconnect at sign-in); the drive list notices the new / removed drive by itself.
            // On a thread of their own, as every other Windows dialog here (`settings_view::pick_into`): run here, inside the
            // action, the dialog's modal loop handed our windows their messages while the app was borrowed, and the app closed
            // (issue 46: "Clicking on map network drive crashes and closes the explorer window").
            .on_action(cx.listener(|_, _: &RestartApp, _, cx| crate::restart(cx)))
            .on_action(cx.listener(|this, _: &SaveSession, window, cx| this.save_named_session(window, cx)))
            .on_action(cx.listener(|_, _: &MapNetworkDrive, window, _| {
                let owner = Self::hwnd(window).unwrap_or(0);
                std::thread::spawn(move || rf_win::network::map_drive_dialog(owner));
            }))
            .on_action(cx.listener(|_, _: &DisconnectNetworkDrive, window, _| {
                let owner = Self::hwnd(window).unwrap_or(0);
                std::thread::spawn(move || rf_win::network::disconnect_drive_dialog(owner));
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| this.nav_history(window, cx, |v, cx| v.forward(cx))))
            .on_action(cx.listener(|this, _: &GoUp, window, cx| this.nav_history(window, cx, |v, cx| v.up(cx))))
            .on_action(cx.listener(|this, _: &GoHome, window, cx| this.navigate(Location::Home, window, cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.with_tab(cx, |v, cx| v.refresh(cx))))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.with_tab(cx, |v, cx| v.toggle_hidden(cx))))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.open_new_tab(window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| {
                // New window at the current folder, offset from this one.
                let loc = this.active_tab().read(cx).location().clone();
                let mut b = window.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                cx.defer(move |cx| {
                    crate::open_main_window_in_front_at(Some(loc), Some(WindowBounds::Windowed(b)), cx);
                });
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                // With a DirectLook preview on the screen, Ctrl+W closes the preview and keeps the tab; the next one closes the tab
                // (issue 2292: DirectLook opens without the keyboard, so the key came here and closed the tab behind it)
                if crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
                    crate::look::ipc::send(crate::look::ipc::Msg::Close, false);
                    crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
                    *LOOK_FOLLOWED.lock().unwrap() = None;
                    cx.notify();
                    return;
                }
                let i = this.active;
                this.close_tab(i, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                let n = this.tabs.len();
                this.activate((this.active + 1) % n, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                let n = this.tabs.len();
                this.activate((this.active + n - 1) % n, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab1, window, cx| this.select_tab_number(1, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab2, window, cx| this.select_tab_number(2, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab3, window, cx| this.select_tab_number(3, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab4, window, cx| this.select_tab_number(4, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab5, window, cx| this.select_tab_number(5, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab6, window, cx| this.select_tab_number(6, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab7, window, cx| this.select_tab_number(7, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab8, window, cx| this.select_tab_number(8, window, cx)))
            .on_action(cx.listener(|this, _: &SelectTab9, window, cx| this.select_tab_number(9, window, cx)))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                if let Some(loc) = this.closed.pop() {
                    this.open_tab(loc, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| this.begin_address_edit(window, cx)))
            .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| this.cycle_focus(true, window, cx)))
            .on_action(cx.listener(|this, _: &FocusPrevPane, window, cx| this.cycle_focus(false, window, cx)))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.toggle_preview(cx);
            }))
            .on_action(cx.listener(|this, _: &DuplicateTab, window, cx| {
                let loc = this.active_tab().read(cx).location().clone();
                this.open_tab_beside(loc, None, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| this.close_other_tabs(window, cx)))
            .on_action(cx.listener(|this, _: &CloseAllTabs, window, cx| this.close_all_tabs(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTabsToRight, window, cx| this.close_tabs_to_side(this.active, true, window, cx)))
            .on_action(cx.listener(|this, _: &CloseTabsToLeft, window, cx| this.close_tabs_to_side(this.active, false, window, cx)))
            .on_action(cx.listener(|this, _: &SplitPaneSideBySide, window, cx| this.split_pane(true, window, cx)))
            .on_action(cx.listener(|this, _: &SplitPaneStacked, window, cx| this.split_pane(false, window, cx)))
            .on_action(cx.listener(|this, _: &CloseActivePane, window, cx| this.close_active_pane(window, cx)))
            .on_action(cx.listener(|this, _: &OpenTerminalAdmin, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    crate::ctx_menu::open_terminal_admin(dir);
                }
            }))
            .on_action(cx.listener(|_, _: &ToggleTheme, window, cx| {
                use crate::settings::ThemePref;
                let dark = crate::theme::Palette::for_window(window).dark;
                crate::settings::update(cx, |s| s.theme = if dark { ThemePref::Light } else { ThemePref::Dark });
            }))
            .on_action(cx.listener(|this, _: &OrganizeFolder, window, cx| {
                match this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    Some(dir) => crate::organizer::organize_folder(dir, window, cx),
                    None => crate::organizer::not_a_folder(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &OpenIconThemesFolder, window, cx| {
                if let Some(d) = crate::settings::app_dir() {
                    let d = d.join("icon-themes");
                    let _ = std::fs::create_dir_all(&d);
                    this.open_tab(Location::Path(d), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &EditFiles, _, cx| {
                let paths = this.active_tab().read(cx).selection_paths();
                if !paths.is_empty() {
                    edit_in_text_editor(paths, cx.global::<crate::settings::Settings>().text_editor_path.clone());
                }
            }))
            .on_action(cx.listener(|this, _: &OpenInIde, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    let ide = cx.global::<crate::settings::Settings>().ide_path.clone();
                    open_in_ide(dir, ide);
                }
            }))
            .on_action(cx.listener(|_, _: &ToggleToolbar, _, cx| {
                let v = !cx.global::<crate::settings::Settings>().show_toolbar;
                crate::settings::update(cx, |s| s.show_toolbar = v);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                let v = !this.sidebar_open;
                crate::settings::update(cx, |s| s.sidebar_open = v);
            }))
            .on_action(cx.listener(|this, _: &ToggleDualPane, window, cx| this.toggle_dual_pane(window, cx)))
            .on_action(cx.listener(|this, _: &ComparePanes, window, cx| this.toggle_compare(window, cx)))
            .on_action(cx.listener(|this, _: &CompareContents, window, cx| this.compare_contents(window, cx)))
            .on_action(cx.listener(|this, _: &CompareSubfolders, window, cx| this.compare_subfolders(window, cx)))
            .on_action(cx.listener(|this, _: &SelectCompareDifferences, window, cx| this.select_compare_differences(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleShelf, _, cx| this.toggle_shelf(cx)))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &ToggleAlwaysOnTop, window, _| this.toggle_always_on_top(window)))
            .on_action(cx.listener(|this, _: &ToggleCompactOverlay, window, cx| this.toggle_compact(window, cx)))
            .on_action(cx.listener(|_, _: &ToggleSingleClick, _, cx| {
                crate::settings::update(cx, |s| s.single_click = next_click_pref(s.single_click));
            }))
            .on_action(cx.listener(|this, _: &GoToFolderAlias, window, cx| {
                // Files: the address box opens with "@" and lists the aliases
                this.begin_address_edit(window, cx);
                this.address.update(cx, |s, cx| s.set_value("@", window, cx));
                this.update_suggestions("@".into(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| this.toggle_command_palette(window, cx)))
            .on_action(cx.listener(|this, _: &SearchFolderHistory, window, cx| {
                this.toggle_palette(crate::command_palette::PaletteMode::Folders, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SearchTabs, window, cx| this.toggle_palette(crate::command_palette::PaletteMode::Tabs, window, cx)))
            .on_action(cx.listener(|this, _: &QuickJump, window, cx| this.toggle_quick_jump(window, cx)))
            .on_action(cx.listener(|this, _: &GoSettings, window, cx| this.navigate(Location::Settings, window, cx)))
            .on_action(cx.listener(|this, _: &GoRecycleBin, window, cx| this.navigate(Location::RecycleBin, window, cx)))
            .on_action(cx.listener(|this, _: &SwitchPane, window, cx| {
                let r = !this.tabs[this.active].right_active;
                this.set_active_pane(r, cx);
                this.focus_active(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewDetails, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Details, cx))))
            .on_action(cx.listener(|this, _: &ViewGrid, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Grid, cx))))
            .on_action(cx.listener(|this, _: &ViewColumns, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Columns, cx))))
            .on_action(cx.listener(|this, _: &ViewCards, _, cx| {
                this.with_tab(cx, |v, cx| v.set_layout(ViewMode::Grid, crate::folder_view::GridStyle::Cards, cx))
            }))
            .on_action(cx.listener(|this, _: &ViewList, _, cx| {
                this.with_tab(cx, |v, cx| v.set_layout(ViewMode::Grid, crate::folder_view::GridStyle::List, cx))
            }))
            .on_action(cx.listener(|this, _: &ViewPhotos, _, cx| {
                this.with_tab(cx, |v, cx| v.set_layout(ViewMode::Grid, crate::folder_view::GridStyle::Photos, cx))
            }))
            // a fixed sort for each column and direction (for a shortcut: none of them flips when used again)
            .on_action(cx.listener(|this, _: &SortNameAToZ, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Name, rf_core::SortDir::Asc, cx))))
            .on_action(cx.listener(|this, _: &SortNameZToA, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Name, rf_core::SortDir::Desc, cx))))
            .on_action(cx.listener(|this, _: &SortModifiedNewestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Modified, rf_core::SortDir::Desc, cx))))
            .on_action(cx.listener(|this, _: &SortModifiedOldestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Modified, rf_core::SortDir::Asc, cx))))
            .on_action(cx.listener(|this, _: &SortCreatedNewestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Created, rf_core::SortDir::Desc, cx))))
            .on_action(cx.listener(|this, _: &SortCreatedOldestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Created, rf_core::SortDir::Asc, cx))))
            .on_action(cx.listener(|this, _: &SortTypeAToZ, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Type, rf_core::SortDir::Asc, cx))))
            .on_action(cx.listener(|this, _: &SortTypeZToA, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Type, rf_core::SortDir::Desc, cx))))
            .on_action(cx.listener(|this, _: &SortSizeLargestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Size, rf_core::SortDir::Desc, cx))))
            .on_action(cx.listener(|this, _: &SortSizeSmallestFirst, _, cx| this.with_tab(cx, |v, cx| v.sort_fixed(rf_core::SortKey::Size, rf_core::SortDir::Asc, cx))))
            .on_action(cx.listener(|this, _: &ToggleFilter, window, cx| {
                // (as the toolbar's button: only where there is a folder to filter, or to close an open strip)
                if filter_button_enabled(this.filter_bar, this.active_tab().read(cx).location()) {
                    this.toggle_filter_bar(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.enter_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTerminal, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    crate::ctx_menu::open_terminal(dir);
                }
            }))
            .relative()
            .children(backdrop_layers)
            .child({
                // The column of tabs (issue 1790) stands beside the toolbar and the file list, from the top of the window: a
                // browser's vertical tabs. With the strip at the top it is the window it always was.
                let content_area = h_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizePreview>, _, cx| {
                        let s = cx.global::<crate::settings::Settings>();
                        // (the content card's right margin and border: none in the Explorer look, none at the right when compact)
                        let margin = if s.windows_file_explorer_theme || s.compact_window { 0. } else { 9. };
                        let w = f32::from(e.bounds.right() - e.event.position.x) - margin;
                        this.set_pane_width(false, w, cx);
                    }))
                    .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizeSidebar>, _, cx| {
                        let w = f32::from(e.event.position.x - e.bounds.left());
                        this.set_pane_width(true, w, cx);
                    }))
                    .children(sidebar.map(|s| {
                        div()
                            .id("sidebar-slot")
                            .h_full()
                            .relative()
                            .flex_shrink_0()
                            .when(windows_theme && !glass_peek, |d| d.border_r_1().border_color(p.divider))
                            .child(div().h_full().when(glass_peek, |d| d.opacity(0.)).child(s))
                            .child(resize_handle("sidebar-resize", ResizeSidebar, false))
                            // on the rail, a pointer that RESTS opens the full sidebar over the content: a pointer only passing over
                            // the rail (on its way from the window's edge to the list, in an Open/Save dialog that starts with the rail)
                            // opened it and covered the files; the Dock had the same fault and the same cure (5 units, 50 ms)
                            .on_hover(cx.listener(|this, h: &bool, window, cx| {
                                if !this.sidebar_rail {
                                    return;
                                }
                                this.rail_hovering = *h;
                                this.rail_intent.outside();
                                if !*h {
                                    if this.rail_peek[0] {
                                        this.rail_peek[0] = false;
                                        cx.notify();
                                    }
                                    return;
                                }
                                if this.rail_peek[0] {
                                    return;
                                }
                                this.rail_intent_look(window.mouse_position(), window, cx);
                                // (a pointer that stops dead sends no more moves: it is looked at a few times a second while it is on the
                                // rail and the sidebar is not out yet)
                                cx.spawn_in(window, async move |this, cx| {
                                    loop {
                                        cx.background_executor().timer(std::time::Duration::from_millis(25)).await;
                                        let go_on = this
                                            .update_in(cx, |this, window, cx| {
                                                if !this.sidebar_rail || !this.rail_hovering || this.rail_peek[0] {
                                                    return false;
                                                }
                                                this.rail_intent_look(window.mouse_position(), window, cx);
                                                !this.rail_peek[0]
                                            })
                                            .unwrap_or(false);
                                        if !go_on {
                                            break;
                                        }
                                    }
                                })
                                .detach();
                            }))
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                                if this.sidebar_rail && this.rail_hovering && !this.rail_peek[0] {
                                    this.rail_intent_look(ev.position, window, cx);
                                }
                            }))
                            // drawn after the list and the preview, so it lies over them
                            .children(peek.map(|d| deferred(d).with_priority(1)))
                    }))
                    .child({
                        let content_card = div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(p.content_bg)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            // (compact: no margin and no round corners at the right and the bottom, only the edges that face the
                            // sidebar and the bars)
                            .when(!windows_theme && !compact, |d| d.mr_2().rounded(theme::RADIUS).border_1().border_color(p.border))
                            .when(left_inset > 0., |d| d.ml_2())
                            .when(!windows_theme && compact, |d| d.rounded_tl(theme::RADIUS).border_l_1().border_t_1().border_color(p.border))
                            .children(content_commandbar)
                            .children(filter_strip)
                            // (in the Open / Save dialog, a click in the list is the user's own pick: PickSession::touched)
                            .child(div().flex_1().min_h_0().flex().flex_col().when(self.picker.is_some(), |d| {
                                d.capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                                    if let Some(s) = this.picker() {
                                        s.touched.set(true);
                                    }
                                }))
                            }).child(main_row))
                            // the floating card of a running operation (Settings → Aktarım ilerlemesi → Yüzen kart)
                            .children(cards)
                            .children(tip_strip)
                            .children(star_strip)
                            .children(donate_strip)
                            .when(show_statusbar, |d| d.child(status))
                            .children(picker_footer)
                            // Windows' own Open / Save keys in rustyfiles' dialog (issue 389): Alt+S saves, Alt+O opens (a folder dialog
                            // takes either), Alt+N goes to the name box; from the list or from the box
                            .when(self.picker.is_some(), |d| {
                                // the list's arrow keys pick as a click does (PickSession::touched); Escape, when nothing in the
                                // window took it, closes the dialog as Windows' own does (issue 389)
                                d.capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                    let Some(s) = this.picker() else { return };
                                    let k = &ev.keystroke;
                                    let nav = matches!(k.key.as_str(), "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown");
                                    if nav && !s.name.read(cx).focus_handle(cx).is_focused(window) {
                                        s.touched.set(true);
                                    }
                                    if s.name.read(cx).focus_handle(cx).is_focused(window) && crate::picker::suggest_key(&s, ev, window, cx) {
                                        cx.stop_propagation();
                                        return;
                                    }
                                    // (Escape in the name box; in the list it is the list's, which tells us: FolderEvent::Escape)
                                    if k.key == "escape" && !k.modifiers.modified() && s.name.read(cx).focus_handle(cx).is_focused(window) {
                                        cx.stop_propagation();
                                        crate::picker::cancel(this, window);
                                    }
                                }))
                                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                    let k = &ev.keystroke;
                                    if !k.modifiers.alt || k.modifiers.control || k.modifiers.shift {
                                        return;
                                    }
                                    let Some(s) = this.picker() else { return };
                                    use rustyfiles_dialog::proto::Mode;
                                    match (k.key.as_str(), s.req.mode) {
                                        ("s", Mode::Save | Mode::Folder) | ("o", Mode::Open | Mode::Folder) => {
                                            cx.stop_propagation();
                                            crate::picker::accept(this, window, cx);
                                        }
                                        ("n", _) => {
                                            cx.stop_propagation();
                                            s.name.update(cx, |st, cx| st.focus(window, cx));
                                        }
                                        _ => {}
                                    }
                                }))
                            });
                        if glass_peek {
                            let full_w = self.sidebar_w;
                            let opening = peek_wanted;
                            let serial = self.rail_peek_serial;
                            let clip_box = div().id("content-peek-clip").absolute().top_0().bottom_0().right_0().overflow_hidden();
                            let inner_box = h_flex().id("content-peek-inner").absolute().top_0().bottom_0().right_0().child(content_card);
                            // Clip the overlapped strip of the content card so HyperGlass shows cleanly behind the translucent peek panel
                            // instead of text/lenses bleeding through, without changing the content card's layout width.
                            let clipped = if crate::settings::animations() {
                                let (ms, bounce) = if opening { (RAIL_OUT_MS, RAIL_BOUNCE) } else { (RAIL_IN_MS, 0.0) };
                                let inner_el = inner_box.left_0().with_animation(
                                    ("content-peek-inner", serial as usize),
                                    Animation::new(std::time::Duration::from_millis(ms)).with_easing(move |t| rf_win::dock::spring::curve_with(t, bounce)),
                                    move |el, t| {
                                        let shown = if opening { t } else { 1.0 - t };
                                        el.left(px(-rail_peek_overlap(full_w, shown)))
                                    },
                                );
                                clip_box
                                    .left_0()
                                    .child(inner_el)
                                    .with_animation(
                                        ("content-peek-clip", serial as usize),
                                        Animation::new(std::time::Duration::from_millis(ms)).with_easing(move |t| rf_win::dock::spring::curve_with(t, bounce)),
                                        move |el, t| {
                                            let shown = if opening { t } else { 1.0 - t };
                                            el.left(px(rail_peek_overlap(full_w, shown)))
                                        },
                                    )
                                    .into_any_element()
                            } else {
                                let overlap = rail_peek_overlap(full_w, 1.0);
                                clip_box.left(px(overlap)).child(inner_box.left(px(-overlap))).into_any_element()
                            };
                            div().flex_1().min_w_0().h_full().relative().child(clipped).into_any_element()
                        } else {
                            content_card.into_any_element()
                        }
                    })
                ;
                let right = v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(titlebar)
                    .child(toolbar)
                    .children(bookmarks_bar)
                    .children(top_commandbar)
                    .child(content_area)
                    .when(!windows_theme && !compact, |d| d.child(div().h(px(8.))));
                match vertical_rail {
                    Some(rail) => h_flex()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        // (h_flex centers its children; the column of bars and the file list must take the row's height)
                        .items_stretch()
                        .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizeVtabs>, _, cx| {
                            let w = f32::from(e.event.position.x - e.bounds.left());
                            this.set_vertical_tabs_width(w, cx);
                        }))
                        .child(rail)
                        .child(right)
                        .into_any_element(),
                    None => right.into_any_element(),
                }
            })
            // Last children = painted on top.
            .children(crate::status_center::render_flyout(
                &self.ops,
                &p,
                theme::titlebar_h() + px(if windows_theme { 60. } else { theme::address_row_h(false) - 4. }),
                cx,
            ))
            .children(crate::status_center::update_toast(&p, self.picker.is_some(), cx.global::<crate::settings::Settings>().dismissed_update.as_deref()))
            .children(quick_look_layer)
            .children(self.palette.clone())
            .children(self.quick_jump.clone())
            .children(if self.dialog.is_none() { menu.take() } else { None })
            .children(crate::prompt::current(window, cx))
            .children(crate::prop_chooser::overlay(window, cx))
            .children(crate::torrent_choice::overlay(window, cx))
            .children(crate::conflict_dialog::current(window, cx))
            .children(crate::organizer::overlay(window, cx))
            .children(self.bulk.clone().map(|br| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0., 0., 0., 0.3))
                    // the pointer over the dialog is not over the folder behind it: without this the rows under it kept their hover, and
                    // their details cards (a folder's name, dates and path) opened over the dialog (issue 3048); the other dialogs' veils do it too
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(br)
            }));
        // Keep workspace shortcuts out of the form's dispatch path. Paint
        // it and its text menus above the sidebar peek and suggestions.
        if let Some(dialog) = &self.dialog {
            let layer = div().absolute().inset_0().child(dialog.clone()).children(menu);
            div().relative().size_full().child(workspace).child(deferred(layer).with_priority(3)).into_any_element()
        } else {
            workspace.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{breadcrumbs, format_selection_status, look_pair, parse_location, tab_hints, tab_path_shown, vertical_tabs_width, VTAB_COLLAPSED_W, VTAB_MAX_W, VTAB_MIN_W};
    use crate::folder_view::SelectionDuration;
    use crate::t;
    use crate::workspace::tab_terminal_dir;
    use rf_core::Location;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_sidebar_may_be_dragged_wider_than_420_px_while_the_list_keeps_its_room() {
        assert_eq!(super::sidebar_drag_max(1600.), 1600. - rf_core::previewpane::LIST_MIN_W);
        assert!(super::sidebar_drag_max(1600.) > 420.);
        // a narrow window never pushes the limit under the sidebar's own minimum
        assert_eq!(super::sidebar_drag_max(300.), super::SIDEBAR_MIN);
        assert_eq!(super::sidebar_drag_max(9000.), super::SIDEBAR_MAX);
    }

    #[test]
    fn space_compares_two_selected_files_only() {
        let (a, b, c) = (PathBuf::from(r"C:\x\a.txt"), PathBuf::from(r"C:\x\b.txt"), PathBuf::from(r"C:\x\c"));
        let none = |_: &Path| false;
        assert_eq!(look_pair(&[(a.clone(), false), (b.clone(), false)], none), Some((a.clone(), b.clone())));
        // one file, three, or a folder among them: Space previews as before
        assert_eq!(look_pair(&[(a.clone(), false)], none), None);
        assert_eq!(look_pair(&[(a.clone(), false), (b.clone(), false), (c.clone(), false)], none), None);
        assert_eq!(look_pair(&[(a.clone(), false), (c.clone(), true)], none), None);
        // an item inside an archive has no path to open
        assert_eq!(look_pair(&[(a.clone(), false), (b.clone(), false)], |p: &Path| p == b.as_path()), None);
    }

    #[test]
    fn the_picture_steps_the_list_that_shows_it_not_the_newest_one() {
        let (a, b) = (PathBuf::from(r"C:\x\a.png"), PathBuf::from(r"C:\x\b.png"));
        // the newest list shows another file: the owner is the later one, so the step goes there
        let targets = vec![Some(b.clone()), None, Some(a.clone())];
        assert_eq!(super::look_owner_index(Some(a.as_path()), &targets), Some(2));
        assert_eq!(super::look_owner_index(Some(b.as_path()), &targets), Some(0));
        // no list holds the picture (opened from Explorer, or its list was closed): no owner
        assert_eq!(super::look_owner_index(Some(Path::new(r"C:\x\gone.png")), &targets), None);
        assert_eq!(super::look_owner_index(None, &targets), None);
        assert_eq!(super::look_owner_index(Some(a.as_path()), &[]), None);
    }

    #[test]
    fn the_tabs_column_keeps_the_width_it_was_dragged_to_within_its_limits() {
        assert_eq!(vertical_tabs_width(200.0, false), 200.0);
        assert_eq!(vertical_tabs_width(20.0, false), VTAB_MIN_W);
        assert_eq!(vertical_tabs_width(9999.0, false), VTAB_MAX_W);
        // a collapsed column is the narrow strip whatever width it had
        assert_eq!(vertical_tabs_width(200.0, true), VTAB_COLLAPSED_W);
    }

    #[test]
    fn tab_hints_keep_the_whole_path_and_name_a_pinned_tab() {
        let shown = "Home".into();
        let path = Some(Path::new(r"C:\work\files"));
        let tip = |dir, pinned, name| super::tab_tip(dir, pinned, name, &shown);
        assert_eq!(tip(path, false, Some("Docs")), r"C:\work\files");
        assert_eq!(tip(path, true, None), r"C:\work\files");
        assert_eq!(tip(path, true, Some("Docs")), r"Docs - C:\work\files");
        assert_eq!(tip(None, true, None), "Home");
    }

    #[test]
    fn a_path_on_a_tab_keeps_its_end() {
        // ten pixels a character, so the room can be read off the strings
        let measure = |s: &str| s.chars().count() as f32 * 10.;
        let path = r"C:\Program Files\Caesium Image Compressor\networkinformation";
        // whole while it fits
        assert_eq!(tab_path_shown(path, 10_000., &measure), path);
        // the issue's two tabs now read differently: the end of the path is what shows (issue 3323)
        assert_eq!(tab_path_shown(path, 300., &measure), r"C:\…\networkinformation");
        assert_eq!(tab_path_shown(r"C:\Program Files\Caesium Image Compressor", 300., &measure), r"C:\…\Caesium Image Compressor");
        // more room keeps more whole folders
        assert_eq!(tab_path_shown(path, 500., &measure), r"C:\…\Caesium Image Compressor\networkinformation");
        // a last folder wider than the tab is cut from its front and its end still shows
        assert_eq!(tab_path_shown(r"C:\a\abcdefghijklmnopqrstuvwxyz", 150., &measure), r"C:\…pqrstuvwxyz");
        // a share keeps its server and share names
        assert_eq!(tab_path_shown(r"\\synology\series\a very long folder name\episode", 300., &measure), r"\\synology\series\…\episode");
    }

    #[cfg(windows)]
    #[test]
    fn cloud_crumbs_and_restored_tabs_keep_the_account() {
        let loc = parse_location(r"RCLONE:Work@home:\Photos\İzmir").unwrap();
        assert_eq!(super::session_place(&super::session_text(&loc)), loc);
        assert!(super::tab_terminal_dir(&loc).is_none());
        assert!(parse_location("rclone:C:Windows").is_none());
        assert!(parse_location("rclone:work:../other").is_none());
        let crumbs = breadcrumbs(loc.cloud_address().unwrap(), false);
        assert_eq!(crumbs, vec![
            ("Work@home".into(), Location::Path("rclone:Work@home:".into())),
            ("Photos".into(), Location::Path("rclone:Work@home:Photos".into())),
            ("İzmir".into(), loc),
        ]);
    }

    #[test]
    fn crumbs() {
        // the names are read on a worker in the app (FolderView::warm_labels); here the same call, first
        rf_win::localized::warm(crate::nav_touch::label_paths(Path::new(r"C:\Users\demo")));
        let c = breadcrumbs(Path::new(r"C:\Users\demo"), false);
        let labels: Vec<_> = c.iter().map(|(l, _)| l.as_str()).collect();
        // C:\Users shows Explorer's localized name ("Kullanıcılar" on Turkish Windows)
        let users = rf_win::localized::label_if_known(Path::new(r"C:\Users")).map_or("Users".to_string(), |l| l.to_string());
        assert_eq!(labels, vec!["C:", users.as_str(), "demo"]);
        // with the disk's names (issue 442)
        let real: Vec<String> = breadcrumbs(Path::new(r"C:\Users\demo"), true).into_iter().map(|(l, _)| l).collect();
        assert_eq!(real, vec!["C:", "Users", "demo"]);
        assert_ne!(users, "");
        assert_eq!(c[0].1, Location::Path(PathBuf::from(r"C:\")));
        assert_eq!(parse_location("d:"), Some(Location::Path(PathBuf::from(r"d:\"))));
        // a server's own crumb leads to the server, not to `\server` (discussion 737)
        let s = breadcrumbs(Path::new(r"\\synology"), false);
        assert_eq!(s, vec![("synology".to_string(), Location::Path(PathBuf::from(r"\\synology")))]);
        let share = breadcrumbs(Path::new(r"\\synology\series\a"), false);
        assert_eq!(share.last().map(|c| &c.1), Some(&Location::Path(PathBuf::from(r"\\synology\series\a"))));
    }

    /// Issue 1800: an FTP folder's crumbs keep its address. Built from the path's parts, `ftp://u:pw@host/enpub` came out as
    /// `ftp:\u:pw@host\enpub`, which a pin made from the crumb's menu then kept and could not open after a restart.
    #[test]
    fn an_ftp_folders_crumbs_keep_its_address() {
        let c = breadcrumbs(Path::new("ftp://u:pw@host:2121/enpub/sub"), false);
        let locs: Vec<_> = c.iter().map(|(_, l)| l.clone()).collect();
        assert_eq!(
            locs,
            vec![
                Location::Path(PathBuf::from("ftp://u:pw@host:2121")),
                Location::Path(PathBuf::from("ftp://u:pw@host:2121/enpub")),
                Location::Path(PathBuf::from("ftp://u:pw@host:2121/enpub/sub")),
            ]
        );
        let labels: Vec<_> = c.iter().map(|(l, _)| l.as_str()).collect();
        // (the password is never shown in a crumb)
        assert_eq!(labels, vec!["u@host:2121", "enpub", "sub"]);
        // the server alone, and a path that came back with backslashes
        assert_eq!(breadcrumbs(Path::new("ftp://host"), false), vec![("host".to_string(), Location::Path(PathBuf::from("ftp://host")))]);
        assert_eq!(breadcrumbs(Path::new(r"ftp://host\a"), false).last().map(|c| &c.1), Some(&Location::Path(PathBuf::from("ftp://host/a"))));
        // the same address keeping for sftp (issue 1800)
        let s = breadcrumbs(Path::new("sftp://u@host:2222/home/sub"), false);
        let slocs: Vec<_> = s.iter().map(|(_, l)| l.clone()).collect();
        assert_eq!(
            slocs,
            vec![
                Location::Path(PathBuf::from("sftp://u@host:2222")),
                Location::Path(PathBuf::from("sftp://u@host:2222/home")),
                Location::Path(PathBuf::from("sftp://u@host:2222/home/sub")),
            ]
        );
        assert_eq!(breadcrumbs(Path::new(r"sftp://host\a"), false).last().map(|c| &c.1), Some(&Location::Path(PathBuf::from("sftp://host/a"))));
    }

    #[test]
    fn the_terminal_button_is_only_for_real_folders() {
        assert!(tab_terminal_dir(&Location::Home).is_none());
        assert!(tab_terminal_dir(&Location::Settings).is_none());
        let p = |s: &str| Some(PathBuf::from(s));
        let hints = tab_hints(&[
            p(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"),
            p(r"C:\Users\u\AppData\Roaming\Microsoft\Windows\Start Menu\Programs"),
            p(r"C:\Users\u\Music"),
            None,
            p(r"D:\a\x\Data"),
            p(r"E:\b\x\Data"),
        ]);
        // the nearest level that differs: "Start Menu", "Windows", "Microsoft" are the same in both; then ProgramData / Roaming
        assert_eq!(hints[0].as_deref(), Some("ProgramData"));
        assert_eq!(hints[1].as_deref(), Some("Roaming"));
        assert_eq!(hints[2], None, "a name no other tab has");
        assert_eq!(hints[3], None);
        assert_eq!((hints[4].as_deref(), hints[5].as_deref()), (Some("a"), Some("b")));
        let dir = std::env::temp_dir();
        assert_eq!(tab_terminal_dir(&Location::Path(dir.clone())), Some(dir));
        assert!(tab_terminal_dir(&Location::Path(PathBuf::from(r"C:\Downloads\photos.zip\2024"))).is_none());
        assert!(tab_terminal_dir(&Location::Path(PathBuf::from("ftp://example.com/pub"))).is_none());
    }

    #[test]
    fn tab_hints_keep_duplicate_paths_and_original_parent_spelling() {
        let p = |s: &str| Some(PathBuf::from(s));
        let hints = tab_hints(&[
            p("C:/A/Shared/Reports"),
            p("c:/a/shared/reports"),
            p("D:/B/Shared/REPORTS"),
            p("D:/B/Other/Reports"),
            p("C:/Unique"),
            None,
        ]);
        assert_eq!(hints[0].as_deref(), Some("A"));
        assert_eq!(hints[1].as_deref(), Some("a"));
        assert_eq!(hints[2], None, "each ancestor is shared by another different path");
        assert_eq!(hints[3].as_deref(), Some("Other"));
        assert_eq!(hints[4], None);
        assert_eq!(hints[5], None);
        assert_eq!(tab_hints(&[p("C:/A/Reports"), p("c:/a/reports")]), vec![None, None]);
    }

    #[test]
    fn selection_status_formats_size_and_media_duration() {
        // Single clip: "<item> · <size> · <Duration> 3:25"
        let single_3m25s = (3 * 60 + 25) * 10_000_000u64;
        let (single, single_dur) = format_selection_status(
            1,
            44_354_764,
            false,
            Some(SelectionDuration { total_100ns: single_3m25s, counted: 1, total_media: 1, loading: false }),
        );
        assert!(single_dur);
        let single_parts: Vec<&str> = single.split(" · ").collect();
        assert_eq!(single_parts.len(), 3, "expected count, size, and single duration: {single}");
        assert!(single_parts[0].contains('1'), "expected item count in {single}");
        assert!(!single_parts[1].is_empty(), "expected non-empty size in {single}");
        assert_eq!(single_parts[2], format!("{} 3:25", t!("Süre")));

        // 50 clips with size + total duration: "<items> · <size> · <Total duration> 1:24:15"
        let total_1h24m15s = (3600 + 24 * 60 + 15) * 10_000_000u64;
        let (text, has_dur) = format_selection_status(
            50,
            4_509_715_660,
            false,
            Some(SelectionDuration { total_100ns: total_1h24m15s, counted: 50, total_media: 50, loading: false }),
        );
        assert!(has_dur);
        let parts: Vec<&str> = text.split(" · ").collect();
        assert_eq!(parts.len(), 3, "expected count, size, and duration: {text}");
        assert!(parts[0].contains("50"), "expected item count in {text}");
        assert!(!parts[1].is_empty(), "expected non-empty size in {text}");
        assert_eq!(parts[2], format!("{} 1:24:15", t!("Toplam süre")));

        // Partial count (unreadable/missing durations once finished): appends "(48/50)"
        let (partial, partial_dur) = format_selection_status(
            50,
            4_509_715_660,
            false,
            Some(SelectionDuration { total_100ns: total_1h24m15s, counted: 48, total_media: 50, loading: false }),
        );
        assert!(partial_dur);
        let partial_parts: Vec<&str> = partial.split(" · ").collect();
        assert_eq!(partial_parts.len(), 3, "expected count, size, and partial duration: {partial}");
        assert_eq!(partial_parts[2], format!("{} 1:24:15 (48/50)", t!("Toplam süre")));

        // Mixed selection with folder: size omitted, total duration still shown
        let (mixed, mixed_dur) = format_selection_status(
            50,
            4_509_715_660,
            true,
            Some(SelectionDuration { total_100ns: total_1h24m15s, counted: 49, total_media: 49, loading: false }),
        );
        assert!(mixed_dur);
        let mixed_parts: Vec<&str> = mixed.split(" · ").collect();
        assert_eq!(mixed_parts.len(), 2, "expected size omitted when has_dir is true: {mixed}");
        assert!(mixed_parts[0].contains("50"), "expected item count in {mixed}");
        assert_eq!(mixed_parts[1], format!("{} 1:24:15", t!("Toplam süre")));

        // Loading state appends "…" plus live "(counted/total)" progress for multi-clip selections
        let (loading_text, loading_dur) = format_selection_status(
            3,
            10 * 1024 * 1024,
            false,
            Some(SelectionDuration { total_100ns: 45 * 10_000_000, counted: 1, total_media: 3, loading: true }),
        );
        assert!(loading_dur);
        let loading_parts: Vec<&str> = loading_text.split(" · ").collect();
        assert_eq!(loading_parts.len(), 3, "expected count, size, and loading duration: {loading_text}");
        assert_eq!(loading_parts[2], format!("{} 0:45… (1/3)", t!("Toplam süre")));

        // Single-clip loading state appends "…" without redundant "(1/1)"
        let (single_loading, single_loading_dur) = format_selection_status(
            1,
            10 * 1024 * 1024,
            false,
            Some(SelectionDuration { total_100ns: 45 * 10_000_000, counted: 1, total_media: 1, loading: true }),
        );
        assert!(single_loading_dur);
        let single_loading_parts: Vec<&str> = single_loading.split(" · ").collect();
        assert_eq!(single_loading_parts[2], format!("{} 0:45…", t!("Süre")));

        // Non-media / disabled (`None`): no duration shown
        let (plain, plain_dur) = format_selection_status(4, 2048, false, None);
        assert!(!plain_dur);
        let plain_parts: Vec<&str> = plain.split(" · ").collect();
        assert_eq!(plain_parts.len(), 2, "expected count and size only: {plain}");
        assert!(plain_parts[0].contains('4'), "expected item count in {plain}");

        // Zero duration (`total_100ns == 0`): duration omitted even if loading
        let (zero, zero_dur) = format_selection_status(
            2,
            0,
            true,
            Some(SelectionDuration { total_100ns: 0, counted: 0, total_media: 1, loading: true }),
        );
        assert!(!zero_dur);
        assert!(!zero.contains(" · "), "expected count only when no size and zero duration: {zero}");
    }
}

#[cfg(test)]
mod launch_tests {
    use super::{SELECT_PREFIX, parse_launch};

    #[test]
    fn configured_this_pc_is_a_shell_folder_for_a_new_or_background_window() {
        let settings = crate::settings::Settings {
            startup: crate::settings::StartupPref::Pages,
            startup_pages: vec!["shell:MyComputerFolder".into()],
            ..Default::default()
        };
        let expected = rf_core::Location::this_pc();
        assert_eq!(super::parse_location(&settings.startup_pages[0]), Some(expected.clone()));
        assert_eq!(super::untargeted_launch_tab(&settings), expected);
        assert_eq!(parse_launch("shell:MyComputerFolder").0, expected);
    }

    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    #[cfg(windows)]
    fn selecting_a_drive_names_its_row_even_when_this_pc_opens_home() {
        let msg = format!(r"{SELECT_PREFIX}D:\");
        assert_eq!(parse_launch(&msg), (Location::this_pc(), Some(r"D:\".into())));
        assert!(!super::names_no_folder_for(&msg, true));
        assert_eq!(super::selection_for(std::path::Path::new(r"\\server\share")), None);
        assert_eq!(parse_launch(&format!(r"{SELECT_PREFIX}D:\snips\")), (Location::Path(r"D:\".into()), Some("snips".into())));
    }

    #[test]
    fn select_messages() {
        let (loc, sel) = parse_launch(&format!(r"{SELECT_PREFIX}C:\Klasör\rapor ü.txt"));
        assert_eq!(loc, Location::Path(PathBuf::from(r"C:\Klasör")));
        assert_eq!(sel.as_deref(), Some("rapor ü.txt"));
        assert_eq!(parse_launch(r"C:\Windows"), (Location::Path(PathBuf::from(r"C:\Windows")), None));
        assert_eq!(parse_launch("  "), (Location::Home, None));
        // a phone's folder named by its parsing name (the Status Center's "Open destination"): a shell place, never a disk path
        let phone = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#vid_04e8\SID-{10001,,242114080768}";
        assert_eq!(parse_launch(phone).0, Location::Shell { parsing: phone.into(), name: String::new() });
        assert_eq!(parse_launch(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}").0, Location::this_pc());
    }

    #[test]
    fn empty_launch_restores_session_only_when_no_browser_window_is_open() {
        use super::{WindowStart, launch_window_start};
        let prefs = crate::settings::Settings::default();
        assert_eq!(launch_window_start("", false, Location::Home, &prefs), WindowStart::Default);
        assert_eq!(launch_window_start("  ", false, Location::Home, &prefs), WindowStart::Default);
        assert_eq!(launch_window_start("", true, Location::Home, &prefs), WindowStart::At(Location::Home));
    }

    #[test]
    fn win_e_reopening_from_background_keeps_the_saved_session_and_opens_this_pc() {
        use super::{WIN_E_ARG, WIN_E_PLACE, WindowStart, launch_window_start};
        use crate::settings::{Settings, StartupPref};

        let (_, select) = parse_launch(WIN_E_ARG);
        assert_eq!(select, None);
        let target = Location::from_shell_name(WIN_E_PLACE).unwrap();
        let mut prefs = Settings::default();
        prefs.run_in_background = true;
        prefs.session_tabs.push(r"C:\Saved".into());
        assert_eq!(launch_window_start(WIN_E_ARG, false, target.clone(), &prefs), WindowStart::RestoreAndAdd(target.clone()));
        assert_eq!(launch_window_start(WIN_E_ARG, true, target.clone(), &prefs), WindowStart::At(target.clone()));
        // This PC clicked by its own name (issue 3333): the same place Win+E asks for, so the saved tabs come
        // back with it in front, by the shell name and by the desktop pipe line alike
        assert_eq!(launch_window_start(WIN_E_PLACE, false, target.clone(), &prefs), WindowStart::RestoreAndAdd(target.clone()));
        let pipe = format!("{}::{{20d04fe0-3aea-1069-a2d8-08002b30309d}}", super::SHELL_PREFIX);
        assert_eq!(launch_window_start(&pipe, false, parse_launch(&pipe).0, &prefs), WindowStart::RestoreAndAdd(target.clone()));
        assert_eq!(launch_window_start(WIN_E_PLACE, true, target.clone(), &prefs), WindowStart::At(target.clone()));
        let docs = Location::Path(PathBuf::from(r"C:\Docs"));
        assert_eq!(launch_window_start(r"C:\Docs", false, docs.clone(), &prefs), WindowStart::At(docs));

        prefs.startup = StartupPref::Pages;
        assert_eq!(launch_window_start(WIN_E_ARG, false, target.clone(), &prefs), WindowStart::At(target.clone()));
        prefs.startup = StartupPref::Continue;
        prefs.run_in_background = false;
        assert_eq!(launch_window_start(WIN_E_ARG, false, target.clone(), &prefs), WindowStart::At(target.clone()));
        prefs.run_in_background = true;
        prefs.session_tabs.clear();
        assert_eq!(launch_window_start(WIN_E_ARG, false, target.clone(), &prefs), WindowStart::At(target));
    }

    #[test]
    fn win_e_opens_where_file_explorer_is_set_to_open() {
        use super::{WIN_E_ARG, WIN_E_PLACE, win_e_place, win_e_place_for};

        assert_eq!(Location::from_shell_name(win_e_place_for(Some(2))), Some(Location::Home));
        let this_pc = Location::from_shell_name(WIN_E_PLACE);
        assert_eq!(Location::from_shell_name(win_e_place_for(Some(1))), this_pc);
        assert_eq!(Location::from_shell_name(win_e_place_for(None)), this_pc, "no value: This PC, as before");
        assert_eq!(Location::from_shell_name(win_e_place_for(Some(3))), this_pc, "Downloads and other values are not followed");
        // the launch message and a fresh start read the same setting
        assert_eq!(Some(parse_launch(WIN_E_ARG).0), Location::from_shell_name(win_e_place()));
    }

    /// Issue 20: a window split in two panes at different folders came back with one pane. The second pane of a tab is kept with its
    /// own place and with whether it had the focus, and comes back for the tab it belonged to.
    #[test]
    fn the_second_pane_of_a_split_tab_comes_back_at_its_own_folder() {
        use super::{panes_to_restore, session_key, session_record};
        use crate::settings::SessionPane;
        let p = |s: &str| Location::Path(PathBuf::from(s));
        let tabs = vec![(p(r"C:\Work"), Some((p(r"D:\Backup"), true))), (p(r"C:\Users"), None), (Location::Home, Some((Location::RecycleBin, false)))];
        let (left, panes) = session_record(&tabs);
        assert_eq!(left, [r"C:\Work", r"C:\Users", ""]);
        assert_eq!(
            panes,
            [SessionPane { tab: 0, location: r"D:\Backup".into(), active: true }, SessionPane { tab: 2, location: "shell:RecycleBinFolder".into(), active: false }]
        );
        assert_eq!(panes_to_restore(&panes, 3), [(0, p(r"D:\Backup"), true), (2, Location::RecycleBin, false)]);
        // fewer tabs came back than the record knows (a tab's folder is gone, the list was edited): no pane for a tab that is not there
        assert_eq!(panes_to_restore(&panes, 2), [(0, p(r"D:\Backup"), true)]);
        // two entries for one tab: the first counts
        let twice = [SessionPane { tab: 1, location: r"C:\a".into(), active: false }, SessionPane { tab: 1, location: r"C:\b".into(), active: true }];
        assert_eq!(panes_to_restore(&twice, 2), [(1, p(r"C:\a"), false)]);
        assert!(panes_to_restore(&[], 4).is_empty(), "a session from before this, or one with no split tab");
        // the record is written again when a pane goes somewhere else or is opened or closed, not when only the focus moves
        let moved = session_record(&[(p(r"C:\Work"), Some((p(r"E:\"), true)))]);
        let focus = session_record(&[(p(r"C:\Work"), Some((p(r"D:\Backup"), false)))]);
        let one = session_record(&[(p(r"C:\Work"), Some((p(r"D:\Backup"), true)))]);
        let closed = session_record(&[(p(r"C:\Work"), None)]);
        assert_ne!(session_key(&one.0, &one.1, &[]), session_key(&moved.0, &moved.1, &[]));
        assert_ne!(session_key(&one.0, &one.1, &[]), session_key(&closed.0, &closed.1, &[]));
        assert_eq!(session_key(&one.0, &one.1, &[]), session_key(&focus.0, &focus.1, &[]));
    }

    #[test]
    fn session_tabs_come_back_as_they_were() {
        let phone = Location::Shell {
            parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#vid_04e8&pid_6860#r58n#{6ac27878-a6fa-4155-ba85-f98f491d4f33}".into(),
            name: "Galaxy S24".into(),
        };
        for loc in [Location::Path(PathBuf::from(r"C:\Kullanıcılar\Özer")), Location::RecycleBin, Location::Downloads, Location::Settings, phone] {
            assert_eq!(parse_launch(&super::session_text(&loc)).0, loc);
        }
        // places a session can't keep come back as Home
        assert_eq!(super::session_text(&Location::Tag(3)), "");
    }

    #[test]
    fn a_new_window_at_home_opens_the_folder_chosen_for_new_tabs() {
        use super::{WIN_E_ARG, WIN_E_PLACE, WindowStart, launch_window_start, startup_folder};
        use crate::settings::{NewTabOpens, Settings, StartupPref};

        let dir = std::env::temp_dir().join(format!("rf-startup-folder-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let mut prefs = Settings::default();
        prefs.startup = StartupPref::NewTab;
        prefs.new_tab_opens = NewTabOpens::Folder;
        prefs.new_tab_folder = dir.to_string_lossy().into_owned();
        assert_eq!(startup_folder(&prefs), Some(dir.clone()));
        assert_eq!(super::forwarded_launch(WIN_E_ARG, &prefs), (Location::Path(dir.clone()), None));
        assert_eq!(super::win_e_folder(WIN_E_PLACE, &prefs), None);
        assert_eq!(super::win_e_folder(r"C:\Docs", &prefs), None);

        let home_clsid = "shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}";
        assert_eq!(launch_window_start("", false, Location::Home, &prefs), WindowStart::Default);
        assert_eq!(launch_window_start("", true, Location::Home, &prefs), WindowStart::Default);
        assert_eq!(launch_window_start(home_clsid, false, Location::Home, &prefs), WindowStart::Default);
        assert_eq!(launch_window_start(home_clsid, true, Location::Home, &prefs), WindowStart::Default);

        let this_pc = Location::from_shell_name(WIN_E_PLACE).unwrap();
        assert_eq!(launch_window_start(WIN_E_ARG, false, this_pc.clone(), &prefs), WindowStart::At(this_pc.clone()));
        assert_eq!(launch_window_start(WIN_E_ARG, true, this_pc.clone(), &prefs), WindowStart::At(this_pc.clone()));
        assert_eq!(launch_window_start(WIN_E_PLACE, false, this_pc.clone(), &prefs), WindowStart::At(this_pc.clone()));
        assert_eq!(launch_window_start(WIN_E_PLACE, true, this_pc.clone(), &prefs), WindowStart::At(this_pc));

        let docs = Location::Path(PathBuf::from(r"C:\Docs"));
        assert_eq!(launch_window_start(r"C:\Docs", false, docs.clone(), &prefs), WindowStart::At(docs.clone()));
        assert_eq!(launch_window_start(r"C:\Docs", true, docs.clone(), &prefs), WindowStart::At(docs));

        prefs.new_tab_folder = r"\\nonexistent-server\share".into();
        assert_eq!(startup_folder(&prefs), None);
        assert_eq!(super::win_e_folder(WIN_E_ARG, &prefs), None);

        prefs.new_tab_folder = dir.join("does-not-exist").to_string_lossy().into_owned();
        assert_eq!(startup_folder(&prefs), None);
        assert_eq!(super::win_e_folder(WIN_E_ARG, &prefs), None);

        prefs.new_tab_folder = dir.to_string_lossy().into_owned();
        prefs.startup = StartupPref::Continue;
        assert_eq!(startup_folder(&prefs), None);
        assert_eq!(super::win_e_folder(WIN_E_ARG, &prefs), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod rail_peek_tests {
    use super::{RAIL_W, rail_peek_bg_color, rail_peek_color_matches, rail_peek_overlap, rail_peek_width};
    use gpui::Hsla;

    /// The sidebar that comes out of the rail: from the rail's own width to the full one, a little past it while the spring swings,
    /// and never narrower than the rail.
    #[test]
    fn the_sidebar_comes_out_of_the_rail_and_is_never_narrower_than_it() {
        assert_eq!(rail_peek_width(240.0, 0.0), RAIL_W);
        assert_eq!(rail_peek_width(240.0, 1.0), 240.0);
        assert!(rail_peek_width(240.0, 1.05) > 240.0, "the swing past its place");
        assert_eq!(rail_peek_width(240.0, -0.2), RAIL_W);
        assert!(rail_peek_width(240.0, 0.5) > RAIL_W && rail_peek_width(240.0, 0.5) < 240.0);
    }

    #[test]
    fn sampled_rail_color_must_match_theme_polarity() {
        let dark_mica = Hsla::from(gpui::rgb(0x202228));
        let light_app = Hsla::from(gpui::rgb(0xf3f3f3));
        let mid_grey = Hsla::from(gpui::rgb(0x808080));

        assert!(rail_peek_color_matches(dark_mica, true));
        assert!(!rail_peek_color_matches(light_app, true));
        assert!(!rail_peek_color_matches(mid_grey, true));

        assert!(rail_peek_color_matches(light_app, false));
        assert!(!rail_peek_color_matches(dark_mica, false));
        assert!(!rail_peek_color_matches(mid_grey, false));
    }

    #[test]
    fn rail_peek_uses_glass_wash_over_hyperglass_and_opaque_over_other_backdrops() {
        let mut content_bg: gpui::Hsla = gpui::rgb(0x141414).into();
        content_bg.a = 0.22;
        let sampled: gpui::Hsla = gpui::rgb(0x2A3B4C).into();

        // Over HyperGlass: keeps content_bg's translucent surface wash even if a stale sampled color was present.
        assert_eq!(rail_peek_bg_color(true, None, content_bg), content_bg);
        assert_eq!(rail_peek_bg_color(true, Some(sampled), content_bg), content_bg);

        // Over Mica / Solid: uses the sampled rail color when available, or opaque content_bg otherwise.
        assert_eq!(rail_peek_bg_color(false, Some(sampled), content_bg), sampled);
        let fallback = rail_peek_bg_color(false, None, content_bg);
        assert_eq!(fallback.a, 1.0);
        assert_eq!(fallback.h, content_bg.h);
        assert_eq!(fallback.s, content_bg.s);
        assert_eq!(fallback.l, content_bg.l);
    }

    #[test]
    fn rail_peek_overlap_matches_extension_beyond_rail() {
        assert_eq!(rail_peek_overlap(240.0, 0.0), 0.0);
        assert_eq!(rail_peek_overlap(240.0, -0.2), 0.0);
        assert_eq!(rail_peek_overlap(240.0, 1.0), 240.0 - RAIL_W);
        assert_eq!(rail_peek_overlap(240.0, 0.5), rail_peek_width(240.0, 0.5) - RAIL_W);
    }
}

/// The stops of Tab in a window, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Address,
    Tree,
    List,
    /// The Open / Save dialog's name box, only in a window that is one.
    Name,
}

/// The pane after `here` (`forward`) or before it, round; the tree is skipped when it is not on screen, and the name box when the
/// window is not the Open / Save dialog.
fn next_pane(here: Pane, forward: bool, tree: bool, picker: bool) -> Pane {
    let order: Vec<Pane> = [Pane::Address, Pane::Tree, Pane::List, Pane::Name]
        .into_iter()
        .filter(|p| (*p != Pane::Tree || tree) && (*p != Pane::Name || picker))
        .collect();
    let i = order.iter().position(|p| *p == here).unwrap_or(order.len() - 1);
    let n = order.len();
    order[if forward { (i + 1) % n } else { (i + n - 1) % n }]
}

#[cfg(test)]
mod pane_tests {
    use super::{Pane, next_pane};

    #[test]
    fn tab_goes_round_the_address_bar_the_tree_and_the_list() {
        assert_eq!(next_pane(Pane::List, true, true, false), Pane::Address);
        assert_eq!(next_pane(Pane::Address, true, true, false), Pane::Tree);
        assert_eq!(next_pane(Pane::Tree, true, true, false), Pane::List);
        assert_eq!(next_pane(Pane::List, false, true, false), Pane::Tree);
        assert_eq!(next_pane(Pane::Address, false, true, false), Pane::List);
        assert_eq!(next_pane(Pane::Address, true, false, false), Pane::List, "no tree on screen: it is skipped");
        assert_eq!(next_pane(Pane::List, false, false, false), Pane::Address);
    }

    /// The Open / Save dialog: from the list Tab goes to the name box, as in Windows' own dialog, and Shift+Tab from the box back to
    /// the list.
    #[test]
    fn in_the_dialog_tab_from_the_list_reaches_the_name_box() {
        assert_eq!(next_pane(Pane::List, true, true, true), Pane::Name);
        assert_eq!(next_pane(Pane::List, true, false, true), Pane::Name);
        assert_eq!(next_pane(Pane::Name, false, true, true), Pane::List);
        assert_eq!(next_pane(Pane::Name, true, false, true), Pane::Address, "the box is the last stop: it goes round");
        assert_eq!(next_pane(Pane::Address, false, true, true), Pane::Name);
    }
}

#[cfg(test)]
mod sidebar_width_tests {
    use super::{VTAB_COLLAPSED_W, main_sidebar_visible, vertical_tabs_layout};
    use rf_core::previewpane::LIST_MIN_W;

    #[test]
    fn narrow_main_window_hides_sidebar_and_restores_it_when_widened() {
        let saved_sidebar_width = 232.;
        let minimum_test_width = 320.;

        assert!(!main_sidebar_visible(true, false, minimum_test_width, saved_sidebar_width, 0.));
        assert!(main_sidebar_visible(true, false, saved_sidebar_width + LIST_MIN_W, saved_sidebar_width, 0.));
        assert!(!main_sidebar_visible(true, false, saved_sidebar_width + LIST_MIN_W, saved_sidebar_width, VTAB_COLLAPSED_W));
        assert!(main_sidebar_visible(
            true,
            false,
            saved_sidebar_width + VTAB_COLLAPSED_W + LIST_MIN_W,
            saved_sidebar_width,
            VTAB_COLLAPSED_W,
        ));
    }

    #[test]
    fn compact_mode_keeps_the_sidebar_hidden_at_wide_sizes() {
        let saved_sidebar_width = 232.;
        let expanded_width = saved_sidebar_width + LIST_MIN_W;

        assert!(!main_sidebar_visible(true, true, expanded_width, saved_sidebar_width, 0.));
    }

    #[test]
    fn vertical_tabs_auto_collapse_in_narrow_snap_windows_and_restore_when_widened() {
        assert_eq!(vertical_tabs_layout(360., false, 320.), (VTAB_COLLAPSED_W, true, false));
        assert_eq!(vertical_tabs_layout(200., false, 320.), (VTAB_COLLAPSED_W, true, false));
        assert_eq!(vertical_tabs_layout(200., false, 200. + LIST_MIN_W), (200., false, true));
        assert_eq!(vertical_tabs_layout(200., true, 200. + LIST_MIN_W), (VTAB_COLLAPSED_W, true, true));
    }
}

#[cfg(test)]
mod responsive_chrome_tests {
    use super::{
        CONTENT_BORDER_W, CONTENT_CARD_RIGHT_MARGIN_W, NARROW_PREVIEW_LIST_MIN_W, SESSION_LABEL_MAX_W, SHELF_MIN_W,
        SHELF_W, STATUS_CENTER_BUTTON_W, TAB_MIN_W, TITLEBAR_LEAD, TITLEBAR_NEW_TAB_SIZE, TITLEBAR_WINDOW_BUTTONS_W, VTAB_COLLAPSED_W,
        docked_right_preview_width, normal_narrow_preview_fits, session_label_max_width, session_text_width, shelf_width,
        should_scroll_active_tab, titlebar_content_width, titlebar_session_label_max_width, titlebar_tabs_width, toolbar_chrome,
    };

    #[test]
    fn shelf_leaves_the_minimum_list_width_and_returns_when_the_window_expands() {
        let content_row_at_320 = 320. - 8. - CONTENT_BORDER_W - CONTENT_CARD_RIGHT_MARGIN_W - CONTENT_BORDER_W;
        let content_row_at_min_shelf = 558. - 8. - CONTENT_BORDER_W - CONTENT_CARD_RIGHT_MARGIN_W - CONTENT_BORDER_W;
        let content_row_at_full_shelf = 658. - 8. - CONTENT_BORDER_W - CONTENT_CARD_RIGHT_MARGIN_W - CONTENT_BORDER_W;

        assert_eq!(shelf_width(true, content_row_at_320, 0.), None);
        assert_eq!(shelf_width(true, content_row_at_min_shelf, 0.), Some(SHELF_MIN_W));
        assert_eq!(shelf_width(true, content_row_at_full_shelf, 0.), Some(SHELF_W));
        assert_eq!(shelf_width(false, content_row_at_full_shelf, 0.), None);
    }

    #[test]
    fn shelf_accounts_for_docked_and_floating_narrow_preview_modes() {
        assert_eq!(shelf_width(true, 640., 100.), Some(SHELF_MIN_W));
        assert_eq!(shelf_width(true, 639., 100.), None);
        assert_eq!(docked_right_preview_width(true, false, true, false, 300., 560.), 0.);
        assert_eq!(shelf_width(true, 560., docked_right_preview_width(true, false, true, false, 300., 560.)), Some(180.));
        assert!(normal_narrow_preview_fits(false, false, 560.));
        let forced_preview_w = docked_right_preview_width(true, false, false, true, 300., 560.);
        assert_eq!(forced_preview_w, 300.);
        assert!(560. - forced_preview_w >= NARROW_PREVIEW_LIST_MIN_W);
        assert_eq!(shelf_width(true, 560., forced_preview_w), None);
        let narrow_row_at_320_vtabs = 320. - VTAB_COLLAPSED_W - 2. * CONTENT_BORDER_W - CONTENT_CARD_RIGHT_MARGIN_W;
        assert!(!normal_narrow_preview_fits(false, false, narrow_row_at_320_vtabs));
        assert_eq!(docked_right_preview_width(false, false, false, false, 300., narrow_row_at_320_vtabs), 0.);
    }

    #[test]
    fn a_saved_preview_width_wider_than_the_window_is_clamped_to_the_room() {
        // issue 4479: the saved width came from a wider window
        assert_eq!(docked_right_preview_width(true, false, false, false, 1152., 1267.), 887.);
        assert_eq!(docked_right_preview_width(true, false, false, false, 300., 1000.), 300.);
    }

    #[test]
    fn toolbar_fits_at_320_with_vertical_tabs_and_explorer_theme() {
        for explorer_look in [false, true] {
            for has_settings in [false, true] {
                for vtab_w in [0., VTAB_COLLAPSED_W] {
                    let available = 320. - vtab_w;
                    let chrome = toolbar_chrome(available, explorer_look, has_settings);
                    assert_eq!(chrome.mode_button_px, gpui::px(24.));
                    let nav_count = 4. + if has_settings { 1. } else { 0. };
                    let gap_count = nav_count + 1.;
                    let outer = 2. * chrome.pad_x_px
                        + nav_count * chrome.nav_button_px
                        + STATUS_CENTER_BUTTON_W
                        + gap_count * chrome.gap_px
                        + 2. * chrome.omnibar_margin_x_px;
                    let omnibar_room = available - outer;
                    assert!(omnibar_room >= 92., "omnibar room {omnibar_room} at available={available}");
                    assert!(omnibar_room >= chrome.omnibar_min_w_px);
                }
                let wide = toolbar_chrome(700., explorer_look, has_settings);
                assert!(!wide.compact);
                assert_eq!(wide.nav_button_px, 32.);
                assert_eq!(wide.mode_button_px, gpui::px(28.));
                assert_eq!(wide.omnibar_min_w_px, 160.);
            }
        }
    }

    #[test]
    fn narrower_tab_strip_scrolls_the_same_active_tab_and_widening_keeps_manual_position() {
        assert!(should_scroll_active_tab(Some(2), 2, 112., 72.));
        assert!(!should_scroll_active_tab(Some(2), 2, 72., 112.));
        assert!(!should_scroll_active_tab(Some(2), 2, 72., 72.));
        assert!(should_scroll_active_tab(Some(1), 2, 72., 72.));
    }

    #[test]
    fn long_session_label_keeps_the_plus_and_minimum_tab_viewport_at_320_pixels() {
        let label_max_width = session_label_max_width(320., 4.);
        assert_eq!(label_max_width, 30.);
        assert_eq!(session_label_max_width(1000., 4.), SESSION_LABEL_MAX_W);
        assert_eq!(titlebar_tabs_width(320., Some(label_max_width), 4.), TAB_MIN_W);
        assert_eq!(titlebar_content_width(320., VTAB_COLLAPSED_W), 320. - VTAB_COLLAPSED_W - TITLEBAR_WINDOW_BUTTONS_W);
        assert_eq!(
            titlebar_session_label_max_width(320., VTAB_COLLAPSED_W, true, 4.),
            320. - VTAB_COLLAPSED_W - TITLEBAR_WINDOW_BUTTONS_W - TITLEBAR_LEAD - 4.,
        );
    }

    #[test]
    fn titlebar_tab_width_accounts_for_the_new_tab_button_with_its_padding() {
        for margin in [3., 4., 6.] {
            let tabs = titlebar_tabs_width(1000., None, margin);
            assert_eq!(tabs + TITLEBAR_LEAD + TITLEBAR_NEW_TAB_SIZE + margin + TITLEBAR_WINDOW_BUTTONS_W, 1000.);
        }
    }

    #[test]
    fn two_equal_tabs_and_a_measured_session_label_fit_at_both_text_sizes() {
        for (margin, padding, gap, expected_label) in [(4., 8., 6., 117.), (5., 10., 7.5, 122.5)] {
            let label = super::session_label_natural_width(80., padding, gap);
            assert_eq!(label, expected_label);
            let strip = titlebar_tabs_width(600., Some(label), margin);
            let tabs = 2. * (super::equal_tab_width(strip, 2, margin) + margin);
            assert_eq!(tabs + margin + label + TITLEBAR_LEAD + margin + TITLEBAR_NEW_TAB_SIZE + TITLEBAR_WINDOW_BUTTONS_W, 600.);
        }
    }

    #[test]
    fn session_text_is_measured_only_when_shaping_inputs_change() {
        use gpui::{font, px, FontWeight};
        let regular = font("Segoe UI");
        let mut bold = regular.clone();
        bold.weight = FontWeight::BOLD;
        let mut cached = None;
        let mut measurements = 0;
        for (name, font, size, expected) in [
            ("One", &regular, 12., 1), ("One", &regular, 12., 1), ("Two", &regular, 12., 2),
            ("Two", &regular, 14., 3), ("Two", &bold, 14., 4), ("Two", &bold, 14., 4),
        ] {
            let width = session_text_width(&mut cached, name, font, px(size), || {
                measurements += 1;
                measurements as f32
            });
            assert_eq!(width, expected as f32);
        }
        assert_eq!(measurements, 4);
    }
}

/// A stop of Tab's round (Settings → "tab_focus_cycle").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ring {
    Tabs,
    Tree,
    /// The sidebar's places, when it shows no folder tree.
    Places,
    Left,
    Right,
}

/// The stop after `here` (`forward`) or before it, round: the tab bar, the sidebar (its folder tree, or its places when the tree is
/// not shown), the left pane, the right pane. The tab bar is skipped while the tabs stand in the column at the left (`tabs`), the
/// tree when it is not shown, the places when the sidebar is closed (`places`), the right pane in a tab that is not split.
fn next_ring(here: Ring, forward: bool, tabs: bool, tree: bool, places: bool, dual: bool) -> Ring {
    let order: Vec<Ring> = [Ring::Tabs, Ring::Tree, Ring::Places, Ring::Left, Ring::Right]
        .into_iter()
        .filter(|r| match r {
            Ring::Tabs => tabs,
            Ring::Tree => tree,
            Ring::Places => places && !tree,
            Ring::Left => true,
            Ring::Right => dual,
        })
        .collect();
    let n = order.len();
    // (a stop no longer there, a pane closed meanwhile, counts as the list)
    let i = order.iter().position(|r| *r == here).or_else(|| order.iter().position(|r| *r == Ring::Left)).unwrap_or(0);
    order[if forward { (i + 1) % n } else { (i + n - 1) % n }]
}

/// Where the sidebar's ring goes from `cursor` over `n` places for `key`: Up and Down stop at the ends (as Explorer's navigation pane
/// does), Home and End go there; `None`: not a key that moves it.
fn sidebar_step(cursor: usize, n: usize, key: &str) -> Option<usize> {
    let last = n.checked_sub(1)?;
    let cursor = cursor.min(last);
    Some(match key {
        "up" => cursor.saturating_sub(1),
        "down" => (cursor + 1).min(last),
        "home" => 0,
        "end" => last,
        _ => return None,
    })
}

/// Where the tab bar's ring goes from `cursor` over `n` tabs for `key`, round at the ends; `None`: not a key that moves it.
fn tabbar_step(cursor: usize, n: usize, key: &str) -> Option<usize> {
    let last = n.checked_sub(1)?;
    let cursor = cursor.min(last);
    Some(match key {
        "left" => if cursor == 0 { last } else { cursor - 1 },
        "right" => if cursor == last { 0 } else { cursor + 1 },
        "home" => 0,
        "end" => last,
        _ => return None,
    })
}

#[cfg(test)]
mod ring_tests {
    use super::{Ring, next_ring, sidebar_step, tabbar_step};

    #[test]
    fn tab_goes_round_the_tab_bar_the_tree_and_both_panes() {
        let fwd = |r| next_ring(r, true, true, true, true, true);
        assert_eq!(fwd(Ring::Tabs), Ring::Tree);
        assert_eq!(fwd(Ring::Tree), Ring::Left);
        assert_eq!(fwd(Ring::Left), Ring::Right);
        assert_eq!(fwd(Ring::Right), Ring::Tabs);
        assert_eq!(next_ring(Ring::Tabs, false, true, true, true, true), Ring::Right, "Shift+Tab goes the other way");
        // what is not there is skipped: no sidebar, no second pane, the tabs in the column at the left
        assert_eq!(next_ring(Ring::Tabs, true, true, false, false, false), Ring::Left);
        assert_eq!(next_ring(Ring::Left, true, true, false, false, false), Ring::Tabs);
        assert_eq!(next_ring(Ring::Left, true, false, false, false, false), Ring::Left, "the list alone: Tab stays there");
        assert_eq!(next_ring(Ring::Right, true, true, true, true, false), Ring::Tabs, "a pane closed meanwhile: on from where it was");
    }

    #[test]
    fn with_the_tree_off_the_sidebars_places_are_the_stop() {
        let fwd = |r| next_ring(r, true, true, false, true, true);
        assert_eq!(fwd(Ring::Tabs), Ring::Places);
        assert_eq!(fwd(Ring::Places), Ring::Left);
        assert_eq!(next_ring(Ring::Left, false, true, false, true, true), Ring::Places, "Shift+Tab from the list");
        // the tree shown: it is the sidebar's stop, not the places
        assert_eq!(next_ring(Ring::Tabs, true, true, true, true, false), Ring::Tree);
        // Up and Down stop at the ends, Home and End go there
        assert_eq!(sidebar_step(0, 5, "up"), Some(0));
        assert_eq!(sidebar_step(0, 5, "down"), Some(1));
        assert_eq!(sidebar_step(4, 5, "down"), Some(4));
        assert_eq!(sidebar_step(2, 5, "home"), Some(0));
        assert_eq!(sidebar_step(2, 5, "end"), Some(4));
        assert_eq!(sidebar_step(9, 5, "up"), Some(3), "a row past the last one (the sidebar got shorter) starts from the last");
        assert_eq!(sidebar_step(0, 0, "down"), None);
        assert_eq!(sidebar_step(0, 5, "left"), None);
    }

    #[test]
    fn the_tab_bars_ring_moves_round_the_tabs() {
        assert_eq!(tabbar_step(1, 4, "left"), Some(0));
        assert_eq!(tabbar_step(0, 4, "left"), Some(3));
        assert_eq!(tabbar_step(3, 4, "right"), Some(0));
        assert_eq!(tabbar_step(2, 4, "home"), Some(0));
        assert_eq!(tabbar_step(0, 4, "end"), Some(3));
        assert_eq!(tabbar_step(9, 4, "left"), Some(2), "a ring past the last tab (one closed) starts from the last");
        assert_eq!(tabbar_step(0, 4, "up"), None);
        assert_eq!(tabbar_step(0, 0, "right"), None);
    }
}

/// A drive's used and total space as the sidebar says it under the drive's bar: "238 GB / 500 GB".
fn drive_space_text(total: u64, free: u64, free_of_total: bool) -> String {
    if free_of_total {
        // (worded as Home's drive cards word it)
        return format!("{} {} / {}", rf_core::format::size(free), t!("boş"), rf_core::format::size(total));
    }
    format!("{} / {}", rf_core::format::size(total.saturating_sub(free)), rf_core::format::size(total))
}

/// The cloud and WSL places that are not hidden one by one (`Settings::hidden_places`, paths compared without regard to case).
pub(crate) fn visible_places(places: Vec<crate::places::Pinned>, hidden: &[String]) -> Vec<crate::places::Pinned> {
    places.into_iter().filter(|c| !hidden.iter().any(|h| c.path.as_os_str().eq_ignore_ascii_case(std::ffi::OsStr::new(h)))).collect()
}

#[cfg(test)]
mod pinned_tab_tests {
    use super::{beside_slot, drag_destination, marks_to_restore, others_to_close, pin_destination, side_to_close, tab_marks};
    use crate::settings::{SessionTabMark, Settings};

    /// Applies what `set_tab_pinned` does to a list of flags (the tab at `ix` moves to its destination with the flag flipped).
    fn flip(flags: &[bool], ix: usize) -> Vec<bool> {
        let to = pin_destination(flags, ix);
        let mut v = flags.to_vec();
        let was = v.remove(ix);
        v.insert(to, !was);
        v
    }

    #[test]
    fn pinning_a_tab_puts_it_behind_the_other_pinned_ones() {
        assert_eq!(pin_destination(&[true, true, false, false, false], 3), 2);
        assert_eq!(flip(&[true, true, false, false, false], 3), vec![true, true, true, false, false]);
        assert_eq!(pin_destination(&[false, false, false], 2), 0, "the first pinned tab goes to the left end");
        assert_eq!(pin_destination(&[false, false, false], 0), 0);
    }

    #[test]
    fn unpinning_a_tab_puts_it_in_front_of_the_unpinned_ones() {
        assert_eq!(pin_destination(&[true, true, true, false], 0), 2);
        assert_eq!(flip(&[true, true, true, false], 0), vec![true, true, false, false]);
        assert_eq!(pin_destination(&[true, false, false], 0), 0);
    }

    #[test]
    fn a_dragged_tab_cannot_cross_the_pinned_line() {
        let f = [true, true, false, false, false];
        assert_eq!(drag_destination(&f, 3, 0), 2, "an unpinned tab dropped among pinned ones lands in front of the unpinned");
        assert_eq!(drag_destination(&f, 3, 4), 4);
        assert_eq!(drag_destination(&f, 0, 4), 1, "a pinned tab stays among the pinned");
        assert_eq!(drag_destination(&f, 1, 0), 0);
        assert_eq!(drag_destination(&[false, false, false], 0, 2), 2, "no pinned tab, no limit");
    }

    #[test]
    fn a_tab_opened_beside_the_current_one_keeps_the_order_it_was_opened_in() {
        let none = [None::<u32>; 4];
        assert_eq!(beside_slot(&[false; 4], &none, 1, &7), 2);
        assert_eq!(beside_slot(&[false; 4], &none, 3, &7), 4, "the last tab: at the end");
        // two opened from tab 7 (at 1) and not looked at yet: the third goes after them
        assert_eq!(beside_slot(&[false; 5], &[None, None, Some(7), Some(7), None], 1, &7), 4);
        assert_eq!(beside_slot(&[false; 5], &[None, None, None, Some(7), None], 1, &7), 2, "the first one was looked at");
        assert_eq!(beside_slot(&[false; 4], &[None, None, Some(8), None], 1, &7), 2, "opened from another tab");
        assert_eq!(beside_slot(&[true, true, true, false], &none, 0, &7), 3, "after the pinned tabs");
        assert_eq!(beside_slot(&[true, true, false, false], &[None, None, Some(7), None], 0, &7), 3);
    }

    #[test]
    fn close_others_and_close_to_the_side_leave_pinned_tabs() {
        let f = [true, false, false, true, false];
        assert_eq!(others_to_close(&f, 2), vec![1, 4]);
        assert_eq!(others_to_close(&f, 0), vec![1, 2, 4]);
        assert_eq!(side_to_close(&f, 1, true), vec![2, 4]);
        assert_eq!(side_to_close(&f, 4, false), vec![1, 2]);
        assert!(side_to_close(&[true, true, false], 2, false).is_empty(), "nothing to close when only pinned tabs are on that side");
        assert!(others_to_close(&[true, false], 1).is_empty());
    }

    #[test]
    fn marks_round_trip_and_a_pin_behind_an_unpinned_tab_is_dropped() {
        let tabs = vec![(true, Some("Work".to_string())), (true, None), (false, Some("Misc".to_string())), (false, None)];
        let marks = tab_marks(&tabs);
        assert_eq!(marks.len(), 3, "a tab with neither mark is not written");
        assert_eq!(marks_to_restore(&marks, 4), tabs);
        // pinned tabs are a group at the left end: a pinned mark after an unpinned tab does not count; a blank name is no name
        let odd = [
            SessionTabMark { tab: 0, pinned: false, name: String::new() },
            SessionTabMark { tab: 1, pinned: true, name: "  ".into() },
            SessionTabMark { tab: 9, pinned: true, name: "gone".into() },
        ];
        assert_eq!(marks_to_restore(&odd, 3), vec![(false, None); 3]);
    }

    #[test]
    fn a_settings_file_from_before_pinned_tabs_still_loads() {
        let old: Settings = toml::from_str("session_tabs = [\"C:\\\\\"]\nsession_active = 0\n[[saved_sessions]]\nname = \"Work\"\ntabs = [\"D:\\\\\"]\n").unwrap();
        assert!(old.session_tab_marks.is_empty());
        assert!(old.saved_sessions[0].marks.is_empty());
        // an entry that names only its tab reads with the rest at their defaults
        let part: Settings = toml::from_str("[[session_tab_marks]]\ntab = 1\npinned = true\n").unwrap();
        assert_eq!(part.session_tab_marks, [SessionTabMark { tab: 1, pinned: true, name: String::new() }]);
        let marks = vec![SessionTabMark { tab: 0, pinned: true, name: "Work".into() }, SessionTabMark { tab: 3, pinned: false, name: "Misc".into() }];
        let s = Settings { session_tab_marks: marks.clone(), ..Default::default() };
        let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back.session_tab_marks, marks);
    }
}

#[cfg(test)]
mod named_session_tests {
    use super::remember_named;
    use crate::settings::NamedSession;

    #[test]
    fn a_session_saved_again_under_its_name_replaces_the_old_one_in_place() {
        let s = |name: &str, tab: &str| NamedSession { name: name.into(), tabs: vec![tab.into()], ..Default::default() };
        let mut list = Vec::new();
        remember_named(&mut list, s("Work", "C:\\A"));
        remember_named(&mut list, s("Photos", "D:\\P"));
        remember_named(&mut list, s("work", "C:\\B"));
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].name.as_str(), list[0].tabs[0].as_str()), ("work", "C:\\B"), "same place, the new tabs");
        assert_eq!(list[1].name, "Photos");
    }
}

#[cfg(test)]
mod hidden_places_tests {
    use super::visible_places;
    use crate::places::Pinned;
    use rf_ui::IconName as L;

    #[test]
    fn a_place_hidden_on_its_own_leaves_the_others() {
        let place = |p: &str| Pinned { title: p.into(), path: p.into(), icon: L::Cloud, shell_icon: None };
        let all = vec![place(r"C:\Users\u\OneDrive"), place(r"C:\Users\u\Proton Drive"), place(r"\wsl.localhost\Ubuntu")];
        let shown = visible_places(all.clone(), &[r"c:\users\u\onedrive".into()]);
        let paths: Vec<_> = shown.iter().map(|p| p.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, [r"C:\Users\u\Proton Drive", r"\wsl.localhost\Ubuntu"], "the case of a path does not matter");
        assert_eq!(visible_places(all, &[]).len(), 3);
    }
}

/// Target tab index for Ctrl+1..9 (`num` in 1..=9), or `None` when disabled or out of range.
pub(crate) fn tab_index_for_number(num: usize, tab_count: usize, enabled: bool, ctrl_9_last_tab: bool) -> Option<usize> {
    if !enabled || tab_count == 0 || !(1..=9).contains(&num) {
        return None;
    }
    if num == 9 && ctrl_9_last_tab {
        Some(tab_count - 1)
    } else {
        let ix = num - 1;
        (ix < tab_count).then_some(ix)
    }
}

#[cfg(test)]
mod ctrl_number_tab_tests {
    use super::tab_index_for_number;

    #[test]
    fn disabled_returns_none_for_all_numbers() {
        for num in 1..=9 {
            assert_eq!(tab_index_for_number(num, 12, false, true), None);
            assert_eq!(tab_index_for_number(num, 12, false, false), None);
        }
    }

    #[test]
    fn numbers_one_to_eight_jump_to_matching_tab_when_in_range() {
        for num in 1..=8 {
            assert_eq!(tab_index_for_number(num, 8, true, true), Some(num - 1));
            assert_eq!(tab_index_for_number(num, 8, true, false), Some(num - 1));
        }
        assert_eq!(tab_index_for_number(4, 3, true, true), None);
        assert_eq!(tab_index_for_number(8, 5, true, false), None);
    }

    #[test]
    fn ctrl_9_respects_last_tab_option() {
        assert_eq!(tab_index_for_number(9, 3, true, true), Some(2));
        assert_eq!(tab_index_for_number(9, 12, true, true), Some(11));
        assert_eq!(tab_index_for_number(9, 5, true, false), None);
        assert_eq!(tab_index_for_number(9, 8, true, false), None);
        assert_eq!(tab_index_for_number(9, 9, true, false), Some(8));
        assert_eq!(tab_index_for_number(9, 12, true, false), Some(8));
    }

    #[test]
    fn edge_cases_return_none() {
        assert_eq!(tab_index_for_number(1, 0, true, true), None);
        assert_eq!(tab_index_for_number(0, 5, true, true), None);
        assert_eq!(tab_index_for_number(10, 12, true, true), None);
    }
}

fn address_edit_stale(editing_address: bool, edit_loc: Option<&Location>, current_loc: &Location) -> bool {
    editing_address && edit_loc.is_some_and(|loc| loc != current_loc)
}

#[cfg(test)]
mod address_edit_tests {
    use super::address_edit_stale;
    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    fn address_edit_becomes_stale_after_navigation() {
        let sub = Location::Path(PathBuf::from(r"C:\A\B"));
        let parent = Location::Path(PathBuf::from(r"C:\A"));
        assert!(address_edit_stale(true, Some(&sub), &parent));
        assert!(address_edit_stale(true, Some(&parent), &Location::Home));
    }

    #[test]
    fn address_edit_stays_active_when_location_is_unchanged_or_not_editing() {
        let cur = Location::Path(PathBuf::from(r"C:\A\B"));
        let next = Location::Path(PathBuf::from(r"C:\A"));
        assert!(!address_edit_stale(true, Some(&cur), &cur));
        assert!(!address_edit_stale(false, Some(&cur), &next));
        assert!(!address_edit_stale(true, None, &next));
    }
}

fn dual_pane_allowed(is_picker: bool, is_settings: bool) -> bool {
    !is_picker && !is_settings
}

/// Whether the Sort & Group menu and the Filter bar apply to `loc`: disk folders and virtual shell folders such as a connected phone
/// (issue 1084).
fn can_sort_or_filter(loc: &Location) -> bool {
    loc.path().is_some() || loc.cloud_address().is_some() || matches!(loc, Location::Shell { .. })
}

/// Cycles between double-click (`Never`) and single-click (`Always`) opening for the shortcut (issue 2232).
fn next_click_pref(now: crate::settings::ClickPref) -> crate::settings::ClickPref {
    match now {
        crate::settings::ClickPref::Never => crate::settings::ClickPref::Always,
        crate::settings::ClickPref::Home | crate::settings::ClickPref::Folders | crate::settings::ClickPref::Always => crate::settings::ClickPref::Never,
    }
}

/// An already-open filter strip can always be closed, even after navigating to Home or another non-folder page.
fn filter_button_enabled(filter_open: bool, loc: &Location) -> bool {
    filter_open || can_sort_or_filter(loc)
}

/// Whether `sidebar_item` may ask Windows or the filesystem for an icon at `path`.
///
/// WHY (issue 2059): asking the shell or filesystem for `\\wsl.localhost\<distro>` wakes a stopped WSL2 VM on startup even when
/// the user never opens WSL.
fn should_probe_sidebar_path(path: &Path) -> bool {
    !rf_win::fastcopy::on_wsl(path)
}

#[cfg(test)]
mod picker_single_pane_tests {
    use super::{Location, can_sort_or_filter, dual_pane_allowed, filter_button_enabled, should_probe_sidebar_path};
    use std::path::{Path, PathBuf};

    #[test]
    fn dual_pane_is_disallowed_in_picker_and_settings() {
        assert!(dual_pane_allowed(false, false));
        assert!(!dual_pane_allowed(true, false));
        assert!(!dual_pane_allowed(false, true));
        assert!(!dual_pane_allowed(true, true));
    }

    #[test]
    fn shell_and_disk_folders_allow_sort_and_filter() {
        let phone = Location::Shell { parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#phone".into(), name: "Phone".into() };
        assert!(can_sort_or_filter(&phone));
        assert!(can_sort_or_filter(&Location::Path(PathBuf::from(r"C:\Photos"))));
        assert!(can_sort_or_filter(&Location::Search { root: PathBuf::from(r"C:\Photos"), query: "jpg".into() }));
        assert!(!can_sort_or_filter(&Location::Search { root: PathBuf::new(), query: "jpg".into() }));
        assert!(!can_sort_or_filter(&Location::Home));
        assert!(!can_sort_or_filter(&Location::RecycleBin));
        assert!(!can_sort_or_filter(&Location::Settings));
        assert!(!can_sort_or_filter(&Location::Downloads));

        assert!(!filter_button_enabled(false, &Location::Home));
        assert!(filter_button_enabled(true, &Location::Home));
        assert!(filter_button_enabled(false, &phone));
    }

    #[test]
    fn wsl_paths_are_not_probed_for_sidebar_icons() {
        assert!(!should_probe_sidebar_path(Path::new(r"\\wsl.localhost\Ubuntu")));
        assert!(!should_probe_sidebar_path(Path::new(r"\\wsl$\Debian\home")));
        assert!(should_probe_sidebar_path(Path::new(r"C:\Users\me\Documents")));
    }

    #[test]
    fn tab_drag_popup_rect_clamps_grab_offset_to_pill() {
        use super::tab_drag_popup_rect;
        use gpui::{Point, px, size};

        let pill = size(px(80.), px(34.));
        // Grabbed near middle at 1x scale.
        let r = tab_drag_popup_rect((500, 10), Point::new(px(40.), px(16.)), pill, 1.0);
        assert_eq!((r.left, r.top, r.width(), r.height()), (460, -6, 80, 34));
        // Grabbed past pill width on a wide tab: clamped to pill's right edge so pill stays under cursor.
        let r = tab_drag_popup_rect((500, 100), Point::new(px(160.), px(10.)), pill, 1.5);
        assert_eq!((r.left, r.top, r.width(), r.height()), (380, 85, 120, 51));
    }

    #[test]
    fn tab_drag_move_allowed_throttles_only_in_performance_mode() {
        use super::tab_drag_move_allowed;
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        assert!(tab_drag_move_allowed(false, Some(t0), t0 + Duration::from_millis(4)));
        assert!(!tab_drag_move_allowed(true, Some(t0), t0 + Duration::from_millis(8)));
        assert!(tab_drag_move_allowed(true, Some(t0), t0 + Duration::from_millis(16)));
        assert!(tab_drag_move_allowed(true, None, t0));
    }

    #[test]
    fn tab_bar_snap_hit_and_slot_cover_enter_hysteresis_and_pinned() {
        use super::{TITLEBAR_LEAD, tab_bar_snap_hit, tab_snap_slot_from_widths};

        let r = [100, 50, 900, 650];
        // Entering: inside top 44px band hits, below it does not.
        assert!(tab_bar_snap_hit((300, 70), r, 1.0, false));
        assert!(!tab_bar_snap_hit((300, 100), r, 1.0, false));
        // Already snapped: hysteresis keeps it snapped at +56px, tears out at +70px.
        assert!(tab_bar_snap_hit((300, 106), r, 1.0, true));
        assert!(!tab_bar_snap_hit((300, 120), r, 1.0, true));
        // Slot stays after pinned tabs and uses real tab midpoints without oscillating.
        let base = 12.0 + TITLEBAR_LEAD + 4.0;
        let ws = [36.0, 36.0, 140.0, 80.0];
        assert_eq!(tab_snap_slot_from_widths(base + 10.0, &ws, None, 2, 0.0), 2);
        // Currently at index 2 (140px); neighbor 3 (80px) starts at base + 36+4 + 36+4 + 140+4 = base + 224, midpoint = base + 264.
        assert_eq!(tab_snap_slot_from_widths(base + 250.0, &ws, Some(2), 2, 0.0), 2);
        assert_eq!(tab_snap_slot_from_widths(base + 270.0, &ws, Some(2), 2, 0.0), 3);
    }

    #[test]
    fn a_tab_let_go_of_over_a_rustyfiles_window_on_top_of_its_own_goes_there() {
        use super::tab_release_goes_elsewhere;
        let (own, other, foreign) = (10, 20, 30);
        // its own window is on top there: its drop targets take the tab
        assert!(!tab_release_goes_elsewhere(false, own, own, &[other]));
        // another rustyfiles window lies on top there: that window takes it
        assert!(tab_release_goes_elsewhere(false, other, own, &[other]));
        // it shows snapped into another window: it stays there, whichever window is under the pointer
        assert!(tab_release_goes_elsewhere(true, own, own, &[other]));
        assert!(tab_release_goes_elsewhere(true, 0, own, &[]));
        // another program's window, or none found: as before
        assert!(!tab_release_goes_elsewhere(false, foreign, own, &[other]));
        assert!(!tab_release_goes_elsewhere(false, 0, own, &[other]));
    }

    #[test]
    fn a_tab_snaps_into_a_column_of_tabs_where_the_pointer_is_along_it() {
        use super::{VTAB_ROW_H, tab_column_snap_hit, vtab_snap_slot};

        let r = [100, 50, 900, 650];
        // Entering: anywhere down a 200 px column; not right of it, and not the top band, which has no tabs in such a window.
        assert!(tab_column_snap_hit((150, 600), r, 1.0, 200.0, false));
        assert!(!tab_column_snap_hit((310, 100), r, 1.0, 200.0, false));
        assert!(!tab_column_snap_hit((600, 60), r, 1.0, 200.0, false));
        // Already snapped: kept 10 px into the file list, torn out at 30 px.
        assert!(tab_column_snap_hit((310, 100), r, 1.0, 200.0, true));
        assert!(!tab_column_snap_hit((330, 100), r, 1.0, 200.0, true));
        // At 150 % the column is 300 device px wide.
        assert!(tab_column_snap_hit((390, 100), r, 1.5, 200.0, false));

        // A 40 px header and the "+" row (32 and a 4 px margin): the first row's middle is at 92, the next ones 36 px apart.
        let mid = |i: f32| 40.0 + VTAB_ROW_H + 4.0 + i * (VTAB_ROW_H + 4.0) + VTAB_ROW_H / 2.0;
        assert_eq!(vtab_snap_slot(80.0, 40.0, 4, None, 0, 0.0), 0);
        assert_eq!(vtab_snap_slot(mid(1.0) + 1.0, 40.0, 4, None, 0, 0.0), 2);
        assert_eq!(vtab_snap_slot(600.0, 40.0, 4, None, 0, 0.0), 4);
        // Two pinned tabs: never before them, and the line after them moves the other rows 13 px down.
        assert_eq!(vtab_snap_slot(80.0, 40.0, 4, None, 2, 0.0), 2);
        assert_eq!(vtab_snap_slot(mid(2.0) + 12.0, 40.0, 4, None, 2, 0.0), 2);
        assert_eq!(vtab_snap_slot(mid(2.0) + 14.0, 40.0, 4, None, 2, 0.0), 3);
        // The list scrolled one row down: the same height is one row further.
        assert_eq!(vtab_snap_slot(mid(1.0) + 1.0, 40.0, 4, None, 0, -36.0), 3);
        // Snapped in at 1: it swaps only once the pointer passes a neighbour's middle, and never above the pinned tabs.
        assert_eq!(vtab_snap_slot(mid(2.0) - 1.0, 40.0, 5, Some(1), 0, 0.0), 1);
        assert_eq!(vtab_snap_slot(mid(2.0) + 1.0, 40.0, 5, Some(1), 0, 0.0), 2);
        assert_eq!(vtab_snap_slot(mid(0.0) - 1.0, 40.0, 5, Some(1), 0, 0.0), 0);
        assert_eq!(vtab_snap_slot(80.0, 40.0, 5, Some(2), 2, 0.0), 2);
        // A window with no tabs yet takes it first.
        assert_eq!(vtab_snap_slot(80.0, 40.0, 0, None, 0, 0.0), 0);
    }

    #[test]
    fn toggle_single_click_switches_between_never_and_always() {
        use crate::settings::ClickPref;
        assert_eq!(super::next_click_pref(ClickPref::Never), ClickPref::Always);
        assert_eq!(super::next_click_pref(ClickPref::Always), ClickPref::Never);
        assert_eq!(super::next_click_pref(ClickPref::Folders), ClickPref::Never);
        assert_eq!(super::next_click_pref(ClickPref::Home), ClickPref::Never);
    }

    #[test]
    fn a_restored_tab_of_the_place_win_e_asks_for_is_not_added_again() {
        use super::same_place;
        let this_pc = Location::this_pc();
        let folder = Location::Path(PathBuf::from("C:/Users"));
        assert!(same_place(&Location::Home, &Location::Home, false));
        assert!(same_place(&this_pc, &this_pc, false));
        assert!(!same_place(&this_pc, &Location::Home, false), "two places while This PC stays This PC");
        assert!(same_place(&this_pc, &Location::Home, true), "This PC opens Home: the restored Home tab is the one");
        assert!(same_place(&Location::Home, &this_pc, true));
        assert!(!same_place(&folder, &Location::Home, true));
        assert!(!same_place(&folder, &this_pc, true));
    }

    #[test]
    fn should_reuse_tab_respects_setting_and_keeps_one_tab_pages() {
        let folder = Location::Path(PathBuf::from(r"C:\Users"));
        assert!(!super::should_reuse_tab(&folder, false));
        assert!(super::should_reuse_tab(&folder, true));
        assert!(!super::should_reuse_tab(&Location::Home, false));
        assert!(!super::should_reuse_tab(&Location::Home, true));
        for page in [Location::Settings, Location::RecycleBin, Location::Downloads, Location::WhatsNew] {
            assert!(super::should_reuse_tab(&page, false));
            assert!(super::should_reuse_tab(&page, true));
        }
    }
}

#[cfg(test)]
mod launch_reuse_tests {
    use super::{WIN_E_ARG, names_no_folder};

    #[test]
    fn a_window_asked_to_close_counts_as_going_for_half_a_minute() {
        use super::{CLOSING_TTL, closing_has};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let list = vec![(10isize, now - Duration::from_secs(1)), (20, now - CLOSING_TTL - Duration::from_secs(1))];
        assert!(closing_has(&list, 10, now));
        assert!(!closing_has(&list, 20, now), "a handle that was asked long ago may be another window now");
        assert!(!closing_has(&list, 30, now));
        assert!(!closing_has(&list, 0, now));
    }

    #[test]
    fn a_request_without_a_folder_is_a_plain_start_win_e_or_home() {
        for m in ["", "  ", "\n", WIN_E_ARG, rf_core::history::HOME_SHELL_PARSING] {
            assert!(names_no_folder(m), "{m:?}");
        }
        for m in [r"C:\Users", "shell:RecycleBinFolder", "--quick-search", "\u{1}select:C:/a.txt"] {
            assert!(!names_no_folder(m), "{m:?}");
        }
    }
}

#[cfg(test)]
mod this_pc_start_tests {
    use super::{WIN_E_PLACE, names_no_folder_for};

    #[test]
    fn a_request_for_this_pc_names_no_folder_when_this_pc_opens_home() {
        let this_pc = [WIN_E_PLACE, "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"];
        for m in this_pc {
            assert!(names_no_folder_for(m, true), "{m:?}: This PC is Home, the open window shows it");
            assert!(!names_no_folder_for(m, false), "{m:?}: This PC stays a place of its own: a tab, as before");
        }
        for m in ["", "--win-e", "shell:Home"] {
            assert_eq!(names_no_folder_for(m, true), names_no_folder_for(m, false), "{m:?}");
        }
        for m in ["C:/Users", "shell:RecycleBinFolder", "--quick-search"] {
            assert!(!names_no_folder_for(m, true), "{m:?}");
        }
    }
}
