//! rustyfiles ve DirectLook'un ortak kodu; iki program da bu kütüphaneyi kullanır.

#[cfg(target_os = "linux")]
extern crate rf_linux as rf_win;
// the t! macro for the whole crate (it lives in rf-i18n): bare `t!` and `use crate::t;` both reach it
pub(crate) use rf_i18n::t;
#[cfg(target_os = "linux")]
#[path = "shell/desktop/typeahead.rs"]
pub mod desktop_typeahead;
#[cfg(target_os = "linux")]
mod linux_clipboard;
#[cfg(target_os = "linux")]
mod linux_stubs;
#[cfg(target_os = "linux")]
mod xwayland;
#[cfg(target_os = "linux")]
pub use linux_stubs::{dock, shell, video_thumb};
#[cfg(target_os = "linux")]
pub(crate) use linux_stubs::{
    admin_helper, convert_video_helper, cursor_blur, desktop_page, dock_page, fast_start, glass,
    glass_watch, gpui_platform_windows, installer, picker, seer, shell_view, shellless, snip,
    taskbar_preview, update_splash, video_thumb_helper,
};

mod actions;
#[cfg(windows)]
mod admin_helper;
mod torrent_choice;
mod state_api;
mod convert_audio;
mod convert_cli;
mod copy_cli;
mod convert_defaults;
mod convert_ring;
mod convert_table;
mod convert_video;
#[cfg(windows)]
mod convert_video_helper;
#[cfg(windows)]
mod cursor_blur;
mod convert_documents;
mod aliases;
mod app_icon;
mod background;
mod background_picture;
mod cut_marks;
pub mod bench;
mod bench_view;
#[cfg(windows)]
mod fast_start;
mod brand;
mod ui_font;
mod settings_bundle;
mod settings_transfer;
mod donate;
mod ferry;
mod addon_look;
mod addons;
mod addons_page;
mod hyperdownload;
#[cfg(windows)]
mod hyperdrive;
mod hd_history;
mod downloads_view;
mod archive_dialog;
mod archive_edits;
mod archive_collision;
mod new_folders;
mod tc_confirm;
mod archive_view;
mod bookmarks;
mod bulk_rename;
mod calc;
mod command_palette;
mod conflict_dialog;
mod ctx_menu;
mod nav_anim;
mod disk_dupes;
mod disk_usage;
#[cfg(windows)]
pub mod dock;
#[cfg(windows)]
mod desktop_page;
#[cfg(windows)]
mod dock_page;
mod fluent_menu;
mod flyout;
#[cfg(windows)]
mod glass;
#[cfg(windows)]
mod clip_panel;
#[cfg(any(windows, test))]
mod emoji_panel;
#[cfg(windows)]
mod glass_watch;
mod liquid;
mod layout_panel;
mod git_ui;
mod prompt;
mod text_menu;
mod hover_tip;
mod prop_chooser;
mod hash_panel;
mod i18n;
// the English table is compiled in rf-i18n; rf-app's tests read it here
#[cfg(test)]
pub(crate) use rf_i18n::i18n_en;
mod folder_history;
mod folder_view;
mod icons;
mod icon_theme;
mod keymap_editor;
mod last_window;
mod launch_prefetch;
mod logfile;
mod layouts;
pub mod look;
mod image_cache;
mod flip_tiles;
mod projects;
mod sound_helper;
mod sound_tiles;
mod sound_waves;
#[cfg(windows)]
mod f3d;
#[cfg(windows)]
pub mod video_thumb;
#[cfg(windows)]
mod video_thumb_helper;
#[cfg(windows)]
mod installer;
mod open_rules_page;
mod ops;
mod multi_rename;
mod organizer;
#[cfg(windows)]
mod picker;
mod nav_touch;
mod ui_stall;
mod network_menu;
mod settings_find;
mod places;
mod restart_windows;
mod settings;
mod sidebar_groups;
#[cfg(windows)]
mod shellless;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
mod snip;
mod ftp_ask;
#[cfg(target_os = "linux")]
mod network_ask;
mod sftp_ask;
#[cfg(windows)]
mod shell_view;
mod shell_address;
mod select_box;
mod seasonal;
mod settings_nav;
mod settings_cards;
mod settings_changed;
mod settings_keys;
mod settings_overview;
mod settings_related;
mod settings_reset;
mod settings_risky;
mod settings_search;
mod settings_spec;
mod spring_load;
mod suggest;
mod notices;
mod settings_view;
mod share;
#[cfg(windows)]
mod explorer_entry;
#[cfg(windows)]
mod taskbar_pin;
#[cfg(windows)]
mod taskbar_preview;
#[cfg(windows)]
mod update_splash;
mod shelf_view;
mod start_crashes;
mod status_center;
mod stopped_drives;
mod usb_hotkey;
#[cfg(windows)]
mod dialog_jump;
mod transfer_view;
mod tags;
mod undo;
mod preview;
mod preview_trace;
mod program_launch;
mod properties_view;
mod quick_commands;
mod quick_jump;
mod quick_search;
mod quicklook;
mod recent_tab_list;
mod retry;
mod glass_preset;
mod run_mode;
#[cfg(windows)]
mod seer;
mod run_names;
mod settings_rows;
mod search_kinds;
mod search_pipe;
mod hotkey_field;
mod recycle_groups;
mod recycle_settings_view;
mod recycle_text;
mod recycle_view;
mod rtl;
mod whats_new;
pub(crate) mod toolbar_layout;
mod theme;
mod themes;
mod theme_bundle;
mod themes_market;
mod thumb_cache;
mod workspace;

use crate::settings::SettingsExt as _;
use std::path::PathBuf;

use gpui::*;
use rf_core::Location;

use crate::workspace::Workspace;

/// Restores the window on its original display, even when displays use different scales.
fn restored_bounds(cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let prefs = cx.global::<settings::Settings>();
    saved_bounds(prefs.window?, prefs.window_display.as_ref(), FOLDER_WINDOW_KEPT, cx)
}

/// A folder window smaller than this is not opened again at its size. An archive's window may be as small as a window can be made.
const FOLDER_WINDOW_KEPT: (f32, f32) = (500., 350.);

/// Where a window saved at `values` (x, y, width, height, maximized) on `display` opens, when it is not smaller than `least`.
fn saved_bounds(values: [f32; 5], display: Option<&(String, [f32; 2])>, least: (f32, f32), cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let [x, y, w, h, max] = values;
    if !values.iter().all(|v| v.is_finite()) || w < least.0 || h < least.1 {
        return None;
    }
    let mut b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let display = if let Some((key, [dx, dy])) = display {
        let saved = cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|id| id.to_string() == *key));
        if let Some(d) = saved.as_ref().cloned().or_else(|| cx.primary_display()) {
            let origin = saved.filter(|_| dx.is_finite() && dy.is_finite())
                .map(|d| d.bounds().origin + point(px(*dx), px(*dy)));
            b = fit_window_bounds(b.size, origin, d.visible_bounds());
            Some(d.id())
        } else {
            None
        }
    } else {
        b = on_primary(b.size, cx);
        None
    };
    Some((if max > 0.5 { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }, display))
}

/// A window of `want` size in the middle of the main display's free area, made smaller when the display is smaller.
///
/// WHY (issue 176: "the RustyFiles window can only be resized from the top"): the first window was 1280 x 800 whatever the screen,
/// so on a 1366 x 768 screen (or a larger one at a larger scale) its edges lay beyond the screen and under the taskbar, where they
/// cannot be grabbed.
fn on_primary(want: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    match cx.primary_display() {
        Some(d) => fit_window_bounds(want, None, d.visible_bounds()),
        None => Bounds::centered(None, want, cx),
    }
}

/// Where a new main window goes while others are open: on the display of the active one (else the last one opened), maximized when
/// it is, else at its size one step down and right, as Explorer does. Issue 2339: it opened at 1280 x 800 on the main display.
fn like_open_window(cx: &mut App) -> Option<(WindowBounds, Option<DisplayId>)> {
    // (not one that was opened for an archive: its size is its own, issue 8608)
    let mains: Vec<_> = workspace::main_windows(cx).into_iter().filter(|w| !workspace::is_archive_window(w.window_id(), cx)).collect();
    let from = cx.active_window().filter(|w| mains.iter().any(|m| m.window_id() == w.window_id())).or_else(|| mains.last().copied())?;
    let (bounds, display) = from.update(cx, |_, window, cx| (window.window_bounds(), window.display(cx))).ok()?;
    let area = display.as_ref().map(|d| d.visible_bounds());
    Some((next_window_bounds(bounds, area), display.map(|d| d.id())))
}

/// The cascade step of [`like_open_window`].
const CASCADE: f32 = 32.;

fn next_window_bounds(of: WindowBounds, area: Option<Bounds<Pixels>>) -> WindowBounds {
    let step = |b: Bounds<Pixels>| {
        let next = Bounds::new(b.origin + point(px(CASCADE), px(CASCADE)), b.size);
        match area {
            // past the free area's right or bottom edge: back to its top left corner, as a cascade does
            Some(a) if next.origin.x + next.size.width > a.origin.x + a.size.width || next.origin.y + next.size.height > a.origin.y + a.size.height => {
                fit_window_bounds(b.size, Some(a.origin), a)
            }
            _ => next,
        }
    };
    match of {
        // (its restore size steps too, for when it is restored)
        WindowBounds::Maximized(b) => WindowBounds::Maximized(step(b)),
        WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => WindowBounds::Windowed(step(b)),
    }
}

/// A saved window size, when it is one a window can have.
pub(crate) fn usable_size([w, h]: [f32; 2]) -> Option<Size<Pixels>> {
    (w.is_finite() && h.is_finite() && w >= MAIN_WINDOW_MIN_SIZE.0 && h >= MAIN_WINDOW_MIN_SIZE.1).then(|| size(px(w), px(h)))
}

/// A window of `want` size with its corner at `at`, moved back into `area` as far as it reaches out of it on the right or below, and
/// made smaller when the area is smaller.
pub(crate) fn sized_bounds(at: Point<Pixels>, want: Size<Pixels>, area: Option<Bounds<Pixels>>) -> Bounds<Pixels> {
    let Some(a) = area else { return Bounds::new(at, want) };
    let want = size(want.width.min(a.size.width), want.height.min(a.size.height));
    let back = |at: Pixels, start: Pixels, room: Pixels| at.min(start + room).max(start);
    Bounds::new(point(back(at.x, a.origin.x, a.size.width - want.width), back(at.y, a.origin.y, a.size.height - want.height)), want)
}

fn fit_window_bounds(size: Size<Pixels>, origin: Option<Point<Pixels>>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = gpui::size(size.width.min(area.size.width), size.height.min(area.size.height));
    let center = area.center() - point(size.width / 2., size.height / 2.);
    let origin = origin.filter(|&p| area.contains(&Bounds::new(p, size).center())).unwrap_or(center);
    Bounds::new(origin, size)
}

#[cfg(test)]
mod placement_tests {
    use super::{fit_window_bounds, next_window_bounds, sized_bounds, usable_size};
    use gpui::{Bounds, WindowBounds, point, px, size};

    #[test]
    fn a_saved_window_size_is_used_only_when_a_window_can_have_it() {
        assert_eq!(usable_size([1420., 900.]), Some(size(px(1420.), px(900.))));
        assert_eq!(usable_size([f32::NAN, 900.]), None);
        assert_eq!(usable_size([1420., 20.]), None);
    }

    #[test]
    fn a_window_with_its_own_size_opens_inside_the_screen() {
        let area = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let small = size(px(420.), px(300.));
        assert_eq!(sized_bounds(point(px(-1800.), px(90.)), small, Some(area)), Bounds::new(point(px(-1800.), px(90.)), small));
        assert_eq!(sized_bounds(point(px(-100.), px(900.)), small, Some(area)), Bounds::new(point(px(-420.), px(740.)), small));
        assert_eq!(sized_bounds(point(px(-1800.), px(90.)), size(px(2500.), px(1400.)), Some(area)), area, "no larger than the screen");
    }

    #[test]
    fn a_new_window_takes_the_open_ones_state_one_step_down() {
        let area = Bounds::new(point(px(1920.), px(0.)), size(px(1920.), px(1040.)));
        let b = Bounds::new(point(px(2000.), px(100.)), size(px(1000.), px(700.)));
        let stepped = Bounds::new(point(px(2032.), px(132.)), b.size);
        // maximized stays maximized, on that display
        assert_eq!(next_window_bounds(WindowBounds::Maximized(b), Some(area)), WindowBounds::Maximized(stepped));
        assert_eq!(next_window_bounds(WindowBounds::Windowed(b), Some(area)), WindowBounds::Windowed(stepped));
        // a step past the bottom right starts again at the top left of the free area
        let low = Bounds::new(point(px(2800.), px(330.)), b.size);
        assert_eq!(next_window_bounds(WindowBounds::Windowed(low), Some(area)), WindowBounds::Windowed(Bounds::new(area.origin, b.size)));
    }

    #[test]
    fn restores_negative_coordinates_and_centers_on_the_fallback_screen() {
        let secondary = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let original = Bounds::new(point(px(-1750.), px(40.)), size(px(1000.), px(700.)));
        assert_eq!(fit_window_bounds(original.size, Some(original.origin), secondary), original);
        let primary = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let centered = fit_window_bounds(original.size, None, primary);
        assert_eq!(centered.center(), primary.center());
        assert_eq!(centered.size, original.size);
    }
}

/// Panics are written to %APPDATA%\rustyfiles\crash.log (the app has no console in release).
pub(crate) fn install_panic_log() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        rf_win::handover::trace("panic (see crash.log)");
        start_crashes::on_panic();
        if let Some(dir) = crate::settings::app_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let bt = std::backtrace::Backtrace::force_capture();
            let line = format!(
                "[{}] {info}\n{bt}\n\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            );
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
                let _ = f.write_all(line.as_bytes());
            }
        }
        // (the shell host's process also says it in the log, where the other exit reasons are)
        shell::exits::on_panic(info);
        // Explorer's desktop icons, if a see-through desktop of this process hid them (issue 2782)
        rf_win::desktop::explorer_icons::show_back_now();
        prev(info);
        // (the process ends after this, and with it the thread that writes the log)
        logfile::flush();
    }));
}

/// Whether rustyfiles is registered as the default file manager (HKCU).
pub static DEFAULT_FM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// rustyfiles answers other apps' Open/Save dialogs (registry state, read off the UI thread).
pub static FILE_DIALOGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What [`dialog_registration`] does with the Open/Save dialog registration.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialogReg {
    /// Leave it on or off, but while it is on, point it at this build's copy (start-up, after an update).
    Follow,
    /// Turn it on (a fresh install, the setting).
    Enable,
}

/// The Open / Save switch as the user sets it (Settings, the quick setup, a settings import): the registration, and beside the
/// settings file a mark of a switch turned OFF by hand. Only that mark keeps a later Setup from turning the dialogs on again
/// (`installer::dialogs_on_by_default`, issue 3007). An uninstall takes the registration away without it, so installing again
/// starts with the dialogs on.
pub(crate) fn set_file_dialogs(on: bool) -> anyhow::Result<()> {
    let r = if on { dialog_registration(DialogReg::Enable).map(|_| ()) } else { rf_win::dialog_reg::disable(rf_win::dialog_reg::CLASSES) };
    if r.is_ok() {
        mark_file_dialogs_off(!on);
    }
    r
}

fn file_dialogs_off_mark() -> Option<std::path::PathBuf> {
    settings::path().and_then(|p| p.parent().map(|dir| dir.join("open-save-off")))
}

/// Writes or removes the mark of [`set_file_dialogs`] (an empty file; a failure only means the next Setup turns the dialogs on).
pub(crate) fn mark_file_dialogs_off(off: bool) {
    let Some(mark) = file_dialogs_off_mark() else { return };
    if off {
        let _ = std::fs::write(&mark, b"");
    } else {
        let _ = std::fs::remove_file(&mark);
    }
}

/// Whether the user turned the Open / Save dialogs off by hand (see [`set_file_dialogs`]).
#[cfg(windows)]
pub(crate) fn file_dialogs_turned_off_by_hand() -> bool {
    file_dialogs_off_mark().is_some_and(|mark| mark.exists())
}

/// Brings the Open/Save dialog registration in line with this build. The registered DLL is a copy of the one next to this exe,
/// kept at a stable path outside the install folder (`%LocalAppData%\rustyfiles-dialog\rustyfiles_dialog.dll`) so MSIX apps that
/// cache COM registrations in private registry hives don't break when an update deletes the previous version's folder (issue 5600).
/// The folder is not under `%LocalAppData%\rustyfiles`: that is the installed program's own, and an uninstall, or a user who deletes
/// it, took the DLL away while a registration still named it. No app could open a file any more (Ctrl+O in Notepad did nothing). A
/// DLL that finds no rustyfiles shows Windows' own dialog, so it stays when rustyfiles goes.
/// On update, a previous DLL is renamed aside into a retired subfolder before the new one takes its place, so apps that still have
/// it loaded don't block the update and still find `rustyfiles-exe.txt` beside it. Next to the copy, `rustyfiles-exe.txt` tells
/// the DLL which rustyfiles to start.
///
/// The registration must never point at a missing DLL: every app's Open/Save dialog then fails and some apps crash (issue 82). So
/// the copy registered now is never deleted, all of it runs under a lock every rustyfiles process takes (two builds starting
/// together, as at an update, deleted each other's copy), and a registration of ours whose DLL is gone, with no copy to point it at
/// instead, is removed. Returns whether the registration changed.
pub(crate) fn dialog_registration(mode: DialogReg) -> anyhow::Result<bool> {
    use rf_win::dialog_reg as reg;
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow::anyhow!("no LOCALAPPDATA"))?);
    let root = local.join("rustyfiles-dialog");
    // (where it was until 1.3.5-beta.2)
    let former = local.join("rustyfiles").join("dialog");
    // nothing of ours registered and no copies kept: nothing to follow, and no folder is made (issue 657: the portable copy made
    // %LocalAppData%\rustyfiles at every start)
    if mode == DialogReg::Follow && !root.exists() && !former.exists() && !reg::any_ours(reg::CLASSES) {
        return Ok(false);
    }
    let _ = std::fs::create_dir_all(&root);
    // (the DLL writes its log here, and makes no folder of its own in the user's profile)
    let _ = std::fs::create_dir_all(local.join("rustyfiles"));
    let _lock = FileLock::take(&root.join(".lock"));
    let dll = if mode == DialogReg::Enable || reg::any_ours(reg::CLASSES) { dialog_copy(&root) } else { None };
    let mut changed = match (mode, &dll) {
        (DialogReg::Enable, Some(dll)) => {
            reg::enable(dll, reg::CLASSES)?;
            true
        }
        (DialogReg::Enable, None) => anyhow::bail!("{} could not be copied from next to rustyfiles.exe", reg::DLL_NAME),
        (DialogReg::Follow, Some(dll)) => reg::point_to(dll, reg::CLASSES),
        (DialogReg::Follow, None) => false,
    };
    if reg::drop_dangling(reg::CLASSES) {
        log::warn!("file dialogs: the registered DLL is gone; Windows' own dialog is back");
        changed = true;
    }
    let mut keep: Vec<PathBuf> = reg::registered_paths(reg::CLASSES).iter().filter_map(|p| std::path::Path::new(p).parent().map(PathBuf::from)).collect();
    keep.extend(dll.as_deref().and_then(|d| std::path::Path::new(d).parent().map(PathBuf::from)));
    delete_old_copies(&root, &keep);
    if former.exists() {
        // (a packaged app may still name the DLL at the former stable path from its own hive: that one is kept, as new as ours)
        if former.join(reg::DLL_NAME).exists() {
            let _ = dialog_copy(&former);
        }
        delete_old_copies(&former, &keep);
    }
    Ok(changed)
}

/// Deletes the copies under `root` except those in `keep` (one registered now: another build may have just registered it). A copy
/// whose DLL an app has loaded stays whole, so the loaded DLL still finds rustyfiles-exe.txt.
fn delete_old_copies(root: &std::path::Path, keep: &[PathBuf]) {
    let same = |a: &std::path::Path, b: &std::path::Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || keep.iter().any(|k| same(k, &p)) {
            continue;
        }
        let lib = p.join(rf_win::dialog_reg::DLL_NAME);
        if std::fs::remove_file(&lib).is_ok() || !lib.exists() {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

#[cfg(all(test, windows))]
mod dialog_copy_tests {
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn the_registered_copy_and_loaded_copies_survive_the_clean_up() {
        let root = std::env::temp_dir().join(format!("rf-dlgcopies-{}", std::process::id()));
        let make = |name: &str| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(rf_win::dialog_reg::DLL_NAME), b"x").unwrap();
            std::fs::write(d.join("rustyfiles-exe.txt"), b"x").unwrap();
            d
        };
        let (registered, old, loaded) = (make("0.8.6-a"), make("0.8.5-b"), make("0.8.4-c"));
        std::fs::write(root.join(".lock"), b"").unwrap();
        // (an app holding the DLL: no delete sharing)
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(loaded.join(rf_win::dialog_reg::DLL_NAME)).unwrap();
        let upper = std::path::PathBuf::from(registered.to_string_lossy().to_uppercase());
        super::delete_old_copies(&root, &[upper]);
        assert!(registered.join(rf_win::dialog_reg::DLL_NAME).exists(), "the registered copy was deleted");
        assert!(!old.exists());
        assert!(loaded.join(rf_win::dialog_reg::DLL_NAME).exists() && loaded.join("rustyfiles-exe.txt").exists());
        assert!(root.join(".lock").exists());
        drop(held);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updating_the_stable_dialog_copy_retires_a_loaded_dll() {
        let root = std::env::temp_dir().join(format!("rf-dlgstable-{}", std::process::id()));
        let src_dir = std::env::temp_dir().join(format!("rf-dlgsrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join(rf_win::dialog_reg::DLL_NAME);

        // First install lands at the stable path.
        std::fs::write(&src, b"old-dll").unwrap();
        let first = super::stage_dialog_dll(&root, &src, r"C:\rf-1\rustyfiles.exe").unwrap();
        let stable = root.join(rf_win::dialog_reg::DLL_NAME);
        assert_eq!(std::path::PathBuf::from(&first), stable);
        assert_eq!(std::fs::read(&stable).unwrap(), b"old-dll");
        assert_eq!(std::fs::read_to_string(root.join("rustyfiles-exe.txt")).unwrap(), r"C:\rf-1\rustyfiles.exe");

        // Hold the stable DLL the way the Windows loader does (read + delete share, so rename still works).
        let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 4).open(&stable).unwrap();

        // Update replaces the stable path while retiring the loaded copy with its own sidecar.
        std::fs::write(&src, b"new-dll-v2").unwrap();
        let second = super::stage_dialog_dll(&root, &src, r"C:\rf-2\rustyfiles.exe").unwrap();
        assert_eq!(second, first);
        assert_eq!(std::fs::read(&stable).unwrap(), b"new-dll-v2");
        assert_eq!(std::fs::read_to_string(root.join("rustyfiles-exe.txt")).unwrap(), r"C:\rf-2\rustyfiles.exe");

        let retired: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        assert_eq!(retired.len(), 1);
        assert_eq!(std::fs::read(retired[0].join(rf_win::dialog_reg::DLL_NAME)).unwrap(), b"old-dll");
        assert_eq!(std::fs::read_to_string(retired[0].join("rustyfiles-exe.txt")).unwrap(), r"C:\rf-1\rustyfiles.exe");

        // Identical update does not retire another copy.
        let third = super::stage_dialog_dll(&root, &src, r"C:\rf-2\rustyfiles.exe").unwrap();
        assert_eq!(third, first);
        let retired_after: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        assert_eq!(retired_after.len(), 1);

        // Once the app releases the old DLL, clean-up removes the retired folder and keeps the stable copy.
        drop(held);
        super::delete_old_copies(&root, &[root.clone()]);
        assert!(!retired[0].exists());
        assert_eq!(std::fs::read(&stable).unwrap(), b"new-dll-v2");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn non_renamable_stable_dll_falls_back_to_versioned_copy() {
        let root = std::env::temp_dir().join(format!("rf-dlgfallback-{}", std::process::id()));
        let src_dir = std::env::temp_dir().join(format!("rf-dlgfallback-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join(rf_win::dialog_reg::DLL_NAME);

        std::fs::write(&src, b"old-dll").unwrap();
        let stable = root.join(rf_win::dialog_reg::DLL_NAME);
        assert!(super::stage_dialog_dll(&root, &src, r"C:\rf-1\rustyfiles.exe").is_some());

        // Lock without delete sharing so renaming the stable DLL fails.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&stable).unwrap();
        std::fs::write(&src, b"new-dll-v2").unwrap();
        let fallback = std::path::PathBuf::from(super::stage_dialog_dll(&root, &src, r"C:\rf-2\rustyfiles.exe").unwrap());
        assert_ne!(fallback, stable);
        assert_eq!(std::fs::read(&fallback).unwrap(), b"new-dll-v2");
        assert_eq!(std::fs::read_to_string(fallback.with_file_name("rustyfiles-exe.txt")).unwrap(), r"C:\rf-2\rustyfiles.exe");

        drop(held);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
    }
}

/// Whether the Store edition has changed something in Windows that its uninstall would leave behind: the default file manager, the
/// Open/Save dialogs, Start with Windows, Explorer's auto-hide turned on by the Dock, the helper for the jobs that need administrator
/// rights, or add-ons. What the launcher outside the package undoes (crates/rf-launcher/src/open.rs).
fn store_leaves_something() -> bool {
    let helper = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .is_some_and(|pf| std::path::Path::new(&pf).join(r"rustyfiles-helper\rustyfiles-elevated.exe").exists());
    let autohide = crate::settings::path().and_then(|p| p.parent().map(|d| d.join(rf_win::taskbar_autohide::NOTE_FILE))).is_some_and(|n| n.exists());
    rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES)
        || rf_win::dialog_reg::any_ours(rf_win::dialog_reg::CLASSES)
        || rf_win::dialogs::starts_with_windows()
        || autohide
        || helper
        || crate::addons::root().is_some_and(|r| r.exists())
}

/// This build's copy of the dialog DLL at the stable path under `root`, with `rustyfiles-exe.txt` beside it.
fn dialog_copy(root: &std::path::Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let src = exe.with_file_name(rf_win::dialog_reg::DLL_NAME);
    let exe_text = rf_win::package::launch_path(&exe).display().to_string();
    stage_dialog_dll(root, &src, &exe_text)
}

fn files_identical(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    ma.len() == mb.len() && matches!((std::fs::read(a), std::fs::read(b)), (Ok(ba), Ok(bb)) if ba == bb)
}

fn write_exe_sidecar(path: &std::path::Path, exe_text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(exe_text) {
        let _ = std::fs::write(path, exe_text);
    }
}

fn unique_retired_dir(root: &std::path::Path, len: u64, stamp: u64) -> PathBuf {
    let base = root.join(format!("old-{len:x}-{stamp:x}"));
    if !base.exists() {
        return base;
    }
    for n in 1u32.. {
        let candidate = root.join(format!("old-{len:x}-{stamp:x}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

fn stage_versioned_dialog_dll(root: &std::path::Path, src: &std::path::Path, exe_text: &str, len: u64, stamp: u64) -> Option<String> {
    let dir = root.join(format!("{}-{len:x}-{stamp:x}", env!("CARGO_PKG_VERSION")));
    let dst = dir.join(rf_win::dialog_reg::DLL_NAME);
    if !dst.exists() {
        std::fs::create_dir_all(&dir).ok()?;
        grant_app_packages(&dir);
        let part = dir.join("rustyfiles_dialog.dll.part");
        std::fs::copy(src, &part).ok()?;
        std::fs::rename(&part, &dst).ok()?;
    }
    write_exe_sidecar(&dir.join("rustyfiles-exe.txt"), exe_text);
    Some(dst.display().to_string())
}

fn stage_dialog_dll(root: &std::path::Path, src: &std::path::Path, exe_text: &str) -> Option<String> {
    let meta = std::fs::metadata(src).ok()?;
    let stamp = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let dst = root.join(rf_win::dialog_reg::DLL_NAME);
    let sidecar = root.join("rustyfiles-exe.txt");

    if !files_identical(src, &dst) {
        std::fs::create_dir_all(root).ok()?;
        // Grant on root itself so upgrades from versioned subfolders still let PickerHost/MSIX read the stable DLL.
        grant_app_packages(root);
        let part = root.join("rustyfiles_dialog.dll.part");
        std::fs::copy(src, &part).ok()?;
        let mut moved_old = None;
        if dst.exists() {
            let old_meta = std::fs::metadata(&dst).ok();
            let old_len = old_meta.as_ref().map_or(0, std::fs::Metadata::len);
            let old_stamp = old_meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let retired = unique_retired_dir(root, old_len, old_stamp);
            if std::fs::create_dir_all(&retired).is_err() {
                let _ = std::fs::remove_file(&part);
                return stage_versioned_dialog_dll(root, src, exe_text, meta.len(), stamp);
            }
            let retired_sidecar = retired.join("rustyfiles-exe.txt");
            if sidecar.exists() {
                let _ = std::fs::copy(&sidecar, &retired_sidecar);
            } else {
                let _ = std::fs::write(&retired_sidecar, exe_text);
            }
            let retired_dll = retired.join(rf_win::dialog_reg::DLL_NAME);
            if std::fs::rename(&dst, &retired_dll).is_err() {
                let _ = std::fs::remove_file(&part);
                let _ = std::fs::remove_dir_all(&retired);
                return stage_versioned_dialog_dll(root, src, exe_text, meta.len(), stamp);
            }
            moved_old = Some((retired, retired_dll));
        }
        if std::fs::rename(&part, &dst).is_err() {
            let _ = std::fs::remove_file(&part);
            if let Some((retired, retired_dll)) = moved_old {
                let _ = std::fs::rename(&retired_dll, &dst);
                let _ = std::fs::remove_dir_all(&retired);
            }
            return stage_versioned_dialog_dll(root, src, exe_text, meta.len(), stamp);
        }
    }
    write_exe_sidecar(&sidecar, exe_text);
    Some(dst.display().to_string())
}

/// A lock across processes: a file held open with no sharing. Waits up to three seconds for it, then goes on without it (better
/// than never registering).
struct FileLock(#[allow(dead_code)] Option<std::fs::File>);

impl FileLock {
    #[cfg(windows)]
    fn take(path: &std::path::Path) -> FileLock {
        use std::os::windows::fs::OpenOptionsExt as _;
        for _ in 0..60 {
            if let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(path) {
                return FileLock(Some(f));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        FileLock(None)
    }

    #[cfg(not(windows))]
    fn take(_path: &std::path::Path) -> FileLock {
        FileLock(None)
    }
}

/// Packaged apps' file pickers run in PickerHost.exe, which can only load the registered DLL if
/// app packages may read it; LocalAppData gives them no access, and the failed load makes the
/// picker fail (Snipping Tool crashed on Save as). Read and execute for ALL APPLICATION PACKAGES
/// and ALL RESTRICTED APPLICATION PACKAGES, inherited by the files copied in after.
#[cfg(windows)]
fn grant_app_packages(dir: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("icacls")
        .arg(dir)
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)(RX)", "*S-1-15-2-2:(OI)(CI)(RX)"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

#[cfg(not(windows))]
fn grant_app_packages(_dir: &std::path::Path) {}

#[cfg(all(test, windows))]
mod grant_tests {
    #[test]
    fn app_packages_can_read_the_dialog_folder() {
        let dir = std::env::temp_dir().join(format!("rf-grant-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        super::grant_app_packages(&dir);
        let file = dir.join("rustyfiles_dialog.dll");
        std::fs::write(&file, b"x").unwrap();
        // the file copied in after inherits the grant; SDDL (SIDs, not localized names):
        // AC is ALL APPLICATION PACKAGES, S-1-15-2-2 ALL RESTRICTED APPLICATION PACKAGES
        let saved = std::env::temp_dir().join(format!("rf-grant-{}.acl", std::process::id()));
        std::process::Command::new("icacls").arg(&file).arg("/save").arg(&saved).output().unwrap();
        let raw = std::fs::read(&saved).unwrap();
        let words: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let sddl = String::from_utf16_lossy(&words);
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(sddl.contains("(A;ID;0x1200a9;;;AC)"), "{sddl}");
        assert!(sddl.contains("(A;ID;0x1200a9;;;S-1-15-2-2)"), "{sddl}");
    }
}

/// Opens a rustyfiles window. `start = None` restores the session (first window) or opens Home.
pub fn open_main_window(
    start: Option<Location>,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) {
    open_main_window_made(start, ipc, bounds, cx);
}

/// [`open_main_window`], saying whether the window was made (a second launch waits for that answer: see `rf_win::handover`).
pub fn open_main_window_made(
    start: Option<Location>,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> bool {
    let made = open_main_window_handle(start.into(), ipc, bounds, cx).is_some();
    // (on Linux a window Wayland could not draw may be on its way through Xwayland: see `xwayland`)
    #[cfg(target_os = "linux")]
    let made = made || xwayland::switching();
    made
}

/// Opens a window that was open before a restart. False when it could not be made.
pub(crate) fn open_saved_window(saved: restart_windows::SavedWindow, cx: &mut App) -> bool {
    open_main_window_handle(workspace::WindowStart::Saved(saved), None, None, cx).is_some()
}

/// A new main window for a key the running program caught itself (Win+E while rustyfiles is the default file manager), brought to
/// the front.
///
/// A window opened like that is opened by a program that is NOT in front (it may be minimized, or behind another program), and
/// Windows then shows the window without giving it the keyboard: it opened behind what was in front, and Win+E seemed to do
/// nothing (issue 367: "when an instance is already open, pressing Win + E spawns an additional window without giving it focus").
/// A second process started by Explorer does not have this trouble: it hands its right to come forward to the first
/// (`rf_win::handover`). Here the window is taken to the front with the sequence the Dock's window switcher uses
/// (`rf_win::switcher::activate`): the plain call, then the thread-input route, and a flash of its taskbar button when Windows
/// still refuses. No key is sent.
pub fn open_main_window_in_front(start: Option<Location>, cx: &mut App) -> Option<rf_win::switcher::activate::Outcome> {
    open_main_window_in_front_at(start, None, cx)
}

/// [`open_main_window_in_front`] at explicit `bounds` (issue 658: "Open in New Window" from Save/Open
/// modals and workspace actions must transfer both Win32 foreground and GPUI focus to the new window).
pub fn open_main_window_in_front_at(
    start: Option<Location>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> Option<rf_win::switcher::activate::Outcome> {
    open_main_window_in_front_with_start(start.into(), bounds, cx)
}

fn open_main_window_in_front_with_start(
    start: workspace::WindowStart,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> Option<rf_win::switcher::activate::Outcome> {
    let (handle, ws) = open_main_window_handle(start, None, bounds, cx)?;
    if cfg!(target_os = "linux") {
        // Linux has no Win32 HWND (hwnd_of is 0): returning None here made the second launch's hand-over
        // answer "no" even though this window had just opened. The sender then retried and started its
        // own instance, opening several windows. Raise this window with GPUI instead and report success.
        let _ = handle.update(cx, |_, window, _| {
            window.activate_window();
            window.on_next_frame(move |window, cx| ws.update(cx, |ws, cx| ws.focus_active(window, cx)));
        });
        return Some(rf_win::switcher::activate::Outcome::Gone);
    }
    let hwnd = handle.update(cx, |_, window, _| look::window::hwnd_of(window)).ok().filter(|h| *h != 0)?;
    let outcome = rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd);
    let _ = handle.update(cx, |_, window, _| {
        let ws = ws.clone();
        // Once the first frame draws (and any closing context-menu popup finishes destroying on the
        // next loop turn), ensure the new window keeps foreground if our app still owns it and focus
        // its active folder view so keyboard input works right away.
        window.on_next_frame(move |window, cx| {
            let hwnd = look::window::hwnd_of(window);
            if hwnd != 0 && !rf_win::window::is_foreground(hwnd) && rf_win::window::app_in_front() {
                rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd);
            }
            ws.update(cx, |ws, cx| ws.focus_active(window, cx));
        });
    });
    Some(outcome)
}

/// Starts main-process background services (Explorer window catch, pointer effects, Win+E keylayer, state pipe, Dock, organizer, Ferry)
/// once for the primary single-instance process. Idempotent: safe to call both at startup and when a `--pick` /
/// `--quick-search` primary process later opens a main window or stays in the notification area.
pub(crate) fn activate_main_services(cx: &mut App) {
    if !background::try_activate_main_services() {
        return;
    }
    let s = cx.global::<settings::Settings>().clone();
    log::info!("main services activated (catch_explorer_windows={})", s.catch_explorer_windows);
    background::sync_explorer_catch(s.catch_explorer_windows);
    cursor_blur::take_over(&s);
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() || std::env::var_os("RUSTYFILES_STATE_API").is_some() {
        state_api::apply(s.state_api, cx);
    }
    dock::control::start_if_wanted(&s);
    // Win+E for the default file manager while no dock takes it (issue 44: Windows' newer Win+E skips the registry)
    shell::keylayer::watch_main(cx);
    // the folder organizer's watchers (only if a rule runs by itself); not in helper processes
    organizer::init(cx);
    // Ferry (off until the user turns it on): only the main process listens
    ferry::init(cx);
    cx.background_spawn(async { crate::admin_helper::check_version() }).detach();
    #[cfg(windows)]
    cx.background_spawn(async { ctx_menu::find_bridge() }).detach();
    // (once the sign-in is over; never from a test copy, whose settings are not the user's)
    #[cfg(windows)]
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() {
        let later = cx.background_executor().timer(std::time::Duration::from_secs(90));
        cx.background_spawn(async move {
            later.await;
            if let Ok(exe) = std::env::current_exe() {
                rf_win::dialogs::repair_sign_in_task(&rf_win::package::launch_path(&exe));
            }
        })
        .detach();
    }
}

fn open_main_window_handle(
    start: workspace::WindowStart,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
    // (a window asked for meanwhile would open on no display server at all and draw nothing)
    #[cfg(target_os = "linux")]
    if xwayland::switching() {
        return None;
    }
    #[cfg(target_os = "linux")]
    let again = ipc.is_none().then(|| (start.clone(), bounds));
    let no_session = matches!(start, workspace::WindowStart::WithoutSession);
    // (by the name alone: nothing is read on the interface thread)
    let archive = match &start {
        workspace::WindowStart::At(Location::Path(p)) => archive_view::is_browsable_path_by_name(p),
        workspace::WindowStart::Saved(w) => w.archive,
        _ => false,
    };
    // (the glass's graphics device is made while the window is: it is most of what a window with the glass waits for)
    if settings::glass_available() && cx.global::<settings::Settings>().backdrop_in_use() == settings::BackdropPref::Glass {
        rf_win::glass::warm();
    }
    activate_main_services(cx);
    #[cfg(windows)]
    if !background::side_process() && !background::one_shot() {
        hyperdrive::apply(cx.global::<settings::Settings>().hyperdrive_enabled, cx);
    }
    // (a window coming up while none is open is a start for the star and coffee strips' count, also when no process started for it)
    if !workspace::any_main_window(cx) {
        installer::count_window_from_none(cx);
    }
    let (bounds, display_id) = match bounds {
        Some(bounds) => (bounds, None),
        None => {
            // (a window from before a restart goes back to its own place, also beside the ones that are back already)
            let own = match &start {
                workspace::WindowStart::Saved(w) => w.bounds.and_then(|b| saved_bounds(b, w.display.as_ref(), if w.archive { MAIN_WINDOW_MIN_SIZE } else { FOLDER_WINDOW_KEPT }, cx)),
                _ => None,
            };
            let placed = own.or_else(|| if workspace::any_main_window(cx) { like_open_window(cx) } else { restored_bounds(cx) });
            placed.unwrap_or_else(|| (WindowBounds::Windowed(on_primary(size(px(1280.), px(800.)), cx)), None))
        }
    };
    // (an archive's window is as large as the user left the last one, issue 8608; one from before a restart has its own place already)
    let kept = if archive && !matches!(start, workspace::WindowStart::Saved(_)) { cx.global::<settings::Settings>().archive_window_size } else { None };
    let bounds = match kept.and_then(usable_size) {
        Some(want) => {
            let at = bounds.get_bounds().origin;
            let area = cx.displays().into_iter().find(|d| d.bounds().contains(&at)).or_else(|| cx.primary_display()).map(|d| d.visible_bounds());
            WindowBounds::Windowed(sized_bounds(at, want, area))
        }
        None => bounds,
    };
    let options = gpui::WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(size(px(MAIN_WINDOW_MIN_SIZE.0), px(MAIN_WINDOW_MIN_SIZE.1))),
        window_background: crate::theme::window_material(WindowBackgroundAppearance::MicaBackdrop),
        #[cfg(target_os = "linux")]
        app_id: Some(installer::window_app_id().into()),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(options, cx, move |window, cx| {
        // Pickers also create a Workspace, but only a main window can answer the Dock's File Explorer button (6700).
        #[cfg(windows)]
        rf_win::window::mark_file_manager(look::window::hwnd_of(window));
        if archive {
            workspace::mark_archive_window(window, cx);
        }
        cx.new(|cx| Workspace::new(start, ipc, window, cx))
    }) {
        Ok((handle, ws)) => {
            // (the first main window after an update opens the "What's new" tab; a window of a picker or a side process never comes here)
            if !no_session {
                whats_new::offer(cx);
            }
            app_icon::on_window_opened(cx);
            Some((handle, ws))
        }
        Err(e) => {
            log::error!("open window: {e:#}");
            rf_win::handover::trace("open window: failed");
            // Wayland without a Vulkan driver: the same window through Xwayland
            #[cfg(target_os = "linux")]
            if let Some((start, bounds)) = again {
                xwayland::open_on_x11(start, bounds, cx);
            }
            None
        }
    }
}

#[cfg(target_os = "windows")]
const MAIN_WINDOW_MIN_SIZE: (f32, f32) = (320., 240.);

#[cfg(not(target_os = "windows"))]
const MAIN_WINDOW_MIN_SIZE: (f32, f32) = (720., 420.);

#[cfg(all(test, target_os = "windows"))]
mod main_window_min_size_tests {
    use super::MAIN_WINDOW_MIN_SIZE;

    #[test]
    fn narrow_columns_and_half_height_zones_fit_at_both_monitor_scales() {
        let (minimum_width, minimum_height) = MAIN_WINDOW_MIN_SIZE;
        assert!(minimum_width <= 330.);
        for (width_px, height_px, dpi_scale) in [(3200., 1840., 2.), (1920., 980., 1.25)] {
            assert!(minimum_width * dpi_scale <= width_px / 4.);
            assert!(minimum_height * dpi_scale <= height_px / 2.);
        }
    }
}

/// Copy/move/delete operations under way (an app or file the quick search is still starting counts as running work).
fn running_work(cx: &App) -> usize {
    cx.try_global::<status_center::OpsGlobal>().map_or(0, |g| g.0.read(cx).running()) + quick_search::launching()
}

/// No window open and nothing under way: the process can end without the user losing anything (issue 7293).
#[cfg(target_os = "linux")]
fn idle_in_background(cx: &App) -> bool {
    !workspace::any_main_window(cx) && !shell::desktop::window_open(cx) && running_work(cx) == 0
}

/// Quits now, or once running copy/move/delete operations finish (closing the window must not
/// cut a copy in half). A window opened meanwhile (second launch) cancels the quit.
pub(crate) fn quit_when_idle(cx: &mut App) {
    if running_work(cx) == 0 {
        save_and_quit(cx);
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
        let done = cx.update(|cx| {
            if workspace::any_main_window(cx) {
                return Some(false);
            }
            (running_work(cx) == 0).then_some(true)
        });
        match done {
            Some(true) => {
                cx.update(save_and_quit);
                break;
            }
            Some(false) => break,
            None => {}
        }
    })
    .detach();
}

/// The session/placement save on window close runs on a helper thread; write once more here,
/// synchronously, so quitting cannot cut it off (a small file, only at exit).
fn save_and_quit(cx: &mut App) {
    #[cfg(windows)]
    if hyperdrive::mount::defer(hyperdrive::mount::End::Idle, cx) { return; }
    // The quit and a second launch's request meet here (GitHub issue 15): a request that was taken and is not acted on yet stops the
    // quit (it opens a window, and that keeps the process); once the quit goes ahead, requests are refused with `leaving` and the
    // second launch shows its folder itself. Without this a folder opened while the app was quitting was forwarded to a process
    // that closed the window it opened, or that never looked at it.
    if !rf_win::handover::GATE.try_leave() {
        rf_win::handover::trace("quit: held back, a request is in flight");
        return;
    }
    rf_win::handover::trace("quit: leaving, requests are refused from now on");
    // Windows that never went through `on_window_should_close` (restart, `quit_all`, a quit deferred by
    // `quit_when_idle`) are still on screen for the settings save and the indexer's shutdown below
    // (up to 2 s on this thread). Hide them now, after the gate: a held-back quit must not hide a
    // window it is keeping (issue 3699).
    workspace::hide_all_windows(cx);
    cx.global::<settings::Settings>().clone().save();
    // the search index keeps its place in the change journal (or its changes): the next start
    // then catches up instead of walking the drives; bounded, quitting must not hang on it
    let (tx, rx) = std::sync::mpsc::channel();
    // DirectLook leaves with rustyfiles unless it has work of its own (issue 440: it stayed, idle, holding 200 MB)
    let look_leaves = !background::one_shot() && !look::config::LookSettings::load().stays_alone();
    std::thread::spawn(move || {
        if look_leaves {
            rf_win::single_instance::send_to(&look::ipc::app_name(), &look::ipc::Msg::Quit.encode());
        }
        rf_win::indexer::stop();
        let _ = tx.send(());
    });
    // (kept on the UI thread and before the process ends on purpose: the index must be at rest when the next process opens it, and
    // a launch meanwhile is told `leaving` and waits for the mutex; the trace gives the real time of this wait)
    let stopped = rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok();
    rf_win::handover::trace(&format!("quit: index stopped {}, ending", if stopped { "in time" } else { "late (2 s limit)" }));
    cx.quit();
}

/// After an eject that failed: what rustyfiles' own processes hold open on the drive, into the log (`rf_win::holders`, issue 622:
/// "the drive is in use" through three versions, with nothing saying by what). On a thread of its own, so that neither the
/// interface nor the eject waits for it.
pub(crate) fn log_drive_holders(letter: char) {
    let _ = std::thread::Builder::new().name("drive-holders".into()).spawn(move || {
        let held = rf_win::holders::own_handles_on(letter);
        if held.is_empty() {
            log::warn!("{letter}: none of rustyfiles' own processes holds a file open on it: another program does");
        }
        for line in held {
            log::warn!("{letter}: held open by {line}");
        }
    });
}

/// The variable a restarted rustyfiles is started with: the process id of the one that is ending (see [`restart`]).
const AFTER_EXIT_ENV: &str = "RUSTYFILES_AFTER_EXIT";

/// Restarts rustyfiles: DirectLook and the dock are asked to stop, a new rustyfiles is started that waits for this one to end, and
/// this one quits the usual way (settings and session written). The new one opens the windows that were open and brings the dock and
/// DirectLook back as the settings say. WHY (after a morning where the dock came up empty): there was no way to start everything afresh short of ending the processes by
/// hand. Ctrl+Alt+Shift+R and the command palette.
pub(crate) fn restart(cx: &mut App) {
    #[cfg(windows)]
    if hyperdrive::mount::defer(hyperdrive::mount::End::Restart, cx) { return; }
    let Ok(me) = std::env::current_exe() else { return };
    let pid = std::process::id().to_string();
    std::thread::spawn(move || {
        rf_win::single_instance::send_to(&look::ipc::app_name(), &look::ipc::Msg::Quit.encode());
        dock::control::stop_for_update();
        // (no folder: the new process opens the last session; its working directory is never the installation folder)
        let dir = std::env::temp_dir();
        if let Err(e) = std::process::Command::new(&me).env(AFTER_EXIT_ENV, &pid).current_dir(dir).spawn() {
            log::warn!("restart: the new rustyfiles did not start: {e}");
        }
    });
    // (give the stops their moment, then quit; the new process waits for this one to be gone)
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
        cx.update(|cx| {
            rf_win::handover::GATE.leave_now();
            workspace::save_all_sessions(cx);
            restart_windows::remember(cx);
            save_and_quit(cx)
        });
    })
    .detach();
}

/// A restarted rustyfiles: waits (up to ten seconds) for the one that started it to end, so that it does not hand its start to
/// that one as a second launch does.
fn wait_for_the_old_one() {
    let Some(pid) = std::env::var(AFTER_EXIT_ENV).ok().and_then(|p| p.trim().parse::<u32>().ok()) else { return };
    // (not inherited by what this process starts)
    unsafe { std::env::remove_var(AFTER_EXIT_ENV) };
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: a handle to wait on, closed right after
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(h, 10_000);
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// A path as an argument or a launch message carries it, without the spaces and quotes around it. Only plain spaces go: `str::trim`
/// also takes the no-break space, and a folder named with nothing but that one (Alt+255, a folder "without a name" on the desktop)
/// lost its whole name, so the folder above it opened. Windows allows no plain space at the end of a name.
pub(crate) fn trim_arg(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace()).trim_matches('"')
}

/// What an argument list asks for when it is nothing but one folder written in full (`D:\Photos`, `\\nas\share`): the text a running
/// instance is sent for it. Anything else (options, Explorer's `/select,`, shell names, several folders, a relative path) is
/// `None`, and the whole start-up decides. Pure.
fn plain_folder_launch(args: &[String]) -> Option<String> {
    let [arg] = args else { return None };
    let path = trim_arg(arg);
    let b = path.as_bytes();
    let in_full = (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || path.starts_with(r"\\");
    // (`\\?\` and `\\.\` name devices and namespaces, not folders to open from here)
    let device = path.starts_with(r"\\?\") || path.starts_with(r"\\.\");
    (in_full && !device).then(|| path.to_string())
}

/// A folder or file named on the command line as a full path. A relative name (`.`, `..`, `Photos`) is read from the
/// folder this launch ran in, here, before it can be handed to the running window: that window has a folder of its
/// own, so a relative name sent there opens the wrong place or nothing (issue 5696). Options, shell names and
/// addresses with a colon are not paths and pass through. Pure.
fn launch_arg_path(arg: &str, cwd: Option<&std::path::Path>) -> String {
    if arg.is_empty() || arg.contains(':') || arg.starts_with('/') || arg.starts_with('\\') || arg.starts_with('-') || !std::path::Path::new(arg).is_relative() {
        return arg.to_string();
    }
    let Some(cwd) = cwd else { return arg.to_string() };
    let mut full = cwd.to_path_buf();
    for part in std::path::Path::new(arg).components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = full.pop();
            }
            std::path::Component::Normal(name) => full.push(name),
            _ => return arg.to_string(),
        }
    }
    full.to_string_lossy().into_owned()
}

/// `launch_arg_path` read from this launch's own folder, with the folders' own names.
fn full_launch_path(arg: &str) -> String {
    in_own_names(launch_arg_path(arg, std::env::current_dir().ok().as_deref()))
}

/// A path another program hands over in its short form (`C:\WORK\AAAAAA~1`), written with the items' own names: programs that cannot
/// go past 260 characters pass a deep folder that way, and the address bar then showed the short names (issue 6224). Asks the disk,
/// only about a path with a `~`, and with a limit: a share that does not answer keeps the path as it came.
fn in_own_names(path: String) -> String {
    let b = path.as_bytes();
    let full = path.starts_with(r"\\") || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
    if !full || !path.contains('~') {
        return path;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let short = PathBuf::from(&path);
    std::thread::spawn(move || {
        let _ = tx.send(rf_win::wide::long_names(&[short]).remove(0));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(long) => long.to_string_lossy().into_owned(),
        Err(_) => path,
    }
}

#[cfg(all(test, windows))]
mod own_names_tests {
    use super::in_own_names;

    /// Issue 6224: a program that handed over `AAAAAA~1` got a window whose address bar said just that.
    #[test]
    fn a_short_path_opens_under_the_folders_own_names() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let dir = std::env::temp_dir().join(format!("rf-own-names-{}", std::process::id()));
        let deep = dir.join("a folder with a long name").join("another one inside it");
        std::fs::create_dir_all(&deep).unwrap();
        let wide: Vec<u16> = deep.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide` is NUL-terminated and the buffer is as long as it is said to be.
        let n = unsafe { windows::Win32::Storage::FileSystem::GetShortPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        let short = std::ffi::OsString::from_wide(&buf[..n]).to_string_lossy().into_owned();
        // (a volume can be set not to make short names: nothing to test there)
        if short.contains('~') {
            let long = in_own_names(short);
            assert!(long.ends_with(r"\a folder with a long name\another one inside it"), "{long}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        for as_it_is in [r"C:\no such folder here\AAAAAA~1", "~", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", r"D:\Photos"] {
            assert_eq!(in_own_names(as_it_is.to_string()), as_it_is);
        }
    }
}

/// Whether a plain folder launch is handed to the running instance before the rest of the start-up: the settings, logging, the
/// registry upkeep and the other things this process would do only to end a moment later. Not when a copy is started for a test
/// (`RUSTYFILES_MULTI_INSTANCE`), when rustyfiles is the default file manager (the shell then names a file to select a moment after
/// the folder, and this process waits for that: see `shell_select` in `main`), or when the path is a file (it goes to Explorer or
/// opens as an archive: the full start-up decides). A path that did not answer in time counts as a folder, as it does there. Pure.
fn hands_over_early(multi_instance: bool, default_file_manager: bool, is_dir: Option<bool>) -> bool {
    !multi_instance && !default_file_manager && is_dir != Some(false)
}

/// What the program was started with. A name that is not valid Unicode (folders from old disks and archives on Linux) gets a
/// replacement character: `std::env::args` ends the program at the first such one (issue 9023).
pub(crate) fn args() -> impl ExactSizeIterator<Item = String> {
    std::env::args_os().map(|a| a.into_string().unwrap_or_else(|a| a.to_string_lossy().into_owned()))
}

/// The folder the program was started with when its name is not valid Unicode, and so cannot be had from [`args`].
#[cfg(unix)]
fn folder_not_unicode() -> Option<PathBuf> {
    let given = std::env::args_os().nth(1).filter(|a| a.to_str().is_none())?;
    std::path::absolute(given).ok().filter(|p| is_dir_bounded(p.clone(), std::time::Duration::from_secs(2)) == Some(true))
}

/// The early hand-over of a launch that is one plain folder: true when the running instance has it and this process is done. False
/// leaves everything to the rest of `main`, which asks again in the same way (nobody ran: this process becomes the first instance
/// there, with its guard).
fn early_handover() -> bool {
    let args: Vec<String> = args().skip(1).collect();
    let Some(message) = plain_folder_launch(&args).map(in_own_names) else { return false };
    let multi = std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some();
    let default_file_manager = !multi && rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES);
    let is_dir = if multi || default_file_manager { None } else { is_dir_bounded(PathBuf::from(&message), std::time::Duration::from_secs(2)) };
    if !hands_over_early(multi, default_file_manager, is_dir) {
        return false;
    }
    // (a running copy that cannot be reached from here is dealt with where it always was)
    if rf_win::single_instance::runs_elevated_elsewhere(&rf_win::single_instance::instance_name()) {
        return false;
    }
    matches!(rf_win::handover::acquire(&message), rf_win::single_instance::Role::Forwarded)
}

#[cfg(test)]
mod early_handover_tests {
    use super::{hands_over_early, launch_arg_path, plain_folder_launch};

    fn one(a: &str) -> Vec<String> {
        vec![a.to_string()]
    }

    #[test]
    fn only_one_folder_in_full_is_a_plain_launch() {
        assert_eq!(plain_folder_launch(&one(r"D:\Photos")).as_deref(), Some(r"D:\Photos"));
        assert_eq!(plain_folder_launch(&one(r#""D:\My Photos\""#)).as_deref(), Some(r"D:\My Photos\"));
        assert_eq!(plain_folder_launch(&one("E:/")).as_deref(), Some("E:/"));
        // (a name of one no-break space keeps it)
        assert_eq!(plain_folder_launch(&one("\"D:\\Desktop\\\u{a0}\" ")).as_deref(), Some("D:\\Desktop\\\u{a0}"));
        assert_eq!(plain_folder_launch(&one(r"\\nas\share")).as_deref(), Some(r"\\nas\share"));
    }

    #[test]
    fn everything_else_goes_the_long_way() {
        for a in [
            "",
            "Photos",
            r"..\Photos",
            "--new-window",
            "--no-session",
            "--background",
            "--pick",
            r"/select,D:\a.txt",
            r"-select,D:\a.txt",
            "shell:Downloads",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "ftp://host/dir",
            r"search-ms:query=a&crumb=location:D:\x",
            r"\\?\D:\x",
            r"\\.\pipe\x",
            "D:",
            "D:x",
        ] {
            assert_eq!(plain_folder_launch(&one(a)), None, "{a:?}");
        }
        assert_eq!(plain_folder_launch(&[]), None);
        assert_eq!(plain_folder_launch(&[r"D:\a".to_string(), r"D:\b".to_string()]), None, "two folders are two tabs: the full start-up opens the rest");
        assert_eq!(plain_folder_launch(&[r"D:\a".to_string(), "--new-window".to_string()]), None);
    }

    #[test]
    fn a_relative_launch_path_is_read_from_the_folder_it_ran_in() {
        let cwd = std::path::Path::new("work").join("docs");
        let cwd_text = cwd.to_string_lossy().into_owned();
        assert_eq!(launch_arg_path(".", Some(&cwd)), cwd_text);
        assert_eq!(launch_arg_path("..", Some(&cwd)), "work");
        assert_eq!(launch_arg_path("photos", Some(&cwd)), cwd.join("photos").to_string_lossy().into_owned());
        assert_eq!(launch_arg_path(".", None), ".");
        for a in [r"D:\Photos", "shell:Downloads", "--help", r"/select,D:\a.txt", "ftp://host/dir"] {
            assert_eq!(launch_arg_path(a, Some(&cwd)), a, "{a:?}");
        }
    }

    #[test]
    fn the_early_hand_over_leaves_the_special_launches_alone() {
        assert!(hands_over_early(false, false, Some(true)));
        // a share that did not answer in time is a folder, as in the full start-up
        assert!(hands_over_early(false, false, None));
        // a file: Explorer or the archive view decides
        assert!(!hands_over_early(false, false, Some(false)));
        // a copy started for a test never hands over
        assert!(!hands_over_early(true, false, Some(true)));
        // the shell names the file to select a moment after the folder: this process has to stay for it
        assert!(!hands_over_early(false, true, Some(true)));
    }
}

/// Whether a non-elevated launch beside an already running elevated instance should open a
/// one-shot window instead of showing the "already running as administrator" dialog (issue 2591).
///
/// True only for interactive launches that carry an explicit target (a folder, `--select`, shell
/// location, etc.) — e.g. Steam's "Browse local files" or `Folder\shell\open`. Empty launches
/// (opening the app shortcut without a path) and windowless starts (`--background`, `--no-window`)
/// keep the #1732 behavior.
fn elevated_handoff_opens_one_shot(message: &str, background_start: bool, no_window: bool) -> bool {
    !background_start && !no_window && !message.trim().is_empty()
}

#[cfg(test)]
mod elevated_handoff_tests {
    use super::elevated_handoff_opens_one_shot;

    #[test]
    fn opens_one_shot_for_explicit_targets_only() {
        assert!(!elevated_handoff_opens_one_shot("", false, false), "empty shortcut launch keeps #1732 dialog");
        assert!(!elevated_handoff_opens_one_shot("   ", false, false), "whitespace-only message is empty");
        assert!(elevated_handoff_opens_one_shot(r"C:\Program Files (x86)\Steam\steamapps\common\Game", false, false), "folder launch opens one-shot window");
        assert!(elevated_handoff_opens_one_shot(&format!("{}{}", crate::workspace::SELECT_PREFIX, r"C:\work\a.txt"), false, false), "--select opens one-shot window");
        assert!(!elevated_handoff_opens_one_shot(crate::search_pipe::START_MSG, true, false), "background start never opens a window");
        assert!(!elevated_handoff_opens_one_shot(crate::search_pipe::START_MSG, false, true), "--no-window never opens a window");
    }
}

/// The file a command line asks to be shown selected: Explorer's `/select,<file>` (or `-select,`, and `/select, <file>` with the path as
/// the next argument), or `--select <file>` / `--select=<file>` (issue 848). Quotes and spaces around the path are dropped.
/// Decodes a `file://` URI (as passed by desktop launchers and browsers)
/// into a local filesystem path; non-`file://` arguments are returned unchanged.
fn decode_file_uri_arg(s: &str) -> String {
    let Some(rest) = s.get(..7).filter(|p| p.eq_ignore_ascii_case("file://")).map(|_| &s[7..]) else {
        return s.to_string();
    };
    let path_part = if rest.starts_with('/') {
        rest
    } else if rest.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("localhost/")) {
        &rest[9..]
    } else {
        return s.to_string();
    };
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    // In file:///C:/... the slash before the drive belongs to the URI. Keeping it makes the path relative on Windows.
    #[cfg(windows)]
    if matches!(out.as_slice(), [b'/', drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()) {
        out.remove(0);
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn select_arg(args: &[String]) -> Option<String> {
    let clean = |s: &str| Some(decode_file_uri_arg(trim_arg(s))).filter(|s| !s.is_empty());
    let first = args.first()?;
    let lower = first.to_ascii_lowercase();
    if lower == "--select" {
        return args.get(1).and_then(|p| clean(p));
    }
    if lower.starts_with("--select=") {
        return clean(&first["--select=".len()..]);
    }
    let all = args.join(" ");
    let lower = all.to_ascii_lowercase();
    (lower.starts_with("/select,") || lower.starts_with("-select,")).then(|| clean(&all[8..])).flatten()
}

/// The window layer the program is built with is rf-gpui, our fork of the official GPUI, and only it.
///
/// WHY. Every gpui crate is taken from the fork through `[patch.crates-io]`, and a patch only applies while its version is the one
/// the dependency graph asks for. An update that pulls in a newer gpui can leave the patch unused:
/// cargo only warns, builds the registry's layer, and everything the fork adds (drawing on demand, the drag and drop effects, the
/// hybrid renderer and the fast start) is gone without an error. That happened in a sibling project (rustyeq, 2026-12-04: a
/// minimized window repainted for every screen refresh). The patch is in the root Cargo.toml; this test is the lock on it.
#[cfg(test)]
mod fork_tests {
    #[test]
    fn the_lock_file_has_one_window_layer_and_it_is_our_fork() {
        let lock = include_str!("../../../Cargo.lock");
        for name in ["gpui", "gpui_platform", "gpui_platform_windows", "gpui_renderer_d3d11"] {
            let mut sources = Vec::new();
            let mut lines = lock.lines();
            while let Some(line) = lines.next() {
                if line.trim() == format!("name = \"{name}\"") {
                    // (name, version, then the source; a path patch has no source line)
                    let source = lines.by_ref().take(2).find(|l| l.starts_with("source = ")).unwrap_or("source = (a local path)");
                    sources.push(source.to_string());
                }
            }
            assert_eq!(sources.len(), 1, "exactly one {name} in Cargo.lock: {sources:?}");
            assert!(!sources[0].contains("registry+"), "{name} comes from the registry, the fork's patch is not applied: {}", sources[0]);
        }
    }
}

#[cfg(test)]
mod select_arg_tests {
    fn sel(args: &[&str]) -> Option<String> {
        super::select_arg(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[cfg(windows)]
    #[test]
    fn local_file_uris_name_an_absolute_windows_path() {
        use std::path::Path;
        let selected = sel(&["--select", "file:///C:/My%20Files/a.txt"]).unwrap();
        assert!(Path::new(&selected).is_absolute(), "{selected}");
        assert_eq!(Path::new(&selected), Path::new(r"C:\My Files\a.txt"));
        assert_eq!(sel(&["--select=FILE://localhost/C%3A/My%20Files/a.txt"]), Some(selected));
        assert_eq!(super::decode_file_uri_arg("file:///d:/"), "d:/");
        assert_eq!(super::decode_file_uri_arg("file:///data/a%20b"), "/data/a b");
        assert_eq!(super::decode_file_uri_arg("file://server/share"), "file://server/share");
        assert_eq!(super::decode_file_uri_arg("file:///C:relative"), "/C:relative");
    }

    #[test]
    fn explorers_select_and_the_dashed_form_name_the_same_file() {
        let want = Some(r"C:\work\a b.txt".to_string());
        assert_eq!(sel(&[r"/select,C:\work\a b.txt"]), want);
        assert_eq!(sel(&[r#"/select,"C:\work\a b.txt""#]), want, "quoted");
        assert_eq!(sel(&["/select,", r"C:\work\a b.txt"]), want, "the path as the next argument");
        assert_eq!(sel(&[r"-SELECT,C:\work\a b.txt"]), want);
        assert_eq!(sel(&["--select", r"C:\work\a b.txt"]), want, "issue 848");
        assert_eq!(sel(&["--SELECT", r#""C:\work\a b.txt""#]), want);
        assert_eq!(sel(&[r"--select=C:\work\a b.txt"]), want);
        assert_eq!(sel(&["--select"]), None, "no path");
        assert_eq!(sel(&[r"C:\work"]), None, "a folder alone is not a selection");
        assert_eq!(sel(&[]), None);
    }
}

/// Whether a launch argument that no option of ours took is a mistyped one, and not a file or folder whose name starts that way.
/// Explorer's own switches (`/select,`, `/e,`) begin with a slash or one dash and still go to Explorer.
fn unknown_option(arg: &str, there: impl Fn(&std::path::Path) -> bool) -> bool {
    arg.starts_with("--") && !there(std::path::Path::new(arg))
}

/// Names the option where the caller can read it, as `rustyfiles convert` does; in a message box when there is no terminal (a
/// shortcut, Win+R).
fn tell_unknown_option(arg: &str) {
    if !state_api::write_out(&format!("unknown option: {arg}")) {
        crate::i18n::set(settings::Settings::load_readonly().map_or(crate::i18n::Lang::System, |s| s.language));
        rf_win::single_instance::notice("rustyfiles", &format!("{} {arg}", t!("Bilinmeyen seçenek:")));
    }
}

#[cfg(test)]
mod unknown_option_tests {
    use super::unknown_option;

    #[test]
    fn only_a_dashed_word_that_is_no_file_or_folder_is_an_unknown_option() {
        assert!(unknown_option("--whatever", |_| false));
        assert!(unknown_option("--whatever=1", |_| false));
        assert!(!unknown_option("--a folder", |p| p == std::path::Path::new("--a folder")), "a folder of that name");
        for a in [r"/select,D:\a.txt", r"-select,D:\a.txt", r"/e,D:\", r"/root,D:\", "shell:Downloads", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", r"D:\--gone", "gone"] {
            assert!(!unknown_option(a, |_| false), "{a:?}");
        }
    }
}

/// `Path::is_dir` with a time limit (it can block for the SMB timeout on an offline share).
pub(crate) fn is_dir_bounded(p: PathBuf, limit: std::time::Duration) -> Option<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(p.is_dir());
    });
    rx.recv_timeout(limit).ok()
}

/// A launcher can pass a file URI for every folder (issue 125). Decode the later ones just like the first, before checking the disk.
fn folder_launch_arg(arg: &str) -> String {
    full_launch_path(&decode_file_uri_arg(trim_arg(arg)))
}

/// Paths checked for being folders side by side, against one deadline: shares that do not answer cost the limit once, not each.
struct FolderChecks {
    deadline: std::time::Instant,
    checks: Vec<(String, std::sync::mpsc::Receiver<bool>)>,
}

impl FolderChecks {
    fn start(paths: Vec<String>, limit: std::time::Duration) -> Self {
        Self::start_with(paths, limit, std::path::Path::is_dir)
    }

    fn start_with(paths: Vec<String>, limit: std::time::Duration, is_dir: fn(&std::path::Path) -> bool) -> Self {
        let deadline = std::time::Instant::now() + limit;
        let checks = paths
            .into_iter()
            .map(|p| {
                let (tx, rx) = std::sync::mpsc::channel();
                let path = PathBuf::from(&p);
                std::thread::spawn(move || {
                    let _ = tx.send(is_dir(&path));
                });
                (p, rx)
            })
            .collect();
        Self { deadline, checks }
    }

    /// The folders in the order given, each once the paths before it are known; no answer by the deadline counts as no folder.
    fn each_folder(self, mut found: impl FnMut(String)) {
        for (path, rx) in self.checks {
            if rx.recv_timeout(self.deadline.saturating_duration_since(std::time::Instant::now())) == Ok(true) {
                found(path);
            }
        }
    }
}

#[cfg(test)]
mod folder_checks_tests {
    use super::FolderChecks;
    use std::time::{Duration, Instant};

    #[test]
    fn extra_folder_arguments_decode_file_uris_once_and_keep_plain_paths() {
        let paths = [r#""file:///tmp/Second%20folder""#, "/tmp/literal%20name", "file://localhost/tmp/Third%2520folder"];
        let paths = paths.map(super::folder_launch_arg);
        assert_eq!(paths, ["/tmp/Second folder", "/tmp/literal%20name", "/tmp/Third%20folder"]);
    }

    /// "slow…" paths answer after 10 s, as a share whose server is gone does; "…dir" ones are folders.
    fn fake_is_dir(p: &std::path::Path) -> bool {
        let name = p.to_string_lossy();
        if name.starts_with("slow") {
            std::thread::sleep(Duration::from_secs(10));
        }
        name.ends_with("dir")
    }

    #[test]
    fn folders_come_in_order_and_shares_that_do_not_answer_cost_the_limit_once() {
        let begun = Instant::now();
        let mut found = Vec::new();
        let paths = ["a-dir", "slow1-dir", "b-file", "slow2-dir", "slow3-dir", "c-dir"].map(String::from).to_vec();
        FolderChecks::start_with(paths, Duration::from_secs(1), fake_is_dir).each_folder(|p| found.push(p));
        assert_eq!(found, ["a-dir", "c-dir"]);
        // one after the other, the three that do not answer would take three times the limit
        assert!(begun.elapsed() < Duration::from_secs(2), "{:?}", begun.elapsed());
    }
}

/// A shell namespace argument resolved to a folder we list ourselves that is not on the file
/// system (see `rf_win::shellfolder::browsable`), within `limit`.
fn shell_place_bounded(arg: &str, limit: std::time::Duration) -> Option<rf_win::shellfolder::Place> {
    let (tx, rx) = std::sync::mpsc::channel();
    let arg = arg.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(rf_win::shellfolder::browsable(&arg));
    });
    rx.recv_timeout(limit).ok().flatten().filter(|p| p.fs_path.is_none())
}

/// The last thing a process of rustyfiles does, after [`main`] has returned and what it held is dropped, and before the `exit` of an
/// update: one that has drawn a PDF page (DirectLook, the converter) ends here, see `rf_win::look::pdf::end_process_after_use`. Any
/// other goes on to its usual end. The last lines of the log are written first: the thread that writes them ends with the process.
pub fn end_after_pdf(code: i32) {
    logfile::flush();
    rf_win::look::pdf::end_process_after_use(code);
}

/// rustyfiles'ın girişi.
/// Start-up timing (`RUSTYFILES_TRACE_START=1`, logged at info): milliseconds since the process
/// was created, at the steps before the first window.
pub(crate) fn start_mark(step: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("RUSTYFILES_TRACE_START").is_some()) {
        eprintln!("start: {step} at {} ms", rf_win::process_age_ms());
    }
}

fn configure_text_encoding() {
    // chardetng expects a country-code TLD. Use the same regional ANSI code
    // page as the sidebar preview to select a hint for legacy Chinese text.
    let hint: Option<&'static [u8]> = match rf_win::encoding::legacy_ansi_codepage() {
        936 => Some(b"cn"),
        950 => Some(b"tw"),
        _ if rf_win::encoding::user_locale_is_turkish() => Some(b"tr"),
        _ => None,
    };
    rf_core::textload::set_locale_hint(hint);
}

fn run_ui(interface: rf_ui::Interface, launch: impl FnOnce(&mut App) + 'static) {
    // (before the first swap chain of the process, or it does nothing: issue 6053)
    #[cfg(windows)]
    rf_win::vblank::follow_real_rate();
    gpui_platform::application().with_assets(rf_ui::IconAssets).run(move |cx| {
        // (the shell's launches go off this thread: see rf_win::shell::off_ui)
        rf_win::shell::mark_ui_thread();
        start_mark("app running");
        settings::follow_system_motion(cx);
        rf_ui::init(cx, interface);
        // The pointer hides while text is typed into a field and at no other key: Space, a letter or a shortcut pressed over a file
        // list took it away until the mouse moved, with nothing typed anywhere (issue 6179).
        cx.set_cursor_hide_mode(gpui::CursorHideMode::OnTextInput);
        launch(cx);
    });
}

pub fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    rf_win::memory::configure_heap();
    // (a Dock started in a process group of its own passed "Ctrl+C off" on to every cmd it opened, issue 3318)
    #[cfg(windows)]
    rf_win::shell_switch::allow_ctrl_c();
    // Only the Dock's fixed switch takes this value. Remove it before starting any other process.
    #[cfg(windows)]
    let island_select = if args().nth(1).as_deref() == Some(dock::hyperisland::open::SELECT_ARG) {
        let Ok(file) = std::env::var(dock::hyperisland::open::SELECT_ENV) else { return };
        unsafe { std::env::remove_var(dock::hyperisland::open::SELECT_ENV) };
        let path = std::path::Path::new(&file);
        if !path.is_absolute() || file.chars().any(char::is_control) { return }
        let Some((parent, name)) = workspace::selection_for(path) else { return };
        Some((file, parent, name))
    } else {
        None
    };
    // `--directlook ...`: DirectLook, the preview, which runs in this program since it stopped being a copy of it of its own (63 MB
    // of the Setup). Before everything else: it is a program of its own with its own start-up (look::app::main).
    if args().nth(1).as_deref() == Some(look::app::DISPATCH_ARG) {
        look::app::main();
        return;
    }
    // `--delete-shared-desktop <path>...`: the elevated copy that deletes items of the Public Desktop after Windows' administrator
    // prompt, and nothing else: before the wait for an older copy and every other start-up step (see rf_win::desktop::shared_delete)
    if args().nth(1).as_deref() == Some(rf_win::desktop::shared_delete::ARG) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(rf_win::desktop::shared_delete::helper_main(&rest));
    }
    // `--dialog-jump <window> <folder>`: takes another program's Open / Save window to a folder and ends (rf_win::dialog_jump::go).
    // Before the wait for an older copy: the window is on the screen and the user looks at it
    #[cfg(windows)]
    if args().nth(1).as_deref() == Some(rf_win::dialog_jump::ARG) {
        let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        std::process::exit(rf_win::dialog_jump::helper_main(&rest));
    }
    // `--release-taskbar-autohide`: started by the beside-guard after the Dock dies (issue 4697), puts the user's own
    // taskbar auto-hide value back and exits before the single-instance wait or any window is opened.
    #[cfg(windows)]
    if args().nth(1).as_deref() == Some(rf_win::taskbar_autohide::RELEASE_ARG) {
        if let Some(dir) = settings::app_dir() {
            rf_win::taskbar_autohide::release(&dir);
        }
        return;
    }
    start_mark("main");
    shell::timing::mark("main");
    wait_for_the_old_one();
    // Not in the installation folder: the updater renames it, and Windows refuses while it is a working directory of this process
    // or of anything this process starts (`rf_win::ownfolder`). Before everything else, so that every child inherits the way out.
    rf_win::ownfolder::leave();
    // `--menu-ask <class id> <kind> <path>…`: one right-click menu extension asked in a process of its own (see rf_win::menuskip)
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|a| a == rf_win::menuskip::ARG) {
        rf_win::menuskip::helper_main();
    }
    // `--open-with-folder <file> <property> <1|0>`: a file opened in a packaged app with its folder, from a process that ends at once
    // (see rf_win::neighbours::launch)
    if args().nth(1).as_deref() == Some(rf_win::neighbours::ARG) {
        std::process::exit(rf_win::neighbours::helper_main());
    }
    // `--ime-settings <text service> <language> <profile>`: an IME's own settings, asked of the IME in a process that ends with them,
    // from the dock's menu on the input language (see rf_win::inputlang::settings_helper_main)
    if args().nth(1).as_deref() == Some(rf_win::inputlang::SETTINGS_ARG) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(rf_win::inputlang::settings_helper_main(&rest));
    }
    // `--thumb-helper`: the process that decodes video thumbnails for the file manager, nothing else (see video_thumb): no window, no
    // settings, no logging; it talks on stdin and stdout and ends with them
    if video_thumb_helper::is_arg(args().nth(1).as_deref()) {
        std::process::exit(video_thumb_helper::run());
    }
    // `--sound-helper`: the process that reads and plays the sounds of the grid's tiles, nothing else (see sound_helper)
    if sound_helper::is_arg(args().nth(1).as_deref()) {
        std::process::exit(sound_helper::run());
    }
    // `--audio-helper <file> ...`: one audio file converted in a process of its own, nothing else (see convert_audio)
    if convert_audio::is_arg(args().nth(1).as_deref()) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(convert_audio::run(&rest));
    }
    // `--convert-video-helper <source> <new file> ...`: the process that converts one video with Windows' Media Foundation, nothing
    // else (see convert_video): no window, no settings, no logging; it answers on stdout and ends with the file
    if convert_video_helper::is_arg(args().nth(1).as_deref()) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(convert_video_helper::run(&rest));
    }
    // `--cursor-blur`: the pointer motion blur's helper, nothing else (see cursor_blur): no settings, no logging, a window of its own
    // that clicks fall through; it reads its settings on stdin and ends with it
    if cursor_blur::is_arg(args().nth(1).as_deref()) {
        std::process::exit(cursor_blur::run());
    }
    // `--state`: the running rustyfiles' open folders and selection as JSON, when the user has allowed it (issue 690; see state_api)
    if args().nth(1).as_deref() == Some("--state") {
        std::process::exit(state_api::cli_main());
    }
    // `copy <items...> --to <folder>`: our copy engine from a terminal or a script, no window (see copy_cli)
    if args().nth(1).as_deref() == Some(copy_cli::ARG) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(copy_cli::run(&rest));
    }
    // `convert <files...> --to <format>`: the converter from a terminal or a script, no window (see convert_cli)
    if args().nth(1).as_deref() == Some(convert_cli::ARG) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(convert_cli::run(&rest));
    }
    if args().nth(1).as_deref() == Some(convert_cli::HEIF_WORKER_ARG) {
        let rest: Vec<_> = std::env::args_os().skip(2).collect();
        std::process::exit(convert_cli::run_heif_worker(&rest));
    }
    // `--table-helper <file> <format>`: one table file converted in a process of its own, nothing else (see convert_table)
    if convert_table::is_arg(args().nth(1).as_deref()) {
        let rest: Vec<String> = args().skip(2).collect();
        std::process::exit(convert_table::run(&rest));
    }
    // `--shell-probe`: what the shell host finds, windowless and read-only, before anything else is done (see shell::probe)
    if args().nth(1).as_deref() == Some(shell::probe::ARG) {
        std::process::exit(shell::probe::run());
    }
    // Velopack (installer / updater): first, it may run an install hook and exit
    installer::startup();
    // `--snip` while rustyfiles already runs: the running one takes it, without the wait for a start (issue 2810)
    if snip::is_arg(args().nth(1).as_deref()) && snip::hand_over() {
        return;
    }
    // `--start`: the running dock opens or closes its Start and this process ends (issue 8438). With no dock there is no Start to
    // open: no window comes up instead, and the exit code 1 tells the script.
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|a| a == dock::control::START_ARG)  {
        std::process::exit(if dock::control::hand_over_start() { 0 } else { 1 });
    }
    // A folder opened while rustyfiles already runs: handed over before anything else of the start is done (see `early_handover`)
    if early_handover() {
        return;
    }
    // the id Velopack gives the Start menu / taskbar shortcuts: a pin survives updates
    rf_win::window::set_app_id(installer::window_app_id());
    install_panic_log();
    // (before any shell code is loaded: see the module)
    rf_win::fp_guard::install();
    rf_win::shell::suppress_critical_error_dialogs();
    // before any shell icon/thumbnail work: see keep_gdiplus_alive (loader-lock deadlock)
    rf_win::thumbs::keep_gdiplus_alive();
    // Logs go to stderr and to rustyfiles.log in the settings folder; override the level with
    // RUST_LOG, or with log-filter.txt in the settings folder (`logfile::filter_override`: the shell host the guard starts gets no
    // RUST_LOG of ours). The hybrid renderer (gpui_platform_windows and gpui_renderer_d3d11 in the new fork, gpui_windows before) logs its GPU/CPU switches at info level.
    let filter = std::env::var("RUST_LOG").ok().filter(|f| !f.trim().is_empty()).or_else(logfile::filter_override).unwrap_or_else(|| "warn,gpui_windows=info,gpui_platform_windows=info,gpui_renderer_d3d11=info,rustyfiles::start=info".to_string());
    env_logger::Builder::new()
        .parse_filters(&filter)
        .target(env_logger::Target::Pipe(logfile::Later::new()))
        .format_timestamp_millis()
        .init();
    start_mark("logging");
    // programs started from here get the variables as the user last set them (issue 3818)
    #[cfg(windows)]
    rf_win::userenv::follow();
    // before any desktop of ours runs: Explorer's icons left hidden by a dock that was killed are shown again (issue 2782)
    shell::cover::recover_explorer_icons();
    // `rustyfiles --shell-restart [--log=<filter>|--log=off]`: the running shell host (or dock) ends and starts again, the guard does not
    // count it as a crash; with `--log` the new one logs with that filter (kept in log-filter.txt until `--log=off`)
    if args().nth(1).as_deref() == Some("--shell-restart") {
        logfile::exit(shell_restart_cli(args().skip(2).collect()));
    }
    // a copy of this exe showing the update window while the installed one is replaced
    if args().nth(1).as_deref() == Some(update_splash::ARG) {
        update_splash::run();
        return;
    }
    // The start at sign-in: the dock first, before anything of the app's own is prepared (see `dock::control::start_early`). One
    // line in the log says how long after Explorer this process came, so that a slow sign-in can be read from the log afterwards.
    // Not for a test copy that runs beside the real app.
    if args().nth(1).as_deref() == Some(background::START_ARG) && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() {
        let age = rf_win::process_age_ms();
        // (Explorer first: started before its desktop was there, the Dock left some PCs without Explorer's desktop, Win+R and the
        // user's start-up programs, see `wait_for_explorers_desktop`)
        #[cfg(windows)]
        if let Some(waited) = rf_win::shell_switch::wait_for_explorers_desktop(std::time::Duration::from_secs(30)) {
            log::info!(target: "rustyfiles::start", "sign-in start: waited {} ms for Explorer's desktop", waited.as_millis());
        }
        let started = dock::control::start_early(&settings::Settings::load());
        let after_explorer = rf_win::explorer_age_ms().map(|e| e.saturating_sub(rf_win::process_age_ms()));
        log::info!(
            target: "rustyfiles::start",
            "sign-in start: this process was created {} after Explorer's and reached this line {age} ms later; the dock was {} at {} ms",
            after_explorer.map_or("an unknown time".to_string(), |ms| format!("{ms} ms")),
            if started { "started" } else { "not started here (off, running already, or a side process)" },
            rf_win::process_age_ms()
        );
    }

    // rustyfiles is this session's shell but its guard is gone (an update ends it): started again first (see `shell::lost_guard`).
    // Only a start the user means (Velopack starts the app with no argument): never the background start, which a guard (or
    // Explorer) makes, and never a test copy.
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && shell::lost_guard::looks_at_start(args().nth(1).as_deref()) {
        std::thread::spawn(shell::lost_guard::restart_if_lost);
    }

    // As default file manager we also receive shell namespaces (Control Panel = "::{…}") and
    // non-folders: hand those back to Explorer so nothing becomes unreachable.
    // The folder check is bounded: an offline network path must not keep the window from
    // appearing for the whole SMB timeout. Undecided after 2 s = treat as a (slow) folder.
    // `--settings=<category>/<page>#<id>` (design 4.13, `settings_nav::place_from_arg`): `preview/directlook` from DirectLook's
    // tray menu, `dock/dock` from the Dock, `system/diagnostics#action:speed_test` for the speed test; the old names
    // (`directlook`, `dock`, `speed`, `shell/dockright`...) still open what they opened
    let settings_arg = args().nth(1).and_then(|a| a.strip_prefix("--settings=").map(str::to_string));
    // `--link rustyfiles://addon/<id>`: a link on a web page, by the scheme `after_install_or_update` registers. It opens the add-on's
    // card; a link that names none opens the store
    #[cfg(windows)]
    let settings_arg = settings_arg.or_else(|| {
        (args().nth(1).as_deref() == Some(rf_win::link_scheme::ARG)).then(|| {
            let link = args().nth(2).unwrap_or_default();
            rf_win::link_scheme::addon_of(&link).map_or_else(|| "addons".to_string(), |id| format!("addons#{}{id}", settings_view::ADDON_ID))
        })
    });
    let open_look_settings = settings_arg.is_some();
    // `--pick <pipe>`: an app's Open/Save dialog (rustyfiles_dialog.dll) asks for a file
    let pick = (args().nth(1).as_deref() == Some("--pick")).then(|| args().nth(2)).flatten();
    // `--bar-preview`: our taskbar, as an ordinary window (see taskbar_preview)
    // `--desktop-preview`: our desktop, as an ordinary window (see shell::desktop); treated like the bar preview everywhere below
    let desktop_preview = args().nth(1).as_deref() == Some(shell::desktop::args::ARG);
    // `--switcher-preview`: our window switcher, shown once (see shell::switcher); also treated like the bar preview below
    let switcher_preview = args().nth(1).as_deref() == Some(shell::switcher::ARG);
    let bar_preview = desktop_preview || switcher_preview || args().nth(1).as_deref() == Some("--bar-preview");
    // `--quick-search`: the quick search window, as its hotkey opens it (a shortcut of the
    // user's own can run this)
    let quick_search = args().nth(1).as_deref() == Some(quick_search::LAUNCH_ARG);
    // `--hd-follow=<gid>`: started by HyperDownload's browser host: show that download (in the running window, or in a new one)
    let hd_follow = args().nth(1).and_then(|a| a.strip_prefix("--hd-follow=").map(str::to_string));
    // `--dock`: the dock (see dock/), a process of its own that lives beside the main rustyfiles. `--shell` is the same process under
    // its new name, the shell host (see shell/): the one with the desktop cover, the shell mode and the probe.
    let dock = shell::is_host_arg(args().nth(1).as_deref());
    // `--snip` with no rustyfiles running to take it: our own screen snip and nothing else (see snip/), no window of the app
    let snip_only = snip::is_arg(args().nth(1).as_deref());
    // `--no-window`: the main app with no window, started by the dock so that its search has the file index (see search_pipe)
    let no_window = args().nth(1).as_deref() == Some(search_pipe::START_ARG);
    // the start at sign-in: no window (see background::START_ARG)
    let background_start = args().nth(1).as_deref() == Some(background::START_ARG);
    if bar_preview || dock {
        quick_search::disable_hotkey();
    }
    if dock {
        // before the settings are loaded: the dock owns no tray icon, no name index and no hotkey
        background::DOCK_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
        // which mode it runs in: found by looking at the shell window (read-only); only logged for now
        shell::note_host_start(&args().skip(1).collect::<Vec<_>>());
    }
    let arg = args()
        .nth(1)
        .map(|a| decode_file_uri_arg(trim_arg(&a)))
        .filter(|a| !a.is_empty());
    let arg = arg.filter(|_| !open_look_settings && pick.is_none() && !bar_preview && !quick_search && !dock && !no_window && !background_start && !snip_only);
    // jump list task "New window"
    let new_window = arg.as_deref() == Some(rf_win::jumplist::NEW_WINDOW_ARG);
    let no_session = arg.as_deref() == Some(workspace::NO_SESSION_ARG);
    // `--downloads`: HyperDownload's window (a running rustyfiles opens it; a first start opens it beside its own window)
    let downloads_window = arg.as_deref() == Some(downloads_view::LAUNCH_ARG);
    // (`--hd-follow=` is not a folder either: it was handed to Explorer, which opened Documents, and the download was never shown)
    let arg = arg.filter(|_| !new_window && !no_session && !downloads_window && hd_follow.is_none());
    let win_e = arg.as_deref() == Some(workspace::WIN_E_ARG);
    let explicit_this_pc = win_e || arg.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(workspace::WIN_E_PLACE));
    // Win+E starting a fresh process opens where File Explorer is set to open (This PC or Home).
    let arg = if win_e { Some(workspace::win_e_place().to_string()) } else { arg };
    // a relative folder is read from here, not from the running window it may be handed to (issue 5696)
    // (the folder exactly as it was given, when that was a short form: the shell asks for a selection under that name, see `shell_select`)
    let short_dir = arg.clone().filter(|a| a.contains('~'));
    let arg = arg.map(|a| full_launch_path(&a));
    let short_dir = short_dir.filter(|a| arg.as_ref().is_some_and(|own| own != a));
    // several folders on the command line (issue 125): a first one that is gone (moved, renamed) is passed over, not handed to Explorer
    // with its error, and the first one that is there opens instead; `first_taken` is how many arguments that used up
    let mut first_taken = 1;
    let arg = match arg {
        Some(a) if args().nth(2).is_some() && !a.starts_with("::") && !a.to_ascii_lowercase().starts_with("shell:") && !a.starts_with("/") && !a.starts_with('-') && !std::path::Path::new(&a).exists() => {
            let later = args()
                .enumerate()
                .skip(2)
                .map(|(i, x)| (i, folder_launch_arg(&x)))
                .find(|(_, x)| !x.is_empty() && !x.starts_with("--") && is_dir_bounded(PathBuf::from(x), std::time::Duration::from_secs(2)) == Some(true));
            match later {
                Some((i, x)) => {
                    first_taken = i;
                    Some(x)
                }
                None => Some(a),
            }
        }
        other => other,
    };
    let mut start: Option<Location> = None;
    // Explorer's `/select,<file>`: its folder, with the file selected
    // (callers also write `/select, <file>`: the path then comes as the next argument)
    // (and `--select <file>`, issue 848: the same for scripts and agents that do not know Explorer's form)
    let all_args = args().skip(1).collect::<Vec<_>>();
    let dashed_select = all_args.first().is_some_and(|a| a.eq_ignore_ascii_case("--select") || a.to_ascii_lowercase().starts_with("--select="));
    let mut select = {
        select_arg(&all_args)
            .map(|file| full_launch_path(&file))
            // bounded like the folder check below: an offline share must not hold the window
            .filter(|file| {
                PathBuf::from(file)
                    .parent()
                    .is_some_and(|d| is_dir_bounded(d.to_path_buf(), std::time::Duration::from_secs(2)) != Some(false))
            })
    };
    if dashed_select && select.is_none() {
        // (not handed to Explorer, which knows no `--select`: the caller is told by the exit code)
        log::warn!("--select: no such folder: {:?}", all_args.get(1..));
        logfile::exit(2);
    }
    if let Some(file) = &select {
        let p = PathBuf::from(file);
        start = p.parent().map(|d| Location::Path(d.to_path_buf()));
        *workspace::START_SELECT.lock().unwrap() = p.file_name().map(|n| n.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    if let Some((file, parent, name)) = island_select {
        select = Some(file);
        start = Some(parent);
        *workspace::START_SELECT.lock().unwrap() = Some(name);
    }
    let arg = if select.is_some() { None } else { arg };
    #[cfg(unix)]
    let arg = match folder_not_unicode() {
        Some(folder) => {
            start = Some(Location::Path(folder));
            None
        }
        None => arg,
    };
    // desktop icons (This PC, Recycle Bin) arrive as shell namespaces: those we show ourselves
    if let Some(loc) = arg.as_deref().and_then(Location::from_shell_name) {
        start = Some(loc);
    } else if let Some(arg) = arg {
        let shell_namespace = arg.starts_with("::") || arg.to_ascii_lowercase().starts_with("shell:");
        // a namespace folder we can list ourselves (a phone, Network, a library…) opens here;
        // Control Panel and other applets (and anything that does not enumerate) stay with Explorer.
        // Bounded like the folder check: a device that hangs must not keep the window away.
        let shell_place = if shell_namespace { shell_place_bounded(&arg, std::time::Duration::from_secs(3)) } else { None };
        if let Some(place) = shell_place {
            start = Some(Location::Shell { parsing: place.parsing, name: place.name });
        } else {
            // a network server root (\\nas) isn't a "directory" to Rust, but we browse its shares
            // (an FTP address is browsed here too: it went to Explorer)
            // an empty optical or removable drive root (e.g. D:\) also answers is_dir() == false: keep
            // it here so we show the no-media view instead of handing it to Explorer's "Insert disk" box
            let present_drive_root = {
                let s = arg.strip_prefix(r"\\?\").unwrap_or(&arg);
                let b = s.trim_end_matches(['\\', '/']).as_bytes();
                b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && rf_win::drives::letter_present(b[0] as char)
            };
            let cloud = rf_core::hyperdrive::is_cloud(std::path::Path::new(&arg));
            let server = cloud || rf_win::network::server_root(std::path::Path::new(&arg)).is_some()
                || rf_win::ftp::is_remote(std::path::Path::new(&arg))
                || present_drive_root;
            let is_dir = if shell_namespace {
                Some(false)
            } else if server {
                Some(true)
            } else {
                is_dir_bounded(PathBuf::from(&arg), std::time::Duration::from_secs(2))
            };
            // a browsable archive (DirectLook's "rustyfiles'ta aç") opens like a folder, here
            let archive = !cloud && !shell_namespace && archive_view::is_browsable(std::path::Path::new(&arg));
            // Every option of ours was taken out above, and Explorer has none with two dashes: handed to it, a mistyped one opened
            // Explorer, and the same one again within 5 s (`forwarded_recently`) a window of ours at a place that is not there (issue 5696)
            if is_dir == Some(false) && !archive && unknown_option(&arg, |p| p.exists()) {
                log::warn!("unknown option: {arg}");
                tell_unknown_option(&arg);
                logfile::exit(2);
            }
            if is_dir == Some(false) && !archive {
                #[cfg(windows)]
                {
                    // Explorer opens folders through the verb we took over: what we just handed it may
                    // come straight back. Never ping-pong; a path is then shown here (with its error).
                    rf_win::handover::trace("main: not a folder for us (or a namespace we do not list): to Explorer unless it just came from there");
                    // A place of the shell (Control Panel, Fonts) goes through Explorer's own verb, which never comes back here
                    // (issue 2273: handed over as `explorer.exe ::{CLSID}`, it came back through our verb and the guard dropped it)
                    if rf_win::default_fm::is_shell_place(&arg) {
                        rf_win::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                        if rf_win::default_fm::open_place_in_explorer(&arg) {
                            rf_win::handover::trace("main: a place of the shell, opened by Explorer's own verb; this process ends");
                            return;
                        }
                    }
                    if !rf_win::default_fm::forwarded_recently(&arg) {
                        rf_win::default_fm::note_forward(&arg);
                        rf_win::handover::trace("main: handed to Explorer, this process ends");
                        rf_win::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                        let _ = std::process::Command::new("explorer.exe").arg(&arg).spawn();
                        return;
                    }
                }
                if shell_namespace {
                    return;
                }
                // a file path (or an archive type Windows browses but we don't, e.g. .cpio):
                // open its folder, with the file selected
                let p = PathBuf::from(&arg);
                if let (Some(dir), Some(name)) = (p.parent().filter(|_| p.is_file()), p.file_name()) {
                    start = Some(Location::Path(dir.to_path_buf()));
                    *workspace::START_SELECT.lock().unwrap() = Some(name.to_string_lossy().into_owned());
                    select = Some(arg.clone());
                }
            }
            if start.is_none() {
                start = Some(Location::Path(PathBuf::from(arg)));
            }
        }
    }
    // Cache the registry state for the settings page (read once, off the hot path).
    // A picker started for another app's Open/Save (--pick) only reads: whichever rustyfiles.exe
    // the dialog DLL started (a test build too) must not re-point the user's registrations.
    // The dock is a side process that only reads: it neither re-points the registrations nor cleans the main app's temp copies.
    // (nor from the switcher preview, a try-out of one window: it re-points nothing in the registry, config directory or not)
    // (nor from a portable copy while the installed one is there: those registrations are the installed copy's, discussion 1208)
    let portable_beside_installed = rf_win::portable::data_dir().is_some()
        && std::env::var_os("LOCALAPPDATA").is_some_and(|d| std::path::Path::new(&d).join(r"rustyfiles\current\rustyfiles.exe").is_file());
    let registers = pick.is_none() && !dock && !switcher_preview && std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() && !portable_beside_installed;
    let _ = std::thread::Builder::new().name("rf-start-checks".into()).spawn(move || {
        // copies opened/copied out of archives days ago, and drops from archivers a transfer never finished with
        if !dock {
            crate::archive_view::clean_temp();
            #[cfg(windows)]
            hyperdrive::transfer::temp::clean();
            crate::workspace::sweep_old_drops(&std::env::temp_dir());
        }
        // default file manager whose registered exe vanished (moved / rebuilt elsewhere):
        // re-point it here, or Windows can't open any folder. Not from test instances.
        if registers {
            // The archives' type name below is written, and compared, in the interface's language. This thread runs before the
            // language is set, and a launch that only hands its folder over never sets it: that one wrote the name in Turkish
            // (Explorer's Type column), the next start wrote it back, and so on at every start.
            crate::i18n::set(settings::Settings::load_readonly().map_or(crate::i18n::Lang::System, |s| s.language));
            if let Ok(me) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) {
                if rf_win::default_fm::heal(&me.display().to_string(), rf_win::default_fm::CLASSES) {
                    log::warn!("default file manager re-registered to {}", me.display());
                }
                if rf_win::default_fm::add_archives(&me.display().to_string(), rf_win::default_fm::CLASSES) {
                    log::warn!("default file manager: archive registration updated");
                }
                #[cfg(windows)]
                rf_win::default_fm::heal_menu_entry(&me.display().to_string(), t!("rustyfiles'ta aç"), rf_win::default_fm::CLASSES);
                #[cfg(windows)]
                if !rf_win::package::is_packaged()
                    && let Some(guard) = rf_win::shell_switch::guard_next_to(&me)
                    && rf_win::shell_switch::heal(&guard)
                {
                    log::warn!("shell switch re-registered to {}", guard.display());
                }
            }
        }
        // Open/Save dialogs: a registration of another build is pointed at this one's copy, one whose DLL is gone is removed
        // (not from tests; Windows only: on Linux it warned "no LOCALAPPDATA" at every start, issue 5838's log)
        if registers && cfg!(windows) {
            match dialog_registration(DialogReg::Follow) {
                Ok(true) => log::warn!("file dialogs: registration updated"),
                Ok(false) => {}
                Err(e) => log::warn!("file dialogs: {e:#}"),
            }
        }
        FILE_DIALOGS.store(rf_win::dialog_reg::is_enabled(rf_win::dialog_reg::CLASSES), std::sync::atomic::Ordering::Relaxed);
        DEFAULT_FM.store(
            rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES),
            std::sync::atomic::Ordering::Relaxed,
        );
        // the switch for the jobs that need administrator rights shows whether the helper's task is there
        crate::admin_helper::refresh_state();
        // Store edition: while something here would outlive an uninstall (which runs none of our code), the launcher outside the
        // package looks at each sign-in whether the package is still there, and puts it all back when it is not
        // (rf_win::package::sync_uninstall_check, notes/design/2026-12-16-store-uninstall-safety.md)
        if registers && rf_win::package::is_packaged() {
            rf_win::package::sync_uninstall_check(store_leaves_something());
        }
    });

    // more folders on the command line (`rustyfiles.exe "C:\My Pictures" "D:\My Videos"`): each one a tab of the same window, after the
    // first (issue 125). Only plain folders that are there (one that is gone is passed over without a word), after a first argument that
    // was one too.
    let more_folders: Vec<String> = if matches!(start, Some(Location::Path(_))) && select.is_none() {
        args()
            .skip(first_taken + 1)
            .map(|a| folder_launch_arg(&a))
            .filter(|a| !a.is_empty() && !a.starts_with("--"))
            .collect()
    } else {
        Vec::new()
    };
    // (checked side by side while the window opens: a share that does not answer holds back only the tabs from it on, for 2 s)
    let more_folders = FolderChecks::start(more_folders, std::time::Duration::from_secs(2));
    // "Show in folder" from other apps (SHOpenFolderAndSelectItems: Telegram, browsers) while we
    // are the default file manager: Windows opens the folder through our verb and names the
    // file afterwards, to a window it finds in its window list (see rf_win::shell_window). The
    // folder opens at once; the file, if one comes, is selected in it.
    const SHELL_SELECT_WAIT: std::time::Duration = std::time::Duration::from_secs(4);
    let shell_select = match &start {
        Some(Location::Path(dir)) if !rf_core::hyperdrive::is_cloud(dir) && select.is_none() && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && std::env::var_os("RUSTYFILES_INSTANCE").is_none() && rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES) => {
            let (tx, rx) = std::sync::mpsc::channel();
            // (the shell finds the window only by the ID list of the name it gave: a short form stays one here, issue 6224)
            let dir = short_dir.map_or_else(|| dir.clone(), PathBuf::from);
            std::thread::spawn(move || {
                let _ = tx.send(rf_win::shell_window::wait_for_select(&dir, SHELL_SELECT_WAIT));
            });
            Some(rx)
        }
        _ => None,
    };
    let shell_selected = move |rx: std::sync::mpsc::Receiver<Option<PathBuf>>| {
        rx.recv_timeout(SHELL_SELECT_WAIT + std::time::Duration::from_secs(1)).ok().flatten().map(|f| format!("{}{}", workspace::SELECT_HERE_PREFIX, in_own_names(f.to_string_lossy().into_owned())))
    };

    // Single instance: a second launch opens its folder as a tab in the running window.
    let message = match &start {
        // (the page goes along: forwarded as DirectLook's own "open my settings", the Dock's "Dock settings" opened DirectLook's page)
        _ if open_look_settings => format!("{}{}", settings_view::OPEN_PAGE_PREFIX, settings_arg.as_deref().unwrap_or_default()),
        _ if pick.is_some() => format!("{}{}", picker::PICK_PREFIX, pick.as_deref().unwrap_or_default()),
        _ if new_window => rf_win::jumplist::NEW_WINDOW_ARG.to_string(),
        _ if no_session => workspace::NO_SESSION_ARG.to_string(),
        _ if downloads_window => downloads_view::LAUNCH_ARG.to_string(),
        _ if quick_search => quick_search::LAUNCH_ARG.to_string(),
        _ if hd_follow.is_some() => format!("{}{}", hyperdownload::FOLLOW_PREFIX, hd_follow.as_deref().unwrap_or_default()),
        _ if no_window || background_start => search_pipe::START_MSG.to_string(),
        _ if select.is_some() => format!("{}{}", workspace::SELECT_PREFIX, select.as_deref().unwrap_or_default()),
        _ if win_e => workspace::WIN_E_ARG.to_string(),
        Some(Location::Path(p)) => p.to_string_lossy().into_owned(),
        Some(Location::Home) => rf_core::history::HOME_SHELL_PARSING.to_owned(),
        Some(Location::RecycleBin) => "shell:RecycleBinFolder".to_string(),
        Some(Location::Shell { parsing, .. }) => format!("{}{parsing}", workspace::SHELL_PREFIX),
        // a search link goes on to the running window as a search link
        Some(Location::Search { root, query }) => Location::search_ms_link(root, query),
        _ => String::new(),
    };
    // RUSTYFILES_MULTI_INSTANCE=1 skips forwarding (automated tests run several copies).
    let multi = std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() || bar_preview || dock || snip_only;
    // the dock is a single instance of its own group: a second `--dock` greets the first and ends; the guard lives to the end
    let dock_instance = if dock {
        match dock::acquire() {
            Some(held) => Some(held),
            None => {
                // (this used to end the process without a word)
                shell::exits::log_exit(shell::exits::Exit::AnotherHost, "");
                if std::env::var_os(rf_win::shellhost::ready::VAR).is_some() {
                    logfile::exit(EXIT_ANOTHER_HOST);
                }
                return;
            }
        }
    } else {
        None
    };
    let (_dock_guard, mut dock_messages) = match dock_instance {
        Some((guard, rx)) => (Some(guard), Some(rx)),
        None => (None, None),
    };
    rf_win::handover::trace(&format!("main: launch, request of {} bytes, multi {multi}", message.len()));
    let mut elevated_one_shot = false;
    let _instance = if multi {
        None
    } else {
        // rustyfiles runs as administrator and this launch does not: the two cannot talk, and this one ran on as a second instance
        // with its own DirectLook, left behind on every such launch (issue 1732). For an explicit folder/file launch (e.g. Steam's
        // "Browse local files", issue 2591), open a one-shot window that leaves no background services behind; otherwise show the
        // existing notice and end.
        let leave_to_elevated = || {
            log::warn!("main: rustyfiles already runs as administrator and cannot be reached from this process; this one ends");
            if !background_start && !no_window {
                crate::i18n::set(settings::Settings::load().language);
                rf_win::single_instance::notice(
                    "rustyfiles",
                    t!("rustyfiles zaten yönetici olarak çalışıyor ve normal açılan bir rustyfiles ona ulaşamıyor. O pencereyi kullanın ya da onu kapatıp rustyfiles'ı yeniden açın."),
                );
            }
        };
        let open_one_shot = elevated_handoff_opens_one_shot(&message, background_start, no_window);
        if rf_win::single_instance::runs_elevated_elsewhere(&rf_win::single_instance::instance_name()) {
            if open_one_shot {
                log::info!("main: rustyfiles already runs as administrator; opening a one-shot window beside it for this launch");
                elevated_one_shot = true;
                None
            } else {
                leave_to_elevated();
                return;
            }
        } else {
            // (the hand-over waits for the running instance's answer, and shows the folder here when that one is leaving: see rf_win::handover)
            match rf_win::handover::acquire(&message) {
                rf_win::single_instance::Role::Forwarded => {
                    // the folder is on its way to the running window; the file to select follows
                    if let Some(msg) = shell_select.and_then(shell_selected) {
                        rf_win::handover::send_followup(&msg);
                    }
                    more_folders.each_folder(|folder| {
                        rf_win::handover::send_followup(&folder);
                    });
                    return;
                }
                // the hand-over found nobody to talk to: an elevated copy that the mutex did not give away is looked for among the
                // processes (only here, so a launch that hands over pays nothing for it; issue 1732)
                rf_win::single_instance::Role::Primary(_) if rf_win::single_instance::elevated_copy_runs() => {
                    if open_one_shot {
                        log::info!("main: rustyfiles already runs as administrator; opening a one-shot window beside it for this launch");
                        elevated_one_shot = true;
                        None
                    } else {
                        leave_to_elevated();
                        return;
                    }
                }
                rf_win::single_instance::Role::Primary(guard) => Some(guard),
            }
        }
    };
    // (the hand-over reached no one although another copy holds the mutex: this process is not the main one either)
    let one_shot = elevated_one_shot || _instance.as_ref().is_some_and(|g| !g.is_owner());
    if one_shot && (background_start || no_window) {
        // nothing to show, and the services are the other copy's: staying would leave a process with no window and no tray icon
        log::warn!("main: the running rustyfiles does not answer; this background start ends");
        return;
    }
    if one_shot {
        background::ONE_SHOT_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
        quick_search::disable_hotkey();
    }
    let promotable_primary = _instance.is_some() && !one_shot && !multi && !bar_preview && !dock && !snip_only;
    let primary_instance = _instance.is_some() && !one_shot && pick.is_none() && !quick_search && !bar_preview && !dock;
    // the pointer motion blur's helper belongs to this process while the Dock is off (see cursor_blur); before the settings load,
    // which starts it. (A test copy beside the real app counts too, so the effect can be tried there.)
    cursor_blur::MAIN_OWNER.store((primary_instance || multi) && pick.is_none() && !quick_search && !bar_preview && !dock && !snip_only, std::sync::atomic::Ordering::Relaxed);
    let (ipc_tx, ipc_rx) = futures::channel::mpsc::unbounded::<String>();
    // second launches: each comes with the acknowledgement it waits for (the other senders of ipc_tx need none)
    let (launch_tx, launch_rx) = futures::channel::mpsc::unbounded::<(String, rf_win::handover::Ack)>();
    // (this process is the first: its own extra folders open as tabs once the window is there, like second launches do)
    // (this process is the first one and was started for a browser download: it is shown once the window is there)
    if let Some(gid) = &hd_follow {
        let _ = ipc_tx.unbounded_send(format!("{}{gid}", hyperdownload::FOLLOW_PREFIX));
    }
    if !more_folders.checks.is_empty() {
        let tx = ipc_tx.clone();
        let _ = std::thread::Builder::new().name("rf-more-folders".into()).spawn(move || {
            more_folders.each_folder(|folder| {
                let _ = tx.unbounded_send(folder);
            })
        });
    }
    if downloads_window {
        let _ = ipc_tx.unbounded_send(downloads_view::LAUNCH_ARG.to_string());
    }
    if let Some(rx) = shell_select {
        let tx = ipc_tx.clone();
        std::thread::spawn(move || {
            if let Some(msg) = shell_selected(rx) {
                let _ = tx.unbounded_send(msg);
            }
        });
    }
    if !multi && !one_shot {
        // the dock's file search has a pipe of its own (an older main app never sees its requests as launch arguments)
        search_pipe::serve(ipc_tx.clone());
        rf_win::handover::serve(move |m, ack| {
            let _ = launch_tx.unbounded_send((m, ack));
        });
    }
    #[cfg(target_os = "linux")]
    if (!multi || std::env::var_os("RUSTYFILES_DBUS_FILEMANAGER1").is_some())
        && !elevated_one_shot
        && !dock
        && !bar_preview
        && !quick_search
        && !snip_only
        && pick.is_none()
    {
        // Answer browsers' "Show in folder" calls on the session bus when rustyfiles is the default file manager (#5412).
        let tx = ipc_tx.clone();
        rf_win::filemanager1::start(move |req| match req {
            rf_win::filemanager1::Request::ShowItems(paths) => {
                for p in paths {
                    let _ = tx.unbounded_send(format!("{}{}", workspace::SELECT_PREFIX, p.display()));
                }
            }
            rf_win::filemanager1::Request::ShowFolders(paths) => {
                for p in paths {
                    let _ = tx.unbounded_send(p.to_string_lossy().into_owned());
                }
            }
            rf_win::filemanager1::Request::ShowItemProperties(paths) => {
                let joined: String = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\0");
                if !joined.is_empty() {
                    let _ = tx.unbounded_send(format!("{}{joined}", workspace::PROPERTIES_PREFIX));
                }
            }
        });
    }

    // a drag of files that live inside the source (a mail's attachment, a browser's image) is dropped as files (see rf_win::vfiles)
    gpui_platform_windows::dnd_hint::set_virtual_reader(rf_win::vfiles::drag_paths);
    // (issue 590: files another program makes in %TEMP% for a drag and takes away after it are kept at the drop)
    gpui_platform_windows::dnd_hint::set_drop_keeper(rf_win::vfiles::keep_dropped);
    // (what draws the first window, the card or the CPU: asked before the window layer makes its devices)
    // the app's window keeps its active look under Windows' own menus, as under ours
    #[cfg(windows)]
    rf_win::ctxmenu::on_active_look(|on| gpui_platform_windows::KEEP_ACTIVE_LOOK.store(on, std::sync::atomic::Ordering::Relaxed));
    gpui_platform_windows::hybrid::set_mode(settings::start_renderer_mode(dock));
    // (the first window on the CPU renderer or on the card: what this machine was like the last time, see `fast_start`)
    fast_start::before_app(!dock && !bar_preview && pick.is_none() && !quick_search && !snip_only && !no_window && !open_look_settings);
    start_mark("before the app");
    run_ui(rf_ui::Interface::Workspace, move |cx| {
        ui_stall::start(cx);
        // (always on and cheap: a line in the log when the window stops answering for a second or more, issue 748)
        rf_win::ui_watch::start(if dock { "dock" } else { "file manager" });
        cx.set_global({
            let mut s = settings::Settings::load();
            // (the shell's own dock runs with the Dock's switch on: issue 1085)
            if dock {
                dock::parts::hold_on_as_shell(&mut s);
            }
            s
        });
        start_mark("settings loaded");
        // (an update may have written the shortcuts again: the chosen icon goes back on them)
        if !dock {
            app_icon::reapply(cx.global::<settings::Settings>().app_icon.clone());
        }
        rf_core::sort::set_turkish_collation(rf_win::encoding::user_locale_is_turkish());
        // (names the way Explorer orders them: pinyin on a Chinese Windows, accents beside their
        // base letter, issue 1071)
        rf_core::sort::set_char_collator(rf_win::collate::compare_chars);
        configure_text_encoding();
        settings::apply_window_theme(cx);
        #[cfg(windows)]
        glass::watch_slow_card(cx);
        settings::prewarm_icon_pack(cx);
        cx.set_global(tags::load());
        cx.set_global(stopped_drives::StoppedDrives::default());
        // (the file manager alone tidies the tags: the dock process has its own copy of them, and one writer is enough)
        if !background::DOCK_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
            tags::prune_gone(cx);
        }
        let ops = cx.new(status_center::Ops::new);
        // the Status Center flyout is its own Acrylic window, opened/closed with `open`
        cx.observe(&ops, |ops, cx| {
            status_center::sync_popup(&ops, cx);
            status_center::sync_taskbar(&ops, cx);
        })
        .detach();
        cx.set_global(status_center::OpsGlobal(ops));
        actions::rebind(cx);
        // (the layout forms of Ctrl+Shift+digit follow the keyboard layout in use)
        cx.on_keyboard_layout_change(actions::rebind).detach();
        #[cfg(windows)]
        actions::altgr_enter(cx);
        keymap_editor::init(cx);
        theme::follow_system_accent(cx);
        #[cfg(windows)]
        image_cache::follow_default_apps(cx);
        if let Some(page) = &settings_arg {
            settings_view::open_link(page, cx);
        }
        // copies and moves keep a crash-safe journal there (see rf_win::fastcopy)
        if let Some(d) = settings::app_dir() {
            rf_win::fastcopy::set_journal_dir(d.join("jobs"));
        }
        // folder sizes survive a restart (shown at once, measured again when asked for)
        if let Some(d) = settings::local_data_dir() {
            rf_win::foldersize::shared_cache().persist(d.join("foldersizes.bin"));
            // each drive's Recycle Bin size survives a restart (checked against the bin folder's time before use)
            rf_win::fastrecycle::set_cache_file(d.join("recycle-bins.tsv"));
        }
        match pick.clone() {
            // started only to answer a dialog: no main window
            Some(pipe) => {
                picker::begin(pipe, cx);
                // On Linux the picker is a stub that only logs the request (issue 5411), so this
                // process has nothing to show and ends here instead of lingering with no window.
                // A forwarded `--pick` never reaches this site, so the running instance stays.
                #[cfg(target_os = "linux")]
                cx.quit();
            }
            None if desktop_preview => {
                let args: Vec<String> = args().skip(1).collect();
                shell::desktop::open_preview(shell::desktop::args::parse(&args, std::env::var(shell::desktop::args::ENV_DIR).ok().as_deref()), cx)
            }
            // (when no window could be made the process would stay with nothing on the screen and no tray icon: it ends here)
            None if switcher_preview => {
                if !shell::switcher::open_preview(cx) {
                    cx.quit();
                }
            }
            None if bar_preview => taskbar_preview::open(cx),
            // the dock: three islands, no main window
            None if dock => dock::run(dock_messages.take(), cx),
            // the screen snip alone: it ends by itself when it is over
            None if snip_only => snip::run_standalone(cx),
            // started for the quick search only: no main window (it quits when that closes,
            // unless running in the background)
            None if quick_search => quick_search::toggle(cx),
            // started by the dock for its file search: no window, no tray icon; it ends by itself when nobody searches for a while
            None if no_window => search_pipe::watch_idle(cx),
            // the start at sign-in: everything but the window
            None if background_start => {
                start_mark("started in the background");
                fast_start::remember(cx);
            }
            None => {
                // counted once the window is open (below), not before it: the flag keeps its opening from counting it too
                installer::start_will_be_counted();
                donate::refresh();
                start_mark("opening the window");
                let start = if win_e {
                    workspace::win_e_folder(workspace::WIN_E_ARG, cx.global::<settings::Settings>()).or(start)
                } else if explicit_this_pc {
                    start
                } else {
                    start.filter(|l| !(*l == Location::Home && workspace::startup_folder(cx.global::<settings::Settings>()).is_some()))
                };
                // (the window is made from a task, as the window layer wants: made inside this start-up callback its first frame stayed
                // on the screen while the app went on, the sidebar and the list never drawn, until something else made the window paint)
                let first = if open_look_settings { Some(Location::Settings) } else { start };
                cx.spawn(async move |cx| {
                    if first.is_none() && !no_session {
                        workspace::know_startup_folder(cx).await;
                    }
                    let _ = cx.update(|cx| {
                        if no_session {
                            restart_windows::forget_session();
                            // A window saved before an update can contain the same crashing tab (issue 8143).
                            let _ = open_main_window_handle(workspace::WindowStart::WithoutSession, None, None, cx);
                        } else if restart_windows::reopen_all(cx) == 0 || first.is_some() {
                            // After a restart, open an explicitly requested folder alongside the restored windows (issue 5132).
                            open_main_window(first, None, None, cx);
                        }
                        start_mark("window opened");
                        installer::count_start(cx);
                        // a new install: one question in this window, nothing taken over without it
                        installer::ask_first_start(cx);
                fast_start::remember(cx);
                    });
                })
                .detach();
                // a copy or move cut off last time: ask to carry it on
                status_center::offer_resume(cx);
            }
        }
        if snip_only {
            // nothing else of the app runs in this process; the snip quits it when it is over
            cx.set_quit_mode(QuitMode::Explicit);
            return;
        }
        if dock {
            // a side process: no updates, no DirectLook, no tray, no drive-eject handler, and no "last window closed" saving of
            // the settings (it only ever reads them); it ends when the dock module quits it
            cx.set_quit_mode(QuitMode::Explicit);
            return;
        }
        // (every process with a file window looks, not only the first one: its menus have the row as well)
        cx.background_spawn(async { ctx_menu::find_rustytree() }).detach();
        // (asked before a menu needs it: the first convert menu after a start had no HEVC and AV1, because opening it was what asked.
        // A few seconds later, so that it takes nothing from the start itself (issue 7987).)
        let later = cx.background_executor().timer(std::time::Duration::from_secs(3));
        cx.background_spawn(async move {
            later.await;
            rf_win::convert_video::encoders_cached();
        })
        .detach();
        background::allow_main_services_promotion(promotable_primary);
        // Leave picker startup alone until a main window opens or the last picker closes (#1955).
        if background::should_activate_main_services_at_start(pick.is_some(), quick_search) {
            activate_main_services(cx);
        }
        // Test copies (`multi == true`) explicitly asking for the state pipe still get it when not a picker / quick search.
        if !promotable_primary && pick.is_none() && !quick_search && std::env::var_os("RUSTYFILES_STATE_API").is_some() {
            let on = cx.global::<settings::Settings>().state_api;
            state_api::apply(on, cx);
        }
        // updates from GitHub Releases (installed copies only)
        installer::set_update_channel(cx.global::<settings::Settings>().beta_updates);
        installer::spawn_checks(cx, |cx| cx.refresh_windows());
        // add-on updates: looked for in the background, offered in the status bar (or installed, when the user wants that)
        if !bar_preview {
            addons_page::start_checks(cx);
        }
        // The add-ons move out of rustyfiles' own folder, where an update ended them (see `addons::root`); HyperDownload's browser
        // registration then names its new place. Otherwise that registration is written again only when an older rustyfiles
        // wrote it without an extension id this one knows.
        if std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && !bar_preview {
            let _ = std::thread::Builder::new().name("hd-host".into()).spawn(|| {
                if addons::move_out_of_the_app_folder().iter().any(|id| id == hyperdownload::ID) {
                    hyperdownload::register_host();
                } else {
                    hyperdownload::refresh_host_if_stale();
                }
                // (each add-on's `current` folder; installs from before had none)
                addons::sync_current();
                // (the windowed add-ons in Start, where a search finds them; installs from before had none)
                addons::sync_start_entries();
            });
        }
        // DirectLook ayrı süreç: önceden başlatılır ki ilk Boşluk beklemesin (testlerde değil)
        if cx.global::<settings::Settings>().directlook_enabled && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && !bar_preview && !one_shot {
            look::ipc::send(look::ipc::Msg::Wake, true);
        }
        // "Safely remove" / eject: let go of a drive when Windows asks (see rf_win::removal)
        {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<(char, std::sync::mpsc::Sender<()>)>();
            // a drive that stayed after all gets its panes back (issue 5738)
            let (stayed_tx, mut stayed_rx) = futures::channel::mpsc::unbounded::<char>();
            rf_win::removal::on_stayed(move |letter| {
                let _ = stayed_tx.unbounded_send(letter);
            });
            rf_win::removal::start(move |letter, ack| {
                let _ = tx.unbounded_send((letter, ack));
            });
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some(letter) = stayed_rx.next().await {
                    cx.update(|cx| workspace::restore_drive(letter, cx));
                }
            })
            .detach();
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some((letter, ack)) = rx.next().await {
                    cx.update(|cx| workspace::release_drive(letter, cx));
                    let _ = ack.send(());
                }
            })
            .detach();
        }
        // Second launches arrive here and go to whichever window is still open.
        let mut ipc_rx = ipc_rx;
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(msg) = ipc_rx.next().await {
                cx.update(|cx| workspace::route_ipc(msg, cx));
            }
        })
        .detach();
        // The launches of second processes, which wait for this answer: told once the tab or window is there. A quit that was held
        // back for the sake of a request (see save_and_quit) is looked at again when the last one is acted on, and goes ahead if the
        // request left nothing open.
        let mut launch_rx = launch_rx;
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some((msg, ack)) = launch_rx.next().await {
                rf_win::handover::trace("first: acting on a request");
                #[cfg(target_os = "linux")]
                if rf_win::handover::program_replaced() && cx.update(|cx| idle_in_background(cx)) {
                    rf_win::handover::trace("first: the program was replaced by another version, leaving the request to it");
                    ack.until_the_end();
                    cx.update(save_and_quit);
                    // (not `break`: that drops the launches still in the queue, and a dropped one is told "ok")
                    continue;
                }
                cx.update(|cx| {
                    workspace::route_ipc_with_ack(msg, cx, move |shown, cx| {
                        // (no window could be made: the second launch is told, and shows the folder itself)
                        let quit_held_back = if shown { ack.done() } else { ack.refuse() };
                        if quit_held_back {
                            last_window::settle(cx, switcher_preview);
                        }
                    });
                });
            }
        })
        .detach();
        // The last window closing ends the app (GPUI does not on its own: the process would
        // linger invisibly and swallow every later launch through the single-instance pipe).
        // With "run in the background" on, the app stays in the notification area instead.
        if !one_shot {
            background::init(cx);
            #[cfg(windows)]
            hyperdrive::mount::guard_sign_out(cx);
        }
        last_window::start_gpu_log();
        quick_search::init(cx);
        usb_hotkey::init(cx);
        #[cfg(windows)]
        dialog_jump::init(cx);
        // GPUI would quit by itself when the last window closes (QuitMode::Default on Windows):
        // that cut running copies in half and makes background mode impossible. We decide.
        cx.set_quit_mode(QuitMode::Explicit);
        #[cfg(windows)]
        cx.on_app_quit(|cx| cx.background_spawn(async { hyperdrive::shutdown() })).detach();
        // Windows shutting down or signing out ends the program here, without `background::quit_all`: only the tabs saved while running
        // were left, one window's (issue 8382). After a quit of ours the windows are gone and what it wrote down stays.
        cx.on_app_quit(|cx| {
            if workspace::has_browser_window(cx) {
                workspace::save_all_sessions(cx);
            }
            async {}
        })
        .detach();
        cx.on_window_closed(move |cx, id| {
            workspace::save_closed_placement(id, cx);
            last_window::settle(cx, switcher_preview);
        })
        .detach();
        cx.activate(true);
    });
    rf_win::handover::trace("main: event loop ended");
    rf_win::tray::leave();
    rf_win::clipboard::flush_on_exit();
    // (the host's process says why it ended when no earlier line did)
    shell::exits::after_run();
    if dock::restart_requested() {
        restart_host_after_run();
    }
}

/// The host's exit code that asks the guard to start it again without counting a crash (`rf_shellguard::machine::EXIT_RESTART`).
const EXIT_RESTART: i32 = 77;
/// The host's exit code when another host of the same group already runs (`rf_shellguard::machine::EXIT_ANOTHER_HOST`).
const EXIT_ANOTHER_HOST: i32 = 79;

/// A host that ended for a `restart` message starts again. Started by the guard (the Windows shell): exit code [`EXIT_RESTART`], and
/// the guard starts the installed host again. WHY NOT a new process of our own there: the guard starts one too, and two hosts of one
/// group meet, the second leaves at once, and the guard counts that as a crash (2026-12-11, the shell went back to Explorer). Beside
/// Explorer nobody else starts it: a new `--shell` that waits for this process to end.
fn restart_host_after_run() {
    if std::env::var_os(rf_win::shellhost::ready::VAR).is_some() {
        log::warn!("shell host: ending with code {EXIT_RESTART} so that the guard starts it again");
        logfile::exit(EXIT_RESTART);
    }
    let Ok(me) = std::env::current_exe() else { return };
    let pid = std::process::id().to_string();
    match std::process::Command::new(&me).arg("--shell").env(AFTER_EXIT_ENV, &pid).current_dir(std::env::temp_dir()).spawn() {
        Ok(_) => log::warn!("shell host: a new host was started to follow this one"),
        Err(e) => log::warn!("shell host: the new host did not start: {e}"),
    }
}

/// `--shell-restart [--log=<filter>|--log=off]`: writes or removes log-filter.txt, then tells the running host to restart. 0 when a
/// host took the message, 1 when none answered, 2 when the filter could not be written.
fn shell_restart_cli(rest: Vec<String>) -> i32 {
    for a in &rest {
        if let Some(filter) = a.strip_prefix("--log=") {
            if let Err(e) = logfile::set_filter_override(filter) {
                eprintln!("log-filter.txt: {e}");
                return 2;
            }
        }
    }
    if rf_win::single_instance::send_to(dock::control::APP, "restart") { 0 } else { 1 }
}
