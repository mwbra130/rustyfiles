//! rustyfiles as the Open / Save dialog of other apps (see crates/rf-dialog). The DLL in the
//! app starts `rustyfiles --pick <pipe>`; we read its request from the pipe, open a normal
//! rustyfiles window with a strip at the bottom (name, file type, OK / Cancel) and write the
//! answer back. Opening a file in that window (double click, Enter) picks it.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use futures::StreamExt;
use rf_ui::{Icon, tokens::icon};
use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_core::Location;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rustyfiles_dialog::proto::{Mode, Request, Response, first_ext, read_msg, write_msg};

use crate::folder_view::FolderView;
use crate::settings::DialogPlacement;
use crate::t;
use crate::theme::{self, Palette};
use crate::workspace::Workspace;

/// Single-instance message: "pick this pipe's request".
pub const PICK_PREFIX: &str = "\u{1}pick:";

/// At most this many folders of rustyfiles' windows come into the dialog as tabs.
const MORE_TABS: usize = 12;

pub struct PickSession {
    pub req: Request,
    /// Taken by the answer: each request is answered exactly once.
    pipe: RefCell<Option<File>>,
    pub name: Entity<InputState>,
    /// 1-based, as in the request.
    pub filter_ix: Cell<u32>,
    /// The selection the name box was last filled from.
    last_selection: RefCell<Vec<PathBuf>>,
    /// The user has picked something in the list (a click in it, the arrow keys there). Until then a Save dialog's name box keeps
    /// the name the app gave: a file the list selected by itself (the one saved last time, say) took its place, and a browser's
    /// next download was saved over the file before it (issue 389).
    pub touched: Cell<bool>,
    _sub: RefCell<Option<Subscription>>,
    /// The names offered over the name box (discussion 1591).
    suggest: RefCell<Suggest>,
    /// Where the Open / Save button was last drawn, for Windows' "Snap To" (issue 148).
    pub ok_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    uia: Option<Rc<rf_win::picker_uia::PickerUiaHandle>>,
}

/// Names of the folder on screen that begin with what is typed, each with whether it is a folder.
#[derive(Default)]
struct Suggest {
    names: Vec<(String, bool)>,
    /// The highlighted one.
    at: Option<usize>,
    /// The folder they are in.
    dir: Option<PathBuf>,
}

/// At most this many names are offered.
const SUGGESTED: usize = 8;

impl PickSession {
    /// The patterns of the chosen file type ("" = all files).
    pub fn patterns(&self) -> String {
        self.req.filters.get(self.filter_ix.get().saturating_sub(1) as usize).map(|f| f.spec.clone()).unwrap_or_default()
    }

    pub fn folders_only(&self) -> bool {
        self.req.mode == Mode::Folder
    }

    /// Written right here, before the window closes: when rustyfiles was started only for this
    /// dialog it quits with its last window, and an answer left to another thread could be lost.
    /// The app is already waiting to read, so the write doesn't block.
    fn answer(&self, resp: Response) {
        if let Some(mut f) = self.pipe.borrow_mut().take() {
            if self.req.owner != 0 {
                let (top, taken) = rf_win::window::hand_foreground(self.req.owner);
                dialog_log(&format!("app picker: the foreground goes back to {top:#x} (owner {:#x}), taken: {taken}", self.req.owner));
            }
            if let Err(e) = write_msg(&mut f, &resp) {
                log::warn!("picker answer: {e}");
                // the app that asked is gone (crashed, ended): it disabled its window for the
                // dialog and can no longer enable it again; left so, that window ignored every
                // click (a Chrome window whose print to PDF ended mid-way)
                if self.req.owner != 0 {
                    rf_win::window::enable(self.req.owner);
                }
            }
        }
    }
}

impl Drop for PickSession {
    /// Whatever closed the window, the app must not wait forever: an unanswered request is
    /// cancelled.
    fn drop(&mut self) {
        self.answer(Response { ok: false, paths: Vec::new(), filter_index: self.filter_ix.get(), windows: false });
    }
}

/// Whether `pipe` is a dialog's pipe as the dialog DLL names it: `\\.\pipe\rustyfiles-pick-` and then only letters, digits and dashes.
/// Anything else is not opened (a private security report: `--pick \\host\share\x` opened a file on another PC, sending it this user's
/// credentials, and any local path could be opened).
fn is_pick_pipe(pipe: &str) -> bool {
    const PREFIX: &str = r"\\.\pipe\rustyfiles-pick-";
    // A multi-byte character across byte 25 is rejected instead of panicking on the slice (issue 9028).
    let Some((prefix, rest)) = pipe.split_at_checked(PREFIX.len()) else { return false };
    !rest.is_empty()
        && pipe.len() < 200
        && prefix.eq_ignore_ascii_case(PREFIX)
        && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `--pick <pipe>` (or the same message from a second launch): read the request, open the window.
pub fn begin(pipe: String, cx: &mut App) {
    if !is_pick_pipe(&pipe) {
        log::warn!("picker request: not a dialog's pipe, ignored: {pipe:?}");
        if crate::background::one_shot() {
            crate::last_window::settle(cx, true);
        }
        return;
    }
    let task = cx.background_spawn(async move {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&pipe)?;
        let req: Request = read_msg(&mut f)?;
        Ok::<_, std::io::Error>((f, req))
    });
    cx.spawn(async move |cx| match task.await {
        Ok((f, req)) => {
            let candidates = cx.update(|cx| start_folder_candidates(&req, cx));
            // Resolve directory existence off the UI thread so slow/offline shares never stall the app.
            let start = cx
                .background_spawn(async move {
                    resolve_start_folder(candidates, |p, limit| crate::is_dir_bounded(p.to_path_buf(), limit))
                })
                .await;
            cx.update(|cx| {
                if !open_window(f, req, start, cx) && crate::background::one_shot() {
                    crate::last_window::settle(cx, true);
                }
            });
        }
        Err(e) => {
            log::warn!("picker request: {e}");
            let _ = cx.update(|cx| {
                if crate::background::one_shot() {
                    crate::last_window::settle(cx, true);
                }
            });
        }
    })
    .detach();
}

/// Whether the app that asked takes a folder from its Open dialog too (`rustyfiles_dialog::proto::folder_label_from`).
fn takes_folders(req: &Request) -> bool {
    req.mode == Mode::Open && !req.folder_label.trim().is_empty()
}

/// In an Open dialog whose app also takes a folder: the folder the OK button answers with, when it answers with one. One selected
/// folder is it, whatever is left in the name box; with nothing selected and nothing typed it is the folder that is open (walk into
/// the project's folder and press the button). Selected or typed files stay files. Pure.
pub(crate) fn folder_choice(takes: bool, sel: &[(PathBuf, bool)], typed: &str, dir: Option<&Path>) -> Option<PathBuf> {
    if !takes {
        return None;
    }
    match sel {
        [(p, true)] => Some(p.clone()),
        [] if typed.trim().is_empty() => dir.map(Path::to_path_buf),
        _ => None,
    }
}

/// The lines of the file the dialog DLL reads (issue 371): the user's own programs, and "!name" for a built-in one that was switched
/// off (issue 3325). A switch-off wins over an own entry for the same program. The built-ins themselves stay in the DLL: a program that
/// cannot work with our window is safe before rustyfiles has written anything. Pure.
pub(crate) fn windows_app_lines(apps: &[String], off: &[String]) -> Vec<String> {
    let is_off = |a: &str| off.iter().any(|o| o.eq_ignore_ascii_case(a));
    apps.iter().filter(|a| !is_off(a)).cloned().chain(off.iter().map(|o| format!("!{o}"))).collect()
}

/// Writes [`windows_app_lines`] to the file the dialog DLL reads (issue 371). Off the interface's thread.
pub(crate) fn mirror_windows_apps(apps: Vec<String>, off: Vec<String>) {
    std::thread::spawn(move || {
        let Some(path) = rustyfiles_dialog::proto::windows_apps_path() else { return };
        let apps = windows_app_lines(&apps, &off);
        if apps.is_empty() && !path.exists() {
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&path, rustyfiles_dialog::proto::windows_apps_text(&apps)) {
            log::warn!("dialog app list: {e}");
        }
    });
}

/// "Use Windows' dialog for this app" (issue 371): the app is remembered, and this dialog is handed to Windows' own at once, set
/// up as the app asked.
fn use_windows_dialog(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let key = app_key(&s.req);
    if !key.is_empty() {
        crate::settings::update(cx, move |st| {
            // (a built-in program that was switched off goes back to Windows' dialog, issue 3325)
            st.dialog_windows_off.retain(|o| !o.eq_ignore_ascii_case(&key));
            if !st.dialog_windows_apps.contains(&key) {
                st.dialog_windows_apps.push(key);
                st.dialog_windows_apps.sort();
            }
        });
    }
    s.answer(Response { ok: false, paths: Vec::new(), filter_index: s.filter_ix.get(), windows: true });
    Workspace::hide_window(window);
    Workspace::release_preview_host(window);
    window.remove_window();
}

/// The button for it, beside the pin; only when the dialog named its app.
fn windows_dialog_button(s: &PickSession, p: &Palette, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    use rf_ui::IconName as L;
    if app_key(&s.req).is_empty() {
        return None;
    }
    let app = s.req.app.trim().trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
    let tip: SharedString = format!("{} {app}", t!("Bundan sonra Windows'un penceresini kullan:")).into();
    Some(
        rf_ui::a11y::button(div().id("pick-windows-dialog"), tip.clone())
            .size(px(36.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .border_1()
            .border_color(p.border)
            .bg(p.card_bg)
            .hover(|d| d.bg(p.hover))
            .child(Icon::new(L::AppWindow).size(icon::MD).text_color(p.text_secondary))
            .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
            .on_click(cx.listener(|ws, _, window, cx| use_windows_dialog(ws, window, cx)))
            .into_any_element(),
    )
}

/// The app's key in `Settings::dialog_folders`: its program name in lower case (empty when the dialog did not say).
fn app_key(req: &Request) -> String {
    req.app.trim().to_lowercase()
}

/// The pin button of the dialog's strip: the app's Open / Save window always starts in the folder shown now, or (pressed again
/// there) starts where the app asks again. Only when the dialog named its app.
fn start_pin(ws: &Workspace, s: &PickSession, p: &Palette, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    use rf_ui::IconName as L;
    let key = app_key(&s.req);
    if key.is_empty() {
        return None;
    }
    let kept = cx.try_global::<crate::settings::Settings>().and_then(|st| st.dialog_folders.get(&key).cloned());
    let dir = ws.active_view().read(cx).current_dir();
    let here = matches!((&kept, &dir), (Some(k), Some(d)) if Path::new(k) == d.as_path());
    let app = s.req.app.trim().trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
    let tip: SharedString = if here {
        format!("{} {app}", t!("Artık hep burada açılmasın:")).into()
    } else {
        format!("{} {app}", t!("Hep bu klasörde açılsın:")).into()
    };
    let (accent, icon_color) = (p.accent, p.text_secondary);
    Some(
        rf_ui::a11y::toggle_button(div().id("pick-start-pin"), tip.clone(), here)
            .size(px(36.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .border_1()
            .border_color(p.border)
            .bg(p.card_bg)
            .hover(|d| d.bg(p.hover))
            .child(Icon::new(L::Pin).size(icon::MD).text_color(if here { accent } else { icon_color }))
            .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
            .on_click(move |_, _, cx| {
                let (key, dir) = (key.clone(), dir.clone());
                crate::settings::update(cx, move |st| {
                    if here {
                        st.dialog_folders.remove(&key);
                    } else if let Some(d) = dir {
                        st.dialog_folders.insert(key, d.display().to_string());
                    }
                });
            })
            .into_any_element(),
    )
}

fn mode_title(mode: Mode) -> &'static str {
    match mode {
        Mode::Open => t!("Aç"),
        Mode::Save => t!("Farklı kaydet"),
        Mode::Folder => t!("Klasör seç"),
    }
}

fn ok_label(req: &Request) -> SharedString {
    if !req.ok_label.trim().is_empty() {
        return req.ok_label.replace('&', "").into();
    }
    match req.mode {
        // (not "Open": the button picks the file for the app, and Open in the right-click menu opens it in its program, issue 1267)
        Mode::Open => t!("Seç"),
        Mode::Save => t!("Kaydet"),
        Mode::Folder => t!("Klasörü seç"),
    }
    .into()
}

/// The size the user left the dialog at, else room for the list and the preview side by side: 1100x700, at most 70 % of the screen
/// (issue 89: 1240x780 up to 85 % covered nearly all of a 1080p laptop's screen at its usual scaling).
fn picker_size(display: Option<DisplayId>, cx: &App) -> Size<Pixels> {
    let on = display.and_then(|id| cx.displays().into_iter().find(|d| d.id() == id)).or_else(|| cx.primary_display());
    let screen = on.map(|d| d.bounds().size).unwrap_or(size(px(1920.), px(1080.)));
    picker_size_for(cx.global::<crate::settings::Settings>().picker_size, screen)
}

/// The display the window `owner` is on (a display's id is its monitor's handle), when the toolkit lists it.
fn owner_display(owner: isize, cx: &App) -> Option<DisplayId> {
    if owner == 0 {
        return None;
    }
    let id = DisplayId::new(rf_win::dock::monitors::monitor_of_window(owner)? as u64);
    cx.displays().into_iter().any(|d| d.id() == id).then_some(id)
}

fn picker_size_for(kept: Option<[u16; 2]>, screen: Size<Pixels>) -> Size<Pixels> {
    match kept {
        // (a size kept on a bigger screen still fits this one)
        Some([w, h]) => size(px(f32::from(w)).min(screen.width * 0.95).max(px(640.)), px(f32::from(h)).min(screen.height * 0.95).max(px(400.))),
        None => size(px(1100.).min(screen.width * 0.7), px(700.).min(screen.height * 0.7)),
    }
}

/// The work area of `display`, or a stand-in 1920x1080 one when the toolkit lists no display (the fallback `picker_size` uses).
fn display_area(display: Option<DisplayId>, cx: &App) -> Bounds<Pixels> {
    display
        .and_then(|id| cx.displays().into_iter().find(|d| d.id() == id))
        .or_else(|| cx.primary_display())
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1920.), px(1080.)),
        })
}

/// Where the dialog window sits in the monitor's work area (issue 1022): centered on it, or at its top-left corner, always
/// inside the area. Pure, in logical pixels.
fn placement_bounds(placement: DialogPlacement, area: Bounds<Pixels>, want: Size<Pixels>) -> Bounds<Pixels> {
    let sz = size(want.width.min(area.size.width), want.height.min(area.size.height));
    match placement {
        // (`Last` comes here only while there is no place to go back to, see `left_at`)
        DialogPlacement::Center | DialogPlacement::Last => Bounds::centered_at(area.center(), sz),
        DialogPlacement::TopLeft => Bounds::new(area.origin, sz),
    }
}

/// The display the user left the dialog on and its place there, when it is to open where it was left (issue 5924). None when that
/// display is not connected now: the dialog then opens with the app that asked, not at a place nobody sees.
fn left_at(cx: &App) -> Option<(DisplayId, Point<Pixels>)> {
    let s = cx.try_global::<crate::settings::Settings>().filter(|s| s.dialog_placement == DialogPlacement::Last)?;
    let (key, [x, y]) = s.picker_place.as_ref().filter(|(_, at)| at.iter().all(|v| v.is_finite()))?;
    let d = cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|id| id.to_string() == *key))?;
    Some((d.id(), d.bounds().origin + point(px(*x), px(*y))))
}

/// The dialog back at `at`, moved in from the edges of the monitor's work area where it would lie beyond them (the monitor got
/// smaller, or the dialog was left half outside): its buttons are at its bottom right. Pure, in logical pixels.
fn left_bounds(at: Point<Pixels>, area: Bounds<Pixels>, want: Size<Pixels>) -> Bounds<Pixels> {
    let sz = size(want.width.min(area.size.width), want.height.min(area.size.height));
    let last = area.bottom_right() - point(sz.width, sz.height);
    Bounds::new(point(at.x.min(last.x).max(area.origin.x), at.y.min(last.y).max(area.origin.y)), sz)
}

/// An empty layer over a part of the picker that tells the UI Automation provider where the part was drawn, in the window's client
/// pixels, so a screen reader outlines the real name box and buttons instead of an estimate (PR 877). Nothing without a provider.
fn uia_place(s: &PickSession, part: rf_win::picker_uia::PickerPart) -> impl IntoElement {
    let uia = s.uia.clone();
    canvas(
        move |b, window, _| {
            if let Some(u) = &uia {
                let k = window.scale_factor();
                let px = |v: Pixels| (f32::from(v) * k).round() as i32;
                u.set_bounds(part, (px(b.origin.x), px(b.origin.y), px(b.size.width), px(b.size.height)));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// What pasted text puts into the file name box: its first line that says something, without the quotes "Copy as path" puts
/// around a path. Pure.
pub(crate) fn name_from_pasted(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").trim_matches('"').trim().to_string()
}

/// Text pasted over the list of an Open/Save window goes into the file name box, which takes the keyboard (issue 3832: a copied
/// path pasted to choose that file made a "Pasted text ….txt" in the folder instead).
pub(crate) fn pasted_text(ws: &mut Workspace, text: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let name = name_from_pasted(text);
    if name.is_empty() {
        return;
    }
    if let Some(u) = &s.uia {
        u.set_name(&name);
    }
    s.name.update(cx, |st, cx| {
        st.set_value(name, window, cx);
        st.focus(window, cx);
    });
    // (a value set from here sends the box no Change, so the names that begin with it were never offered as when typed, issue 4350)
    suggest(ws, cx);
}

#[cfg(test)]
mod pasted_text_tests {
    #[test]
    fn the_first_line_goes_into_the_name_box_without_its_quotes() {
        use super::name_from_pasted;
        assert_eq!(name_from_pasted(r#""C:\Users\me\report final.pdf""#), r"C:\Users\me\report final.pdf");
        assert_eq!(name_from_pasted("  notes.txt  "), "notes.txt");
        assert_eq!(name_from_pasted("\r\n\r\nfirst.txt\r\nsecond.txt"), "first.txt");
        assert_eq!(name_from_pasted("   \n  "), "");
    }
}

#[cfg(test)]
mod size_tests {
    /// Issue 3325: what is written, read back as the DLL reads it.
    #[test]
    fn a_built_in_program_can_be_switched_off_and_an_own_one_added() {
        use rustyfiles_dialog::proto::{keeps_windows_dialog, windows_apps_text};
        let file = |apps: &[&str], off: &[&str]| {
            let own = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
            windows_apps_text(&super::windows_app_lines(&own(apps), &own(off)))
        };
        assert!(keeps_windows_dialog(&file(&[], &[]), "firefox.exe"));
        let off = file(&["myapp.exe"], &["firefox.exe"]);
        assert!(!keeps_windows_dialog(&off, "Firefox.exe") && keeps_windows_dialog(&off, "dia.exe") && keeps_windows_dialog(&off, "MyApp.exe"));
        // added by hand while it is switched off: the switch wins
        assert!(!keeps_windows_dialog(&file(&["FIREFOX.EXE"], &["firefox.exe"]), "firefox.exe"));
    }

    #[test]
    fn only_a_dialogs_pipe_is_opened() {
        assert!(super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-1234-0-0123456789abcdef0123456789abcdef"));
        assert!(!super::is_pick_pipe(r"\\host\share\x"));
        assert!(!super::is_pick_pipe(r"C:\Users\me\secret.txt"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-..\x"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\other"));
    }

    /// Issue 9028: a multi-byte UTF-8 character across byte 25 is rejected instead of panicking.
    #[test]
    fn a_multibyte_character_at_the_pipe_prefix_boundary_is_rejected() {
        assert!(!super::is_pick_pipe(concat!(r"\\.\pipe\rustyfiles-pick", "é")));
        assert!(!super::is_pick_pipe(&"é".repeat(15)));
        assert!(!super::is_pick_pipe(&format!("{}€", "a".repeat(23))));
        assert!(!super::is_pick_pipe(&format!("{}€", "a".repeat(24))));
        assert!(!super::is_pick_pipe(&format!("{}😀", "a".repeat(22))));
        assert!(!super::is_pick_pipe(&format!("{}😀", "a".repeat(24))));
        assert!(!super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-é"));
    }

    #[test]
    fn the_pipe_check_handles_case_lengths_and_other_prefixes() {
        assert!(super::is_pick_pipe(r"\\.\PIPE\RUSTYFILES-PICK-1234-0-abcd"));
        assert!(super::is_pick_pipe(r"\\.\Pipe\RustyFiles-Pick-A-9"));
        assert!(super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-a"));
        assert!(super::is_pick_pipe(&format!(r"\\.\pipe\rustyfiles-pick-{}", "a".repeat(174))));
        assert!(!super::is_pick_pipe(&format!(r"\\.\pipe\rustyfiles-pick-{}", "a".repeat(175))));
        assert!(!super::is_pick_pipe(""));
        assert!(!super::is_pick_pipe("é"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\other-long-pipe-name-1234"));
    }

    // (not `super::*`: GPUI's own `test` attribute would come with it)
    use super::{left_bounds, picker_size_for, placement_bounds};
    use gpui::{Bounds, point, px, size};

    /// Issue 4350: everything in the bottom row fits what the sidebar leaves of the narrowest window.
    #[test]
    fn the_buttons_at_the_bottom_fit_a_narrow_window() {
        use super::footer_fit;
        assert_eq!(footer_fit(900.), (12., 104.));
        assert_eq!(footer_fit(560.), (12., 104.));
        // the list keeps 380 px beside the sidebar, less the panel's margin
        for strip in [370., 410., 440., 479., 480., 520., 560., 640.] {
            let (gap, button) = footer_fit(strip);
            // (the strip's padding, three square buttons, six gaps, the least file type, two buttons)
            assert!(32. + 3. * 36. + 6. * gap + 64. + 2. * button <= strip, "{strip}: {gap} {button}");
        }
    }

    #[test]
    fn the_pointer_snaps_only_in_the_save_dialog() {
        assert!(super::snap_pointer(super::Mode::Save));
        assert!(!super::snap_pointer(super::Mode::Open));
        assert!(!super::snap_pointer(super::Mode::Folder));
    }

    #[test]
    fn the_dialog_opens_at_the_size_it_was_left_at_within_the_screen() {
        let laptop = size(px(1280.), px(720.));
        let first = picker_size_for(None, laptop);
        assert!(first.width <= px(896.) && first.height <= px(504.), "at most 70 % of a 1080p laptop at 150 %: {first:?}");
        assert_eq!(picker_size_for(None, size(px(2560.), px(1440.))), size(px(1100.), px(700.)));
        assert_eq!(picker_size_for(Some([900, 560]), laptop), size(px(900.), px(560.)));
        let big = picker_size_for(Some([2400, 1300]), laptop);
        assert!(big.width <= px(1216.) && big.height <= px(684.), "{big:?}");
    }

    /// Issue 1022: the dialog is centered in the target monitor's work area, or pinned to its top-left, and never spills out of it.
    #[test]
    fn the_dialog_is_placed_in_the_target_monitor() {
        let secondary = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let want = size(px(1100.), px(700.));
        let centered = placement_bounds(super::DialogPlacement::Center, secondary, want);
        assert_eq!(centered.center(), secondary.center());
        let top_left = placement_bounds(super::DialogPlacement::TopLeft, secondary, want);
        assert_eq!(top_left.origin, point(px(-1920.), px(0.)));
        assert_eq!(top_left.size, want);
        // a size kept on a bigger monitor does not spill out of a smaller one
        let clamped = placement_bounds(super::DialogPlacement::TopLeft, secondary, size(px(3000.), px(1200.)));
        assert_eq!(clamped.size, secondary.size);
        // centered stays centered however big the dialog wants to be
        let clamped = placement_bounds(super::DialogPlacement::Center, secondary, size(px(3000.), px(1200.)));
        assert_eq!(clamped.center(), secondary.center());
        assert_eq!(clamped.size, secondary.size);
        // to open where it was left, but not moved yet: centered
        assert_eq!(placement_bounds(super::DialogPlacement::Last, secondary, want), centered);
    }

    /// Issue 5924: the dialog opens where it was left, and moves in where that lies past the monitor's edges by now.
    #[test]
    fn the_dialog_opens_where_it_was_left() {
        let secondary = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let want = size(px(1100.), px(700.));
        let there = point(px(-1500.), px(120.));
        assert_eq!(left_bounds(there, secondary, want), Bounds::new(there, want));
        assert_eq!(left_bounds(point(px(-300.), px(900.)), secondary, want).origin, point(px(-1100.), px(340.)));
        assert_eq!(left_bounds(point(px(-2500.), px(-80.)), secondary, want).origin, secondary.origin);
        assert_eq!(left_bounds(there, secondary, size(px(3000.), px(1200.))), secondary);
    }
}

/// One candidate starting folder for an Open / Save dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StartCandidate {
    path: String,
    /// True for an auto-jumped active rustyfiles folder (issue 5544): only chosen when confirmed as an existing directory
    /// within a short timeout so an inaccessible or offline folder falls back cleanly instead of stalling the dialog.
    require_confirmed: bool,
}

/// Whether a path from rustyfiles' active tab is a candidate filesystem folder an Open / Save dialog can start in (issue 5544).
/// Virtual locations (Home, Recycle Bin, cloud) already return `None` from `Location::path()`; this also excludes
/// remote FTP/SFTP URLs without touching the disk on the UI thread (archive paths and deleted folders are rejected off-thread
/// by `resolve_start_folder` via `require_confirmed`). Pure.
fn is_usable_active_folder(path: &Path) -> bool {
    !path.as_os_str().is_empty() && !rf_win::ftp::is_remote(path)
}

/// The folders the window may start in, in priority order (the first valid one wins):
/// 1. The folder pinned for this app (`dialog_folders`).
/// 2. When `dialog_auto_jump` is on (`active` is `Some`), the active rustyfiles folder (ahead of any folder set by the calling app).
/// 3. When the app named no folder itself (`folder_from_app == Some(false)`), the folder it last finished in (`dialog_last_folders`).
/// 4. The folder sent by the calling app (`req.folder`). Pure.
///
/// WHY (HANO on Discord, 2026-12-05: "possible to have the file save the previous folder for open and save dialogs?"). Windows' own
/// dialog keeps, per program, the folder it was last used in, and starts there when the program asks for no folder. rustyfiles'
/// window read that memory (the DLL's `GetFolder` fallback) but a pick made in it never updated it, so an app kept opening where
/// Windows' dialog had last been, days ago.
fn start_folders(pinned: Option<String>, active: Option<String>, last: Option<String>, req: &Request) -> Vec<StartCandidate> {
    let mut out: Vec<StartCandidate> = Vec::new();
    if let Some(p) = pinned {
        out.push(StartCandidate { path: p, require_confirmed: false });
    }
    if let Some(a) = active {
        out.push(StartCandidate { path: a, require_confirmed: true });
    }
    if req.folder_from_app == Some(false) {
        if let Some(l) = last {
            out.push(StartCandidate { path: l, require_confirmed: false });
        }
    }
    if let Some(f) = req.folder.clone() {
        out.push(StartCandidate { path: f, require_confirmed: false });
    }
    out
}

/// Picks the first usable starting folder from `candidates`, falling back to `Location::Home`. The candidates are checked side by
/// side, each with its own limit, so that folders which do not answer do not add their limits together (issue 7026). The order still
/// decides: a usable folder is taken only once every folder above it has said no, and nothing below it is waited for. A pinned folder
/// that is slow to answer (a network drive, a WSL distribution) is not passed over for one that answers first.
fn resolve_start_folder(candidates: Vec<StartCandidate>, check: impl Fn(&Path, std::time::Duration) -> Option<bool> + Send + Sync + 'static) -> Location {
    let check = std::sync::Arc::new(check);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, bool)>();
    for (i, c) in candidates.iter().enumerate() {
        let check = check.clone();
        let tx = tx.clone();
        let (path, require_confirmed) = (c.path.clone(), c.require_confirmed);
        std::thread::spawn(move || {
            let p = PathBuf::from(&path);
            let ok = if require_confirmed {
                check(&p, std::time::Duration::from_millis(500)) == Some(true)
            } else {
                // (bounded: a folder on a place that has to wake up first, a WSL distribution, must not hold the dialog's window back)
                check(&p, std::time::Duration::from_secs(2)) != Some(false)
            };
            let _ = tx.send((i, ok));
        });
    }
    drop(tx);
    let mut answered: Vec<Option<bool>> = vec![None; candidates.len()];
    loop {
        // the first folder that has not said no decides: it is taken, or waited for
        let Some(first) = answered.iter().position(|a| *a != Some(false)) else { return Location::Home };
        if answered[first] == Some(true) {
            return Location::Path(PathBuf::from(&candidates[first].path));
        }
        match rx.recv() {
            Ok((i, ok)) => answered[i] = Some(ok),
            Err(_) => return Location::Home,
        }
    }
}

fn start_folder_candidates(req: &Request, cx: &App) -> Vec<StartCandidate> {
    let (pinned, last, auto_jump) = cx.try_global::<crate::settings::Settings>().map_or((None, None, false), |s| {
        let key = app_key(req);
        (s.dialog_folders.get(&key).cloned(), s.dialog_last_folders.get(&key).cloned(), s.dialog_auto_jump)
    });
    let active = if auto_jump {
        crate::workspace::active_folder(cx)
            .filter(|p| is_usable_active_folder(p))
            .map(|p| p.display().to_string())
    } else {
        None
    };
    start_folders(pinned, active, last, req)
}

/// Whether the pointer moves to the OK button when the dialog opens. Only Save: in an Open dialog the first file is
/// selected by itself and the pointer landing on Open invites opening a file nobody chose (issue 2439). Pure.
fn snap_pointer(mode: Mode) -> bool {
    mode == Mode::Save
}

/// The folder a finished pick is remembered by: the folder itself when one was picked, else the folder of the first file.
fn finished_folder(mode: Mode, paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    if mode == Mode::Folder || first.is_dir() { Some(first.clone()) } else { first.parent().map(Path::to_path_buf) }
}

fn open_window(pipe: File, req: Request, start: Location, cx: &mut App) -> bool {
    crate::preview_trace::process_facts("picker: window requested");
    let title = {
        let base = if req.title.trim().is_empty() { mode_title(req.mode).to_string() } else { req.title.clone() };
        if req.app.is_empty() { base } else { format!("{base} — {}", req.app.trim_end_matches(".exe")) }
    };
    let owner = req.owner;
    // On the monitor of the window that asked, as Windows' own dialog is (issue 1022: an app on the second monitor got its Open
    // dialog in the middle of the primary one). Without an owner, or with one whose monitor the toolkit does not list: the primary.
    // Left on another monitor and to open where it was left (issue 5924): there.
    let left = left_at(cx);
    let display = left.map(|(d, _)| d).or_else(|| owner_display(owner, cx));
    // The user's placement preference decides where on that monitor's work area the dialog sits (issue 1022).
    let placement = cx.try_global::<crate::settings::Settings>().map(|s| s.dialog_placement).unwrap_or_default();
    let (area, want) = (display_area(display, cx), picker_size(display, cx));
    let bounds = match left {
        Some((_, at)) => left_bounds(at, area, want),
        None => placement_bounds(placement, area, want),
    };
    let options = gpui::WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        window_min_size: Some(size(px(640.), px(400.))),
        window_background: crate::theme::window_material(WindowBackgroundAppearance::MicaBackdrop),
        ..rf_ui::title_bar::window_options()
    };
    // the folders open in rustyfiles' own windows come along as tabs (issue 226), after the one the dialog starts in, unless that is
    // switched off (issue 7446)
    let start_path = start.path().map(Path::to_path_buf);
    let with_tabs = cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dialog_open_tabs);
    let others: Vec<PathBuf> = if with_tabs { crate::workspace::open_folders(cx) } else { Vec::new() }
        .into_iter()
        .filter(|p| start_path.as_ref().is_none_or(|s| !s.as_os_str().eq_ignore_ascii_case(p.as_os_str())))
        .take(MORE_TABS)
        .collect();
    let pipe = RefCell::new(Some(pipe));
    let shown_hwnd = Rc::new(Cell::new(0isize));
    let sh = shown_hwnd.clone();
    let opened = rf_ui::root::open(options, cx, move |window, cx| {
        window.set_window_title(&title);
        let hwnd = crate::look::window::hwnd_of(window);
        sh.set(hwnd);
        if owner != 0 {
            // stays above the app that asked, like its own dialog would
            rf_win::window::set_owner(hwnd, owner);
        }
        if owner != 0 && rf_win::window::owner_chain_topmost(owner) {
            // the app's window is "always on top" (Prism's Download File dialog): a normal window, however far forward, stays under
            // it. Windows' own dialog would be topmost with its owner, so ours is too (it goes away with the picker).
            let _ = rf_win::window::set_topmost(hwnd, true);
            dialog_log("app picker: owner is always on top, picker made topmost");
        }
        rf_win::window::bring_to_front(hwnd);
        if owner != 0 {
            // setting the owner did not move us above it (see raise_above_owner)
            dialog_log(&format!("app picker: shown, above its owner: {:?}", rf_win::window::is_above(hwnd, owner)));
            raise_off_thread(hwnd);
        }
        let pipe = pipe.borrow_mut().take();
        let uia_title = title.clone();
        cx.new(|cx| {
            let mut ws = Workspace::new(crate::workspace::WindowStart::At(start), None, window, cx);
            for p in others {
                ws.add_quiet_tab(Location::Path(p), window, cx);
            }
            // (the box's own words, shown while it is empty: the strip has no label beside it any more)
            let edit_label = if req.mode == Mode::Folder { t!("Klasör:") } else { t!("Dosya adı:") };
            let hint = edit_label.trim_end_matches(':').to_string();
            let ok_text = ok_label(&req).to_string();
            let (uia_tx, mut uia_rx) = futures::channel::mpsc::unbounded();
            let uia = rf_win::picker_uia::attach(
                hwnd,
                rf_win::picker_uia::PickerUiaConfig {
                    title: uia_title,
                    edit_label: edit_label.to_string(),
                    ok_label: ok_text,
                    cancel_label: t!("İptal").to_string(),
                    initial_name: req.file_name.clone(),
                },
                move |cmd| {
                    let _ = uia_tx.unbounded_send(cmd);
                },
            )
            .map(Rc::new);
            let name = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(req.file_name.clone()));
            let session = Rc::new(PickSession {
                filter_ix: Cell::new(req.filter_index.max(1)),
                req,
                pipe: RefCell::new(pipe),
                name: name.clone(),
                last_selection: RefCell::new(Vec::new()),
                touched: Cell::new(false),
                _sub: RefCell::new(None),
                suggest: RefCell::default(),
                ok_at: Rc::new(Cell::new(None)),
                uia: uia.clone(),
            });
            let sub = cx.subscribe_in(&name, window, |ws: &mut Workspace, input, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::PressEnter { .. } => accept(ws, window, cx),
                    InputEvent::Change => {
                        if let Some(u) = ws.picker().and_then(|s| s.uia.clone()) {
                            u.set_name(&input.read(cx).value());
                        }
                        suggest(ws, cx);
                    }
                    _ => {}
                }
            });
            *session._sub.borrow_mut() = Some(sub);
            if uia.is_some() {
                let ws_weak = cx.entity().downgrade();
                window
                    .spawn(cx, async move |cx| {
                        while let Some(cmd) = uia_rx.next().await {
                            let res = cx.update(|window, cx| {
                                let Some(ws_ent) = ws_weak.upgrade() else { return };
                                match cmd {
                                    rf_win::picker_uia::PickerUiaCmd::SetName(val) => {
                                        let _ = ws_ent.update(cx, |ws, cx| {
                                            if let Some(s) = ws.picker() {
                                                s.touched.set(true);
                                                s.name.update(cx, |st, cx| st.set_value(val, window, cx));
                                            }
                                        });
                                    }
                                    rf_win::picker_uia::PickerUiaCmd::Accept => {
                                        let _ = ws_ent.update(cx, |ws, cx| accept(ws, window, cx));
                                    }
                                    rf_win::picker_uia::PickerUiaCmd::Cancel => {
                                        let _ = ws_ent.update(cx, |ws, _| cancel(ws, window));
                                    }
                                }
                            });
                            if res.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
            }
            let save = session.req.mode == Mode::Save;
            let ok_at = session.ok_at.clone();
            ws.set_picker(Rc::clone(&session), window, cx);
            // Windows' "Snap To" (Mouse settings: "Automatically move pointer to the default button in a dialog box"): its own Open
            // and Save dialogs put the pointer on their Open / Save button, and a browser's "Save as" through ours did not (issue 148,
            // "this works for deleting or renaming items, but not ... when the save download window appears"). Once the dialog is
            // drawn and in place, as the app's own questions do (`prompt::show`).
            if snap_pointer(session.req.mode) && rf_win::sysparams::snap_to_default_button() {
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                        let _ = cx.update(|window, _| {
                            let Some(b) = ok_at.get() else { return };
                            let k = window.scale_factor();
                            let c = b.center();
                            rf_win::sysparams::put_pointer_in(crate::look::window::hwnd_of(window), (f32::from(c.x) * k).round() as i32, (f32::from(c.y) * k).round() as i32);
                        });
                    })
                    .detach();
            }
            // Save: the name is what the user came to type, so the box has the keyboard with the whole name selected, as in Windows'
            // own dialog; nothing had it, and typing went nowhere (Discord, 2026-11-23). On the next frame: a focus target that is
            // not part of the frame being drawn is dropped by GPUI.
            if save {
                cx.on_next_frame(window, move |_, window, cx| select_name(&name, window, cx));
            } else {
                // Open / pick a folder: the list has the keyboard, as in Windows' own dialog: the arrows move in it, Enter opens a
                // folder, and Enter on nothing is the OK button (issue 1237: with nothing focused, Enter went nowhere and "Select
                // Folder" needed the mouse)
                let view = ws.active_view();
                cx.on_next_frame(window, move |_, window, cx| {
                    view.read(cx).focus_handle(cx).focus(window, cx);
                });
            }
            crate::preview_trace::mark("picker: workspace built");
            ws
        })
    });
    let picker = match opened {
        Ok(picker) => picker,
        Err(e) => {
            log::error!("picker window: {e:#}");
            return false;
        }
    };
    // The app that asked can go away while its dialog is up (it crashed, or was ended): its window goes with it, and the dialog
    // stayed on the screen with nobody left to answer (seen on 2026-12-04, with a test program closed under its Open dialog: two
    // such windows were still there minutes later). Windows closes a dialog with its owner; ours belongs to another process, so
    // it looks for the owner itself and leaves with it.
    if owner != 0 {
        let shown = shown_hwnd.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let hwnd = shown.get();
                if hwnd != 0 && !rf_win::window::exists(hwnd) {
                    break;
                }
                if !rf_win::window::exists(owner) {
                    dialog_log("app picker: the window that asked is gone, the picker closes");
                    let (handle, workspace) = &picker;
                    let _ = handle.update(cx, |_, window, cx| workspace.update(cx, |ws, _| cancel(ws, window)));
                    break;
                }
            }
        })
        .detach();
    }
    // Asked from a background process (Chrome's file dialog helper), Windows may refuse the
    // switch while the window is still being shown: try again once it is on screen.
    cx.spawn(async move |cx| {
        let mut waited = 0;
        let mut retries = 0;
        for ms in [50u64, 250, 600, 1200] {
            cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
            waited += ms;
            let hwnd = shown_hwnd.get();
            if !should_retry_picker_front(hwnd, rf_win::window::foreground(), rf_win::window::app_in_front()) {
                break;
            }
            log::info!("picker: not in front after {ms} ms, bringing it forward");
            retries += 1;
            rf_win::window::bring_to_front(hwnd);
        }
        let hwnd = shown_hwnd.get();
        // next to the dialog DLL's own lines: a picker that opened behind is visible there
        dialog_log(&format!(
            "app picker: owner 0x{owner:x}, in front: {}, {retries} retries in {waited} ms",
            hwnd != 0 && rf_win::window::is_foreground(hwnd)
        ));
        // Chrome: the picker is in front at first, yet users find it behind Chrome afterwards.
        // For the next 10 s, every change of what is in front, whether the picker still has its
        // owner and lies above it: which window takes over, and when, is in the log.
        let mut last = String::new();
        let mut lines = 0;
        let mut t = waited;
        while hwnd != 0 && t < 10_000 && lines < 20 {
            cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            t += 100;
            if !rf_win::window::exists(hwnd) {
                dialog_log(&format!("app picker: closed at {t} ms"));
                break;
            }
            // The app hides the window it asked from, and the picker with it (issue 8237, Dia's about:blank download window).
            if owner != 0 && rf_win::window::show_without_cloaked_owner(hwnd) {
                dialog_log(&format!("app picker at {t} ms: its owner is cloaked and hid the picker too, shown without an owner"));
                rf_win::window::bring_to_front(hwnd);
            }
            // For the first seconds, whoever puts the app back over the picker (the app's own
            // activation, a late show) is answered: the picker goes back above it — unless another
            // window of ours (such as a newly opened main window, issue 658) now holds the front.
            if owner != 0 && t <= 3_000 && !rf_win::window::app_in_front() && rf_win::window::is_above(hwnd, owner) == Some(false) {
                dialog_log(&format!("app picker at {t} ms: under its owner again, raised"));
                raise_off_thread(hwnd);
            }
            let front = rf_win::window::foreground();
            let state = format!(
                "front {}, picker's owner 0x{:x}, picker above its owner: {:?}",
                if front == hwnd { "picker".to_string() } else { rf_win::window::describe(front) },
                rf_win::window::owner_of(hwnd),
                if owner != 0 { rf_win::window::is_above(hwnd, owner) } else { None },
            );
            if state != last {
                dialog_log(&format!("app picker at {t} ms: {state}"));
                last = state;
                lines += 1;
            }
        }
    })
    .detach();
    true
}

/// Whether the picker's startup retry loop should keep pulling the dialog back to the front.
/// Stops once the picker itself or another window of our own process (such as a newly opened
/// RustyFiles window from "Open in New Window", issue 658) already holds the foreground.
fn should_retry_picker_front(picker_hwnd: isize, front_hwnd: isize, front_is_our_app: bool) -> bool {
    picker_hwnd != 0 && front_hwnd != picker_hwnd && !front_is_our_app
}

#[cfg(test)]
mod front_retry_tests {
    use super::should_retry_picker_front;

    #[test]
    fn stops_retrying_once_picker_or_another_rustyfiles_window_is_in_front() {
        assert!(!should_retry_picker_front(0, 100, false), "invalid picker hwnd");
        assert!(!should_retry_picker_front(42, 42, true), "picker itself is foreground");
        assert!(!should_retry_picker_front(42, 99, true), "another RustyFiles window is foreground");
        assert!(should_retry_picker_front(42, 99, false), "host app or another app is foreground");
        assert!(should_retry_picker_front(42, 0, false), "nothing is foreground");
    }
}

/// Raises the picker above its owner on a short-lived thread: the owner moves with it, and a
/// hung owner would block the caller (measured: 7.7 s), here the whole file manager.
fn raise_off_thread(hwnd: isize) {
    let _ = std::thread::Builder::new().name("picker-raise".into()).spawn(move || rf_win::window::raise_above_owner(hwnd));
}

/// The selected entries of the current folder, with whether each is a folder.
fn selection(ws: &Workspace, cx: &App) -> Vec<(PathBuf, bool)> {
    ws.active_view().read(cx).picker_selection_with_kind(cx)
}

fn names_text(paths: &[PathBuf]) -> String {
    let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match paths {
        [one] => name(one),
        _ => paths.iter().map(|p| format!("\"{}\"", name(p))).collect::<Vec<_>>().join(" "),
    }
}

/// `"a.txt" "b.txt"` or `a.txt` → names.
fn parse_names(text: &str) -> Vec<String> {
    let t = text.trim();
    if !t.contains('"') {
        return if t.is_empty() { Vec::new() } else { vec![t.to_string()] };
    }
    t.split('"').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// The shortcut a name typed into the file name box may mean: the name itself when it ends in `.lnk`, else the name with `.lnk` after
/// it ("Projects" for "Projects.lnk", as Windows' own dialog takes it). Whether that file is there is asked by the caller. `None` for
/// no name or several. Pure.
fn typed_shortcut(dir: Option<&Path>, text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.contains('"') {
        return None;
    }
    let p = resolve(dir, text)?;
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        return Some(p);
    }
    let mut name = p.file_name()?.to_os_string();
    name.push(".lnk");
    Some(p.with_file_name(name))
}

fn resolve(dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    dir.map(|d| d.join(name))
}

/// The extension a typed name without one gets when saving: the chosen file type's (issue 424: "JPEG" chosen and "photo" typed
/// came back as photo.png, the app's default), else the app's default, else none ("All files").
pub(crate) fn save_ext(spec: &str, default_ext: &str) -> Option<String> {
    // (an app may give its default with the dot, ".prproj", which Windows' dialog takes as well: with it the name came out as
    // "meow..prproj", issue 2775)
    let default_ext = default_ext.trim().trim_start_matches('.');
    first_ext(spec).or_else(|| (!default_ext.is_empty()).then(|| default_ext.to_string()))
}

/// Whether a name being saved gets the file type's extension: it has none, or what follows its last dot is neither one of the chosen
/// type's extensions nor a type Windows knows (`known`). Outlook's "…_v2.0.xlsx" came to the box as "…_v2.0", whose ".0" counted as
/// an extension, and the attachment was saved with none (issue 2567).
pub(crate) fn adds_type_ext(typed: Option<&str>, spec: &str, known: impl Fn(&str) -> bool) -> bool {
    let Some(ext) = typed.filter(|e| !e.is_empty()) else { return true };
    let of_type = spec.split(';').map(str::trim).filter_map(|p| p.strip_prefix("*.")).any(|e| e.eq_ignore_ascii_case(ext));
    !of_type && !known(ext)
}

/// The name box's text after the file type changed from `old` to `new`, as Windows' own dialog does it: a name ending in one of the
/// old type's extensions gets the new type's first one ("photo.png" → "photo.jpg"). `None`: the text stays (no extension, one of
/// another type, or a type with no extension of its own such as "All files").
pub(crate) fn renamed_for_type(name: &str, old: &str, new: &str) -> Option<String> {
    let to = first_ext(new)?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.eq_ignore_ascii_case(&to) {
        return None;
    }
    let of_old = old.split(';').map(str::trim).filter_map(|p| p.strip_prefix("*.")).any(|e| e.eq_ignore_ascii_case(ext));
    of_old.then(|| format!("{stem}.{to}"))
}

/// Those of `names` that begin with `typed`, whatever the capitals: files, then folders, each in the list's order. None when the
/// only one is typed out already.
fn suggested<'a>(names: impl Iterator<Item = (&'a str, bool)> + Clone, typed: &str) -> Vec<(String, bool)> {
    let typed = typed.trim_start().to_lowercase();
    let begins = |name: &str| {
        let mut n = name.chars().flat_map(char::to_lowercase);
        typed.chars().all(|c| n.next() == Some(c))
    };
    let of = |dirs: bool| names.clone().filter(move |(_, dir)| *dir == dirs);
    let found: Vec<(String, bool)> = of(false).chain(of(true)).filter(|(n, _)| !typed.is_empty() && begins(n)).take(SUGGESTED).map(|(n, dir)| (n.to_string(), dir)).collect();
    match found.as_slice() {
        [(one, _)] if one.to_lowercase() == typed => Vec::new(),
        _ => found,
    }
}

/// Offers names for what was just typed in the name box. They come from the listing on screen, so the file type has sorted them
/// out already and nothing is read from the disk.
fn suggest(ws: &Workspace, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let view = ws.active_view().read(cx);
    let dir = view.current_dir();
    let names = match dir {
        Some(_) => suggested(view.visible.iter().map(|&ei| view.entry(ei)).map(|e| (&*e.name, e.is_dir())), &s.name.read(cx).value()),
        None => Vec::new(),
    };
    s.suggest.replace(Suggest { names, at: None, dir });
    cx.notify();
}

/// Puts a suggestion into the name box; the list goes away with it.
fn take_suggestion(s: &PickSession, ix: usize, window: &mut Window, cx: &mut App) {
    if let Some((name, _)) = s.suggest.take().names.into_iter().nth(ix) {
        s.name.update(cx, |st, cx| {
            st.set_value(name, window, cx);
            st.focus(window, cx);
        });
    }
}

/// Tab in the name box: takes the highlighted suggestion or the first one; when saving only a highlighted one, or a new name would
/// turn into that of a file that exists. Whether it took one.
pub(crate) fn suggest_tab(s: &PickSession, window: &mut Window, cx: &mut App) -> bool {
    let first = (s.req.mode != Mode::Save && !s.suggest.borrow().names.is_empty()).then_some(0);
    let Some(at) = s.suggest.borrow().at.or(first) else { return false };
    take_suggestion(s, at, window, cx);
    true
}

/// A key in the name box while names are offered: the arrows walk them (the name goes into the box, as in the address bar), Escape
/// closes the list. Whether the key was one of these.
pub(crate) fn suggest_key(s: &PickSession, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Workspace>) -> bool {
    let (n, at) = (s.suggest.borrow().names.len(), s.suggest.borrow().at);
    let m = &ev.keystroke.modifiers;
    if n == 0 || m.modified() || m.shift {
        return false;
    }
    match ev.keystroke.key.as_str() {
        key @ ("down" | "up") => {
            let to = if key == "down" { at.map_or(0, |i| (i + 1) % n) } else { at.map_or(n - 1, |i| (i + n - 1) % n) };
            s.suggest.borrow_mut().at = Some(to);
            let name = s.suggest.borrow().names[to].0.clone();
            s.name.update(cx, |st, cx| st.set_value(name, window, cx));
        }
        "escape" => drop(s.suggest.take()),
        _ => return false,
    }
    cx.notify();
    true
}

/// The list of suggestions, over the name box (the box is at the window's bottom).
fn suggestions(s: &Rc<PickSession>, p: &Palette) -> Option<AnyElement> {
    use rf_ui::IconName as L;
    let shown = s.suggest.borrow();
    if shown.names.is_empty() {
        return None;
    }
    let rows = shown.names.iter().enumerate().map(|(i, (name, dir))| {
        let s = s.clone();
        h_flex()
            .id(("pick-suggest", i))
            .mx_1()
            .px_2()
            .h(px(28.))
            .gap_2()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .when(shown.at == Some(i), |d| d.bg(p.selection))
            .hover(|d| d.bg(p.hover))
            .cursor_pointer()
            .child(Icon::new(if *dir { L::Folder } else { L::File }).size(icon::SM).text_color(if *dir { p.accent } else { p.text_secondary }))
            .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name.clone()))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                take_suggestion(&s, i, window, cx);
                window.refresh();
            })
    });
    let list = v_flex()
        .absolute()
        .bottom(px(38.))
        .left_0()
        .right_0()
        .py_1()
        .rounded(theme::RADIUS)
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .shadow_lg()
        .children(rows);
    Some(deferred(list).with_priority(2).into_any_element())
}

/// Keeps the name box in step with the selection (files when opening or saving, a folder when
/// picking one).
fn sync_name(ws: &Workspace, s: &PickSession, window: &mut Window, cx: &mut App) {
    let sel = selection(ws, cx);
    let wanted: Vec<PathBuf> = sel.iter().filter(|(_, dir)| *dir == (s.req.mode == Mode::Folder)).map(|(p, _)| p.clone()).collect();
    // An app that takes a folder too: a folder selected after a file takes the file's name out of the box, so that the box and the
    // button ("Select Folder") do not say two things.
    if takes_folders(&s.req) && matches!(sel.as_slice(), [(_, true)]) && !s.last_selection.borrow().is_empty() {
        s.last_selection.borrow_mut().clear();
        s.name.update(cx, |st, cx| st.set_value("", window, cx));
        return;
    }
    if s.req.mode == Mode::Save && !s.touched.get() {
        // (taken as seen: only a selection the user makes from now on fills the box)
        *s.last_selection.borrow_mut() = wanted;
        return;
    }
    // A shortcut filtered out after its target was read must not come back through the suggested name as a typed file.
    if s.req.mode == Mode::Open && wanted.len() < s.last_selection.borrow().len()
        && s.last_selection.borrow().iter().any(|p| ws.active_view().read(cx).hides_picker_link(p))
    {
        let previous = s.last_selection.replace(wanted.clone());
        if s.name.read(cx).value().as_str() == names_text(&previous) {
            s.name.update(cx, |st, cx| st.set_value(names_text(&wanted), window, cx));
        }
        return;
    }
    if wanted.is_empty() || *s.last_selection.borrow() == wanted {
        return;
    }
    *s.last_selection.borrow_mut() = wanted.clone();
    let text = names_text(&wanted);
    s.name.update(cx, |st, cx| st.set_value(text, window, cx));
}

/// Changing type on Home can hide some or all checked files. Update the suggested names only if the user kept them.
fn recent_name_after_type_change(ws: &Workspace, window: &mut Window, cx: &mut App) {
    let Some(s) = ws.picker() else { return };
    if s.req.mode != Mode::Open || s.last_selection.borrow().is_empty() || !matches!(ws.active_view().read(cx).location(), Location::Home) {
        return;
    }
    let files: Vec<_> = selection(ws, cx).into_iter().filter(|(_, dir)| !dir).map(|(path, _)| path).collect();
    if files.len() < s.last_selection.borrow().len() {
        let previous = s.last_selection.replace(files.clone());
        if s.name.read(cx).value().as_str() == names_text(&previous) {
            s.name.update(cx, |st, cx| st.set_value(names_text(&files), window, cx));
        }
    }
}

/// The files of a finished pick that go to the recent items, as they do from Windows' own dialog: opened and saved files, unless the
/// app asked for none. Pure.
fn recent_files(req: &Request, paths: &[PathBuf]) -> Vec<PathBuf> {
    if req.not_recent || req.mode == Mode::Folder { Vec::new() } else { paths.to_vec() }
}

/// The longest the picker stays for writing the recent items, its window off the screen already.
const RECENT_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

fn finish(ws: &mut Workspace, paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let mut recent = Vec::new();
    if let Some(s) = ws.picker() {
        recent = recent_files(&s.req, &paths);
        let key = app_key(&s.req);
        if let Some(dir) = finished_folder(s.req.mode, &paths).filter(|_| !key.is_empty()) {
            crate::settings::update(cx, move |st| {
                st.dialog_last_folders.insert(key, dir.display().to_string());
            });
        }
        s.answer(Response { ok: true, paths: paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(), filter_index: s.filter_ix.get(), windows: false });
    }
    Workspace::hide_window(window);
    Workspace::release_preview_host(window);
    if recent.is_empty() {
        window.remove_window();
        return;
    }
    // Windows' own dialog puts the file in the recent items itself; ours did not, so a browser's download saved outside Downloads was
    // nowhere in Home's Recent. The window, off the screen already, is taken away only after that (it waits briefly): a rustyfiles
    // started only for this dialog ends with its window. Not waited for here: the other windows are drawn by this thread.
    let noted = cx.background_spawn(async move {
        rf_win::sta::call(RECENT_LIMIT, move || recent.iter().for_each(|p| rf_win::shell::note_recent(p)));
    });
    window
        .spawn(cx, async move |cx| {
            noted.await;
            let _ = cx.update(|window, _| window.remove_window());
        })
        .detach();
}

pub(crate) fn cancel(ws: &mut Workspace, window: &mut Window) {
    answer_cancel(ws);
    Workspace::hide_window(window);
    Workspace::release_preview_host(window);
    window.remove_window();
}

/// The window is closing anyway (X, Alt+F4): just tell the app.
pub(crate) fn answer_cancel(ws: &mut Workspace) {
    if let Some(s) = ws.picker() {
        s.answer(Response { ok: false, paths: Vec::new(), filter_index: s.filter_ix.get(), windows: false });
    }
}

/// Files opened in the window (double click, Enter on the list). None: Enter on the list with nothing selected, which is the OK
/// button (issue 1237).
pub(crate) fn picked(ws: &mut Workspace, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    if paths.is_empty() {
        return accept(ws, window, cx);
    }
    match s.req.mode {
        Mode::Folder => {}
        Mode::Open => {
            let paths = if s.req.multi { paths } else { paths.into_iter().take(1).collect() };
            finish(ws, paths, window, cx);
        }
        // saving over an existing file: the same question as the button
        Mode::Save => {
            if let Some(p) = paths.into_iter().next() {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                s.name.update(cx, |st, cx| st.set_value(name, window, cx));
                accept(ws, window, cx);
            }
        }
    }
}

/// OK button / Enter in the name box.
/// Whether every part of `target` after its drive or share is a name Windows allows: none of `: * ? " < > |`, and not ending in a dot
/// or a space (File Explorer's and Windows' own dialog's rule).
fn valid_save_target(target: &Path) -> bool {
    target.components().all(|c| match c {
        std::path::Component::Normal(n) => {
            let n = n.to_string_lossy();
            !n.contains([':', '*', '?', '"', '<', '>', '|']) && !n.ends_with('.') && !n.ends_with(' ')
        }
        _ => true,
    })
}

/// Whether the folder a file is to be saved in is surely not there. One that cannot be asked about (no permission, a server that does
/// not answer) is left to the app. A name that ends in a slash is a folder's itself ("Invoices\").
fn save_folder_missing(target: &Path) -> bool {
    let names_folder = target.to_string_lossy().ends_with(std::path::is_separator);
    let dir = if names_folder { Some(target) } else { target.parent() };
    dir.is_some_and(|dir| match std::fs::metadata(dir) {
        Ok(found) => !found.is_dir(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    })
}

pub(crate) fn accept(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    s.suggest.take();
    // A name typed in the file name box that is a shortcut's ("Projects" with Projects.lnk here): one to a folder goes there, as in
    // Windows' own dialog (a sponsor's mail, 2026-12-07: a folder of shortcuts to get around with, and the save made
    // "Projects.lnk.pdf" in it). The link is read off the UI thread; anything else goes on as typed.
    if !matches!(s.req.mode, Mode::Folder) {
        let view = ws.active_view().read(cx);
        let dir = if s.req.mode == Mode::Save { view.save_dir() } else { view.current_dir() };
        let text = s.name.read(cx).value().trim().to_string();
        if let Some(link) = typed_shortcut(dir.as_deref(), &text).filter(|l| l.is_file()) {
            cx.spawn_in(window, async move |ws, cx| {
                let folder = cx.background_executor().spawn(async move { crate::folder_view::picker_shortcut_location(&link) }).await;
                let _ = ws.update_in(cx, |ws, window, cx| match folder {
                    Some(to) => open_typed_location(ws, &s, to, window, cx),
                    None => accept_as_typed(ws, window, cx),
                });
            })
            .detach();
            return;
        }
    }
    accept_as_typed(ws, window, cx);
}

/// What the name box holds after the folder typed into it was opened: in a Save dialog the name the app gave, with the chosen type's
/// extension (#2507). Pure.
fn name_after_folder(req: &Request, filter_ix: u32) -> String {
    if req.mode != Mode::Save {
        return String::new();
    }
    let spec = |ix: u32| req.filters.get(ix.saturating_sub(1) as usize).map_or("", |f| f.spec.as_str());
    renamed_for_type(&req.file_name, spec(req.filter_index), spec(filter_ix)).unwrap_or_else(|| req.file_name.clone())
}

/// The keyboard goes to the name box, with the name selected. The extension too: left behind a folder's name typed there, it made a
/// file's name of it (#2507). A name typed without one gets it back ([`save_ext`]).
fn select_name(name: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    name.update(cx, |s, cx| {
        let all = 0..s.value().len();
        s.focus(window, cx);
        s.set_selected_range(all, cx);
    });
}

/// Goes to a folder named in the name box.
fn open_typed_folder(ws: &mut Workspace, s: &PickSession, to: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    open_typed_location(ws, s, Location::Path(to), window, cx);
}

fn open_typed_location(ws: &mut Workspace, s: &PickSession, to: Location, window: &mut Window, cx: &mut Context<Workspace>) {
    ws.active_view().update(cx, |v, cx| v.navigate(to, cx));
    let name = name_after_folder(&s.req, s.filter_ix.get());
    let back = !name.is_empty();
    s.name.update(cx, |st, cx| st.set_value(name, window, cx));
    if back {
        // nothing is picked in this folder yet: a file the list selects by itself must not take the name's place
        s.touched.set(false);
        select_name(&s.name, window, cx);
    }
}

/// [`accept`] for the name as typed (no shortcut to follow).
fn accept_as_typed(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let view = ws.active_view();
    let dir = if s.req.mode == Mode::Save { view.read(cx).save_dir() } else { view.read(cx).current_dir() };
    let text = s.name.read(cx).value().trim().to_string();
    let sel = selection(ws, cx);
    match s.req.mode {
        Mode::Folder => {
            let chosen = match sel.as_slice() {
                [(p, true)] => Some(p.clone()),
                _ => resolve(dir.as_deref(), &text).filter(|p| !text.is_empty() && p.is_dir()).or(dir),
            };
            match chosen {
                Some(p) => finish(ws, vec![p], window, cx),
                None => tell(t!("Bir klasöre girin ya da bir klasör seçin."), window, cx),
            }
        }
        Mode::Open => {
            // (an app that takes a folder as well, such as IntelliJ IDEA opening a project)
            if let Some(folder) = folder_choice(takes_folders(&s.req), &sel, &text, dir.as_deref()) {
                return finish(ws, vec![folder], window, cx);
            }
            let files: Vec<PathBuf> = sel.iter().filter(|(_, d)| !d).map(|(p, _)| p.clone()).collect();
            if !files.is_empty() && text == names_text(&files) {
                return finish(ws, if s.req.multi { files } else { files.into_iter().take(1).collect() }, window, cx);
            }
            let names = parse_names(&text);
            if names.is_empty() {
                if let [(p, true)] = sel.as_slice() {
                    open_typed_folder(ws, &s, p.clone(), window, cx);
                }
                return;
            }
            let targets: Vec<PathBuf> = names.iter().filter_map(|n| resolve(dir.as_deref(), n)).collect();
            if let [one] = targets.as_slice() {
                if one.is_dir() {
                    return open_typed_folder(ws, &s, one.clone(), window, cx);
                }
            }
            if targets.is_empty() || targets.iter().any(|t| !t.is_file()) {
                return tell(t!("Dosya bulunamadı. Adı ve klasörü denetleyin."), window, cx);
            }
            finish(ws, if s.req.multi { targets } else { targets.into_iter().take(1).collect() }, window, cx);
        }
        Mode::Save => {
            if text.is_empty() {
                return;
            }
            let Some(mut target) = resolve(dir.as_deref(), &text) else {
                return tell(t!("Önce kaydedilecek klasörü açın."), window, cx);
            };
            if target.is_dir() {
                return open_typed_folder(ws, &s, target, window, cx);
            }
            // a name Windows does not allow: said here, the dialog stays open (issue 1315: "Paper title: subtitle.pdf" was handed to the
            // browser, which saved nothing and said nothing; a colon even names an NTFS stream)
            if !valid_save_target(&target) {
                return tell(t!("Dosya adı şu karakterleri içeremez: \\ / : * ? \" < > | ve nokta ile bitemez."), window, cx);
            }
            // The dialog stays open, as Windows' own does (with FOS_PATHMUSTEXIST off too): the app was given a file in a folder that is
            // not there, and had to cope with that after the dialog was gone.
            if save_folder_missing(&target) {
                return tell(t!("Klasör bulunamadı. Yolu denetleyin."), window, cx);
            }
            let typed_ext = target.extension().map(|e| e.to_string_lossy().into_owned());
            if adds_type_ext(typed_ext.as_deref(), &s.patterns(), rf_win::shell::is_known_ext)
                && let Some(ext) = save_ext(&s.patterns(), &s.req.default_ext)
            {
                // (added after the whole name: "report_v2.0" becomes "report_v2.0.xlsx", not "report_v2.xlsx")
                let mut name = target.file_name().unwrap_or_default().to_os_string();
                name.push(format!(".{ext}"));
                target.set_file_name(name);
            }
            if target.exists() && s.req.overwrite_prompt {
                confirm_overwrite(target, window, cx);
                return;
            }
            finish(ws, vec![target], window, cx);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddressFileAction {
    Finish(PathBuf),
    ConfirmOverwrite { target: PathBuf, parent: Option<PathBuf>, name: String },
    Navigate(PathBuf),
}

pub(crate) fn address_file_action(mode: Mode, overwrite_prompt: bool, path: PathBuf) -> AddressFileAction {
    match mode {
        Mode::Open => AddressFileAction::Finish(path),
        Mode::Save if !overwrite_prompt => AddressFileAction::Finish(path),
        Mode::Save => AddressFileAction::ConfirmOverwrite {
            parent: path.parent().map(Path::to_path_buf),
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            target: path,
        },
        Mode::Folder => AddressFileAction::Navigate(path.parent().map(Path::to_path_buf).unwrap_or(path)),
    }
}

pub(crate) fn pick_address_file(ws: &mut Workspace, tab: Entity<FolderView>, path: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    match address_file_action(s.req.mode, s.req.overwrite_prompt, path) {
        AddressFileAction::Finish(target) => finish(ws, vec![target], window, cx),
        AddressFileAction::ConfirmOverwrite { target, parent, name } => {
            if let Some(parent) = parent {
                let same_dir = tab.read(cx).current_dir().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(parent.as_os_str()));
                if same_dir {
                    if !name.is_empty() {
                        tab.update(cx, |v, cx| v.select_now(name.clone(), cx));
                    }
                } else {
                    if !name.is_empty() {
                        tab.update(cx, |v, _| v.set_reselect(name.clone()));
                    }
                    tab.update(cx, |v, cx| v.navigate(Location::Path(parent), cx));
                }
            }
            s.touched.set(true);
            *s.last_selection.borrow_mut() = vec![target.clone()];
            s.name.update(cx, |st, cx| st.set_value(name, window, cx));
            confirm_overwrite(target, window, cx);
        }
        AddressFileAction::Navigate(dir) => {
            tab.update(cx, |v, cx| v.navigate(Location::Path(dir), cx));
            if ws.active_view() == tab {
                ws.focus_active(window, cx);
            }
        }
    }
}

fn confirm_overwrite(target: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ws_handle = cx.entity().downgrade();
    let t2 = target.clone();
    crate::prompt::show(
        format!("{name} {}", t!("zaten var.")),
        Some(t!("Değiştirmek istiyor musunuz?").to_string()),
        None,
        vec![
            crate::prompt::Button::new(t!("Değiştir"), crate::prompt::Kind::Primary, move |_, window, cx| {
                if let Some(ws) = ws_handle.upgrade() {
                    let p = t2.clone();
                    ws.update(cx, |ws, cx| finish(ws, vec![p], window, cx));
                }
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

fn tell(msg: &str, window: &mut Window, cx: &mut App) {
    crate::prompt::show(msg.to_string(), None, None, vec![crate::prompt::Button::new(t!("Tamam"), crate::prompt::Kind::Primary, |_, _, _| Ok(()))], window, cx);
}

/// The gap in the bottom row and the least width of its two buttons, in a strip `strip_w` wide: the usual ones while the row has
/// room for them (three square buttons and a file type of 140 px beside them), less in a narrow window whose sidebar is open. The
/// strip is what the sidebar leaves of the window, and there Cancel went past the edge (issue 4350). Pure, in logical pixels.
fn footer_fit(strip_w: f32) -> (f32, f32) {
    let gap = if strip_w < 480. { 6. } else { 12. };
    (gap, ((strip_w - 32. - 3. * 36. - 6. * gap - 140.) / 2.).clamp(64., FOOTER_BUTTON_W))
}

const FOOTER_BUTTON_W: f32 = 104.;

/// The strip at the bottom of the window, `strip_w` wide.
pub(crate) fn footer(ws: &mut Workspace, s: &Rc<PickSession>, p: &Palette, strip_w: f32, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    sync_name(ws, s, window, cx);
    // the names offered go with the keyboard, and with the folder they are in
    if !s.name.read(cx).focus_handle(cx).is_focused(window) || ws.active_view().read(cx).current_dir() != s.suggest.borrow().dir {
        s.suggest.take();
    }
    // the button says what it will do: the app's own words for a folder while a folder is what OK answers with
    let ok: SharedString = {
        let dir = ws.active_view().read(cx).current_dir();
        let typed = s.name.read(cx).value().to_string();
        match folder_choice(takes_folders(&s.req), &selection(ws, cx), &typed, dir.as_deref()) {
            Some(_) => s.req.folder_label.replace('&', "").into(),
            None => ok_label(&s.req),
        }
    };
    // file type: a select box, like the ones in Settings
    let filter = (!s.req.filters.is_empty() && s.req.mode != Mode::Folder).then(|| {
        let current: SharedString =
            s.req.filters.get(s.filter_ix.get().saturating_sub(1) as usize).map(|f| f.name.clone()).unwrap_or_default().into();
        let me = cx.entity().downgrade();
        let filters = s.req.filters.clone();
        let sel = s.filter_ix.get();
        // 36 px like the name field and the buttons beside it; as wide as its column, not over the button beside it (issue 4350)
        div().w(px(240.)).flex_shrink(1.).min_w(px(64.)).child(crate::select_box::select_box_fill("pick-filter", p, current, 36., move |_| {
            filters
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let me = me.clone();
                    crate::select_box::Choice::new(f.name.clone(), sel == i as u32 + 1, move |window, cx| {
                        if let Some(ws) = me.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.set_pick_filter(i as u32 + 1, window, cx);
                                recent_name_after_type_change(ws, window, cx);
                            });
                        }
                    })
                })
                .collect()
        }))
    });
    let (gap, button_w) = footer_fit(strip_w);
    let tight = button_w < FOOTER_BUTTON_W;
    let button = |id: &'static str, label: SharedString, primary: bool| {
        rf_ui::a11y::button(div().id(id), label.clone())
            .h(px(36.))
            .min_w(px(button_w))
            .px_4()
            .when(tight, |d| d.px_2())
            .flex()
            .flex_shrink(if tight { 1. } else { 0. })
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .cursor_pointer()
            .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).font_weight(FontWeight::SEMIBOLD).hover(|d| d.opacity(0.9)))
            .when(!primary, |d| d.border_1().border_color(p.border).bg(p.card_bg).hover(|d| d.bg(p.hover)))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
    };
    // Two rows, as Windows' own dialog has them: the name over the whole width (it had what the type box and the buttons left over,
    // less its label), then the window's switches, the file type, and the buttons at the right.
    //   [ 🗎 name ……………………………………………………… ]
    //   [pin][Windows]  [ file type ▾ ]        [ Save ] [ Cancel ]
    use rf_ui::IconName as L;
    let icon = if s.req.mode == Mode::Folder { L::Folder } else { L::File };
    let prefix = div().pl_1().pr_1().text_color(p.text_secondary).child(Icon::new(icon).size(px(15.)));
    let name_row = h_flex()
        .w_full()
        .h(px(36.))
        .px_2()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .bg(p.hover)
        .border_1()
        .border_color(p.border)
        .child(div().flex_1().min_w_0().child(
            // (right-to-left names: the selection lit where the letters are, as in the other boxes, #2015)
            crate::text_menu::input(&s.name).appearance(false).prefix(prefix),
        ))
        .relative()
        .key_context(crate::actions::PICK_NAME_CTX)
        .child(uia_place(s, rf_win::picker_uia::PickerPart::Name))
        .children(suggestions(s, p));
    let quick_jump_btn = rf_ui::a11y::button(div().id("pick-quick-jump"), t!("Quick jump (Ctrl+G)"))
        .size(px(36.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .border_1()
        .border_color(p.border)
        .bg(p.card_bg)
        .hover(|d| d.bg(p.hover))
        .child(Icon::new(L::FolderOpen).size(icon::MD).text_color(p.text_secondary))
        .tooltip(|_, cx| rf_ui::tooltip::label(t!("Quick jump (Ctrl+G)"), cx))
        .on_click(cx.listener(|ws, _, window, cx| ws.toggle_quick_jump(window, cx)));
    let action_row = h_flex()
        .w_full()
        .gap(px(gap))
        .items_center()
        .children(start_pin(ws, s, p, cx))
        .children(windows_dialog_button(s, p, cx))
        .child(quick_jump_btn)
        .children(filter)
        .child(div().flex_1())
        .child({
            // (where it is drawn, for "Snap To")
            let at = s.ok_at.clone();
            button("pick-ok", ok, true)
                .relative()
                .child(canvas(move |b, _, _| at.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .child(uia_place(s, rf_win::picker_uia::PickerPart::Accept))
                .on_click(cx.listener(|ws, _, window, cx| accept(ws, window, cx)))
        })
        .child(
            button("pick-cancel", t!("İptal").into(), false)
                .relative()
                .child(uia_place(s, rf_win::picker_uia::PickerPart::Cancel))
                .on_click(cx.listener(|ws, _, window, _| cancel(ws, window))),
        );
    v_flex()
        .w_full()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .gap_2p5()
        .border_t_1()
        .border_color(p.divider)
        // over glass this strip (name field, file type, buttons) has a wash of its own, as the window's layers are thin there
        .bg(p.bar_bg)
        .child(name_row)
        .child(action_row)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // not `super::*`: gpui's `test` macro would shadow the built-in one
    use super::{SUGGESTED, adds_type_ext, folder_choice, name_after_folder, names_text, parse_names, renamed_for_type, resolve, save_ext, save_folder_missing, suggested, typed_shortcut, valid_save_target};

    /// A name typed into the file name box may be a shortcut's (a folder of shortcuts to get around with, as in Windows' own
    /// dialog): "Projects" names "Projects.lnk" when there is one, and "Projects.lnk" itself; a path too.
    #[test]
    fn names_that_begin_with_the_typed_text_are_offered() {
        let here = [("Invoices", true), ("inventory", true), ("Invoice 1.pdf", false), ("INVOICE 2.pdf", false), ("Notes.txt", false), ("Şema.pdf", false)];
        let of = |typed: &str| suggested(here.iter().copied(), typed).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(of("inv"), ["Invoice 1.pdf", "INVOICE 2.pdf", "Invoices", "inventory"]);
        assert_eq!(of("invoice 2"), ["INVOICE 2.pdf"]);
        assert_eq!(of("şE"), ["Şema.pdf"]);
        assert_eq!(of("notes.TXT"), Vec::<String>::new(), "typed out already");
        assert_eq!(of("voice"), Vec::<String>::new(), "only from the beginning");
        assert_eq!(of(" "), Vec::<String>::new());
        assert_eq!(suggested((0..20).map(|_| ("a", false)), "A").len(), SUGGESTED);
    }

    #[test]
    fn a_file_cannot_be_saved_in_a_folder_that_is_not_there() {
        let dir = std::env::temp_dir().join(format!("rf-save-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plan.txt"), "a file").unwrap();
        assert!(!save_folder_missing(&dir.join("new.txt")), "the folder is there, the file need not be");
        assert!(save_folder_missing(&dir.join("Invoices").join("new.txt")));
        assert!(save_folder_missing(&dir.join("Invoices/")), "the folder itself, not a file named so");
        assert!(save_folder_missing(&dir.join("plan.txt").join("new.txt")), "a file is no folder to save in");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_typed_name_can_name_a_shortcut() {
        use std::path::PathBuf;
        let here = Some(std::path::Path::new(r"C:\links"));
        assert_eq!(typed_shortcut(here, "Projects"), Some(PathBuf::from(r"C:\links\Projects.lnk")));
        assert_eq!(typed_shortcut(here, "Projects.lnk"), Some(PathBuf::from(r"C:\links\Projects.lnk")));
        assert_eq!(typed_shortcut(here, "Projects.LNK"), Some(PathBuf::from(r"C:\links\Projects.LNK")));
        assert_eq!(typed_shortcut(here, "notes.txt"), Some(PathBuf::from(r"C:\links\notes.txt.lnk")));
        assert_eq!(typed_shortcut(here, r"D:\other\Work"), Some(PathBuf::from(r"D:\other\Work.lnk")));
        assert_eq!(typed_shortcut(here, ""), None);
        assert_eq!(typed_shortcut(here, "\"a\" \"b\""), None, "several names");
    }

    /// Issue 1315: a name Windows does not allow ("Paper title: subtitle.pdf") is refused with a word in the dialog, as Windows' own
    /// dialog does, instead of being handed to the app; the drive's colon of a full path is fine.
    #[test]
    fn a_save_name_with_a_character_windows_refuses_is_not_taken() {
        use std::path::Path;
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\Paper title: subtitle.pdf")));
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\a?.pdf")));
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\rapor.")));
        assert!(valid_save_target(Path::new(r"C:\Users\me\Downloads\Paper title - subtitle.pdf")));
        assert!(valid_save_target(Path::new(r"\\server\share\a b.pdf")));
    }

    /// Issue 2567: a last part that is no file type is part of the name, and the type's extension goes after it.
    #[test]
    fn a_version_number_at_the_end_of_a_name_is_not_its_extension() {
        let known = |e: &str| ["xlsx", "txt", "png"].contains(&e);
        assert!(adds_type_ext(Some("0"), "*.xlsx", known), "report_v2.0");
        assert!(adds_type_ext(None, "*.xlsx", known));
        assert!(!adds_type_ext(Some("XLSX"), "*.xlsx", known), "the type's own extension stays");
        assert!(!adds_type_ext(Some("txt"), "*.xlsx", known), "a known type typed on purpose stays");
        assert!(!adds_type_ext(Some("prproj"), "*.prproj", |_| false), "the chosen type's own, even unregistered");
    }

    /// Issue 424: the chosen file type decides the extension, as in Windows' own dialog.
    #[test]
    fn the_chosen_file_type_gives_the_extension() {
        assert_eq!(save_ext("*.jpg;*.jpeg", "png").as_deref(), Some("jpg"), "the chosen type over the app's default");
        assert_eq!(save_ext("*.*", "png").as_deref(), Some("png"), "All files: the app's default");
        assert_eq!(save_ext("*.*", ""), None);
        assert_eq!(save_ext("*.*", ".prproj").as_deref(), Some("prproj"), "a default given with its dot: no second dot (issue 2775)");
        assert_eq!(save_ext("*.*", "."), None);
        assert_eq!(renamed_for_type("photo.png", "*.png", "*.jpg;*.jpeg").as_deref(), Some("photo.jpg"));
        assert_eq!(renamed_for_type("photo.PNG", "*.png", "*.jpg").as_deref(), Some("photo.jpg"));
        assert_eq!(renamed_for_type("photo", "*.png", "*.jpg"), None, "no extension: it is added when saving");
        assert_eq!(renamed_for_type("notes.txt", "*.png", "*.jpg"), None, "an extension of another type stays");
        assert_eq!(renamed_for_type("photo.png", "*.png", "*.*"), None, "All files has no extension of its own");
        assert_eq!(renamed_for_type("my.photo.png", "*.png", "*.webp").as_deref(), Some("my.photo.webp"));
    }
    use std::path::{Path, PathBuf};

    #[test]
    fn the_button_of_an_open_dialog_selects_unless_the_app_names_it() {
        use rustyfiles_dialog::proto::{Mode, Request};
        let open = Request { mode: Mode::Open, ..Default::default() };
        assert_eq!(super::ok_label(&open), crate::t!("Seç"));
        assert_eq!(super::ok_label(&Request { ok_label: "&Open".into(), ..open }), "Open", "the app's own words stay");
    }

    #[test]
    fn a_folder_typed_as_the_name_gives_the_save_name_back() {
        use rustyfiles_dialog::proto::{Filter, Mode, Request};
        let filter = |name: &str, spec: &str| Filter { name: name.into(), spec: spec.into() };
        let save = Request {
            mode: Mode::Save,
            file_name: "photo.png".into(),
            filters: vec![filter("PNG", "*.png"), filter("JPEG", "*.jpg;*.jpeg"), filter("All files", "*.*")],
            filter_index: 1,
            ..Default::default()
        };
        assert_eq!(name_after_folder(&save, 1), "photo.png");
        assert_eq!(name_after_folder(&save, 2), "photo.jpg", "the type chosen since then");
        assert_eq!(name_after_folder(&save, 3), "photo.png");
        assert_eq!(name_after_folder(&Request { filters: Vec::new(), filter_index: 0, ..save.clone() }, 1), "photo.png");
        assert_eq!(name_after_folder(&Request { mode: Mode::Open, ..save.clone() }, 1), "", "an Open dialog has no name to keep");
        assert_eq!(name_after_folder(&Request { file_name: String::new(), ..save }, 1), "");
    }

    #[test]
    fn an_app_that_takes_folders_gets_the_selected_folder_or_the_open_one() {
        let dir = Path::new(r"C:\projeler");
        let folder = (PathBuf::from(r"C:\projeler\uygulama"), true);
        let file = (PathBuf::from(r"C:\projeler\pom.xml"), false);
        // one selected folder: that folder, also with a file's name still in the box
        assert_eq!(folder_choice(true, &[folder.clone()], "", Some(dir)), Some(folder.0.clone()));
        assert_eq!(folder_choice(true, &[folder.clone()], "pom.xml", Some(dir)), Some(folder.0.clone()));
        // nothing selected and nothing typed: the folder that is open
        assert_eq!(folder_choice(true, &[], "  ", Some(dir)), Some(dir.to_path_buf()));
        assert_eq!(folder_choice(true, &[], "", None), None, "no folder is open (a list of drives)");
        // files stay files: a selected one, a typed one, several things selected
        assert_eq!(folder_choice(true, &[file.clone()], "pom.xml", Some(dir)), None);
        assert_eq!(folder_choice(true, &[], "pom.xml", Some(dir)), None);
        assert_eq!(folder_choice(true, &[folder.clone(), file.clone()], "", Some(dir)), None);
        // an ordinary Open dialog never answers with a folder
        assert_eq!(folder_choice(false, &[folder], "", Some(dir)), None);
        assert_eq!(folder_choice(false, &[], "", Some(dir)), None);
    }

    #[test]
    fn names_round_trip() {
        let ps = vec![PathBuf::from(r"C:\a\bir.txt"), PathBuf::from(r"C:\a\iki dosya.txt")];
        assert_eq!(names_text(&ps), "\"bir.txt\" \"iki dosya.txt\"");
        assert_eq!(parse_names(&names_text(&ps)), vec!["bir.txt", "iki dosya.txt"]);
        assert_eq!(parse_names("  rapor.pdf "), vec!["rapor.pdf"]);
        assert!(parse_names("").is_empty());
        assert_eq!(resolve(Some(Path::new(r"C:\a")), "b.txt"), Some(PathBuf::from(r"C:\a\b.txt")));
        assert_eq!(resolve(None, r"D:\x.txt"), Some(PathBuf::from(r"D:\x.txt")));
        assert_eq!(resolve(None, "x.txt"), None);
    }

    #[test]
    fn address_file_action_handles_open_save_and_folder_modes() {
        use super::{AddressFileAction, address_file_action};
        use rustyfiles_dialog::proto::Mode;

        let xpi = PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions\Picket Domain Router-2.0.3.xpi");
        let zip = PathBuf::from(r"C:\Users\tb\archive.zip");
        assert_eq!(address_file_action(Mode::Open, true, xpi.clone()), AddressFileAction::Finish(xpi.clone()));
        assert_eq!(address_file_action(Mode::Open, false, zip.clone()), AddressFileAction::Finish(zip));
        assert_eq!(address_file_action(Mode::Save, false, xpi.clone()), AddressFileAction::Finish(xpi.clone()));
        assert_eq!(
            address_file_action(Mode::Save, true, xpi.clone()),
            AddressFileAction::ConfirmOverwrite {
                target: xpi.clone(),
                parent: Some(PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions")),
                name: "Picket Domain Router-2.0.3.xpi".into(),
            }
        );
        assert_eq!(
            address_file_action(Mode::Folder, false, xpi),
            AddressFileAction::Navigate(PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions"))
        );
    }
}

/// Appends a line to `%LOCALAPPDATA%/rustyfiles/dialog.log` (where the dialog DLL logs).
fn dialog_log(line: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let path = PathBuf::from(dir).join("rustyfiles").join("dialog.log");
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&path) {
        let _ = writeln!(f, "{secs} rustyfiles[{}] app {} {line}", std::process::id(), env!("CARGO_PKG_VERSION"));
    }
}

#[cfg(test)]
mod start_folder_tests {
    use super::{StartCandidate, finished_folder, is_usable_active_folder, resolve_start_folder, start_folders};
    use rf_core::history::Location;
    use rustyfiles_dialog::proto::{Mode, Request};
    use std::path::{Path, PathBuf};

    #[test]
    fn opened_and_saved_files_are_recent_unless_the_app_says_no() {
        let files = [std::path::PathBuf::from(r"I:\kept\plan.pdf")];
        let of = |mode, not_recent| super::recent_files(&Request { mode, not_recent, ..Default::default() }, &files);
        assert_eq!(of(Mode::Save, false), files);
        assert_eq!(of(Mode::Open, false), files);
        assert!(of(Mode::Save, true).is_empty() && of(Mode::Folder, false).is_empty());
    }

    fn req(folder: Option<&str>, from_app: Option<bool>) -> Request {
        Request { folder: folder.map(Into::into), folder_from_app: from_app, ..Default::default() }
    }

    fn paths(candidates: Vec<StartCandidate>) -> Vec<String> {
        candidates.into_iter().map(|c| c.path).collect()
    }

    /// HANO on Discord: an app that names no folder of its own starts where the last pick for it ended.
    #[test]
    fn the_last_folder_comes_before_a_default_but_not_before_the_apps_choice_or_a_pin() {
        let last = || Some(r"D:\Projects".to_string());
        assert_eq!(paths(start_folders(None, None, last(), &req(Some(r"C:\Users\me\Documents"), Some(false)))), [r"D:\Projects", r"C:\Users\me\Documents"]);
        assert_eq!(paths(start_folders(None, None, last(), &req(Some(r"C:\Work"), Some(true)))), [r"C:\Work"], "the app's own folder wins");
        assert_eq!(paths(start_folders(Some(r"E:\Pinned".into()), None, last(), &req(None, Some(false)))), [r"E:\Pinned", r"D:\Projects"]);
        assert_eq!(paths(start_folders(None, None, last(), &req(Some(r"C:\Old"), None))), [r"C:\Old"], "an older DLL: as before");
    }

    /// Issue 5544: auto-jump puts the active rustyfiles folder ahead of the app's own folder and last/default folders,
    /// while still keeping per-app pinned folders first.
    #[test]
    fn auto_jump_precedence_overrides_app_folder_but_respects_pins() {
        let active = || Some(r"F:\ActiveTab".to_string());
        let last = || Some(r"D:\LastUsed".to_string());
        // Common case: app gave only a default folder -> active rustyfiles folder comes first
        let c = start_folders(None, active(), last(), &req(Some(r"C:\Users\me\Documents"), Some(false)));
        assert_eq!(paths(c.clone()), [r"F:\ActiveTab", r"D:\LastUsed", r"C:\Users\me\Documents"]);
        assert!(c[0].require_confirmed && !c[1].require_confirmed && !c[2].require_confirmed);
        // No folder from app at all -> active rustyfiles folder comes first
        assert_eq!(paths(start_folders(None, active(), last(), &req(None, Some(false)))), [r"F:\ActiveTab", r"D:\LastUsed"]);
        // Explicit initial folder from calling app (e.g. Chromium SetFolder) -> active folder wins, with app's folder as fallback
        assert_eq!(paths(start_folders(None, active(), last(), &req(Some(r"C:\Work"), Some(true)))), [r"F:\ActiveTab", r"C:\Work"]);
        // Per-app pinned folder -> pin still wins over auto-jump, with active folder as fallback
        assert_eq!(
            paths(start_folders(Some(r"E:\Pinned".into()), active(), last(), &req(Some(r"C:\Docs"), Some(false)))),
            [r"E:\Pinned", r"F:\ActiveTab", r"D:\LastUsed", r"C:\Docs"]
        );
        assert_eq!(
            paths(start_folders(Some(r"E:\Pinned".into()), active(), last(), &req(Some(r"C:\Work"), Some(true)))),
            [r"E:\Pinned", r"F:\ActiveTab", r"C:\Work"]
        );
        // Older DLL without folder_from_app -> active folder wins with old folder as fallback
        assert_eq!(paths(start_folders(None, active(), last(), &req(None, None))), [r"F:\ActiveTab"]);
        assert_eq!(paths(start_folders(None, active(), last(), &req(Some(r"C:\Old"), None))), [r"F:\ActiveTab", r"C:\Old"]);
    }

    /// Issue 5544: an inaccessible or timed-out active folder falls back cleanly instead of sticking on a dead path,
    /// while non-auto-jump entries keep the WSL timeout tolerance (`!= Some(false)`).
    #[test]
    fn resolve_start_folder_falls_back_on_missing_or_timed_out_active_folder() {
        let cands = start_folders(None, Some(r"\\offline\share".into()), Some(r"D:\Last".into()), &req(Some(r"C:\Default"), Some(false)));
        // Active folder times out (None) -> skipped, falls back to D:\Last
        let chosen = resolve_start_folder(cands.clone(), |p, _| {
            if p == Path::new(r"\\offline\share") { None } else { Some(true) }
        });
        assert_eq!(chosen, Location::Path(PathBuf::from(r"D:\Last")));
        // Active folder does not exist (Some(false)) -> skipped, falls back to D:\Last
        let chosen = resolve_start_folder(cands, |p, _| {
            if p == Path::new(r"\\offline\share") { Some(false) } else { Some(true) }
        });
        assert_eq!(chosen, Location::Path(PathBuf::from(r"D:\Last")));
        // Active folder confirmed -> selected
        let ok_cands = start_folders(None, Some(r"F:\Active".into()), Some(r"D:\Last".into()), &req(None, Some(false)));
        let chosen = resolve_start_folder(ok_cands, |_, _| Some(true));
        assert_eq!(chosen, Location::Path(PathBuf::from(r"F:\Active")));
        // Non-auto-jump WSL folder timing out (None) is still allowed through
        let wsl = start_folders(None, None, None, &req(Some(r"\\wsl$\Ubuntu\home"), Some(true)));
        assert_eq!(resolve_start_folder(wsl, |_, _| None), Location::Path(PathBuf::from(r"\\wsl$\Ubuntu\home")));
        // All candidates invalid -> falls back to Home
        let bad = start_folders(None, Some(r"Z:\Gone".into()), Some(r"Y:\Gone".into()), &req(None, Some(false)));
        assert_eq!(resolve_start_folder(bad, |_, _| Some(false)), Location::Home);
    }

    /// The candidates are checked side by side: three slow answers cost one wait, not three, and the order still decides.
    #[test]
    fn slow_start_folders_are_checked_side_by_side() {
        let cands = start_folders(Some(r"E:\Pinned".into()), None, Some(r"D:\Last".into()), &req(Some(r"C:\Default"), Some(false)));
        let started = std::time::Instant::now();
        let chosen = resolve_start_folder(cands, |p, _| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Some(p == Path::new(r"D:\Last"))
        });
        assert_eq!(chosen, Location::Path(PathBuf::from(r"D:\Last")));
        assert!(started.elapsed() < std::time::Duration::from_millis(700), "three 300 ms checks took {:?}", started.elapsed());
    }

    /// A dead drive further down the list does not hold the window back once a usable folder above it has answered.
    #[test]
    fn a_dead_folder_below_the_winner_does_not_delay_the_window() {
        let cands = start_folders(Some(r"C:\Pinned".into()), None, Some(r"Z:\Dead".into()), &req(Some(r"C:\Default"), Some(false)));
        let started = std::time::Instant::now();
        let chosen = resolve_start_folder(cands, |p, _| {
            if p == Path::new(r"Z:\Dead") {
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
            Some(true)
        });
        assert_eq!(chosen, Location::Path(PathBuf::from(r"C:\Pinned")));
        assert!(started.elapsed() < std::time::Duration::from_millis(400), "the dead folder held the window for {:?}", started.elapsed());
    }

    /// A slow folder at the top of the list is still the one chosen: the order decides, not who answers first.
    #[test]
    fn a_slow_folder_above_a_fast_one_is_still_chosen() {
        let cands = start_folders(Some(r"Z:\Slow".into()), None, Some(r"C:\Last".into()), &req(None, Some(false)));
        let chosen = resolve_start_folder(cands, |p, _| {
            if p == Path::new(r"Z:\Slow") {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Some(true)
        });
        assert_eq!(chosen, Location::Path(PathBuf::from(r"Z:\Slow")));
    }

    #[test]
    fn active_folder_filter_rejects_empty_remote_and_archive_paths() {
        assert!(is_usable_active_folder(Path::new(r"C:\Users\me\Documents")));
        assert!(is_usable_active_folder(Path::new(r"\\server\share\docs")));
        assert!(!is_usable_active_folder(Path::new("")));
        assert!(!is_usable_active_folder(Path::new("ftp://example.com/pub")));
        assert!(!is_usable_active_folder(Path::new("sftp://host/home/user")));
        // Archive roots and paths inside archives are not real directories, so off-thread confirmation rejects them
        let root = std::env::temp_dir().join(format!("rf-picker-autojump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join("pack.zip");
        std::fs::write(&archive, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        for inside in [archive.clone(), archive.join("sub")] {
            let cands = start_folders(None, Some(inside.display().to_string()), Some(root.display().to_string()), &req(None, Some(false)));
            let chosen = resolve_start_folder(cands, |p, limit| crate::is_dir_bounded(p.to_path_buf(), limit));
            assert_eq!(chosen, Location::Path(root.clone()), "archive path {inside:?} falls back to real folder");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pick_is_remembered_by_its_folder() {
        let dir = std::env::temp_dir();
        assert_eq!(finished_folder(Mode::Open, &[dir.join("rapor.pdf")]), Some(dir.clone()));
        assert_eq!(finished_folder(Mode::Save, &[dir.join("new.txt")]), Some(dir.clone()));
        assert_eq!(finished_folder(Mode::Folder, &[dir.join("x")]), Some(dir.join("x")));
        assert_eq!(finished_folder(Mode::Open, &[]), None::<PathBuf>);
    }
}
