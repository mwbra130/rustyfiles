//! DirectLook programının girişi: ayrı süreç, kendi tek örnek borusu, kendi bildirim alanı simgesi.
//! rustyfiles'tan iletiler (`ipc::Msg`) ve isteğe bağlı sistem geneli klavye kancasıyla çalışır.
//! rustyfiles'ın `settings.toml`'undan yalnız dil ve temayı okur, hiç yazmaz.

use crate::settings::SettingsExt as _;
#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use gpui::*;

use super::config::LookSettings;
use super::ipc::{Msg, ToApp, app_name};
use super::{LookManager, ShowOpts, ToggleAction};

/// Açılış argümanları: `--msg <ileti>` (rustyfiles), `--look <yol> [top,pin]` (komut satırı),
/// `--background` (Windows'la başlama, ön ısıtma).
pub fn parse_args(args: &[&str]) -> Msg {
    match args.first().copied() {
        Some("--msg") => args.get(1).and_then(|m| Msg::decode(m)).unwrap_or(Msg::Wake),
        Some("--look") => match super::system::parse_look_args(args) {
            Some((p, o)) => Msg::Show(p, o),
            None => Msg::Wake,
        },
        // yalnız bir yol: göster
        Some(p) if !p.starts_with("--") => Msg::Show(p.into(), ShowOpts::default()),
        _ => Msg::Wake,
    }
}

fn tray_labels() -> rf_win::tray::Labels {
    rf_win::tray::Labels {
        tooltip: "DirectLook".into(),
        open: crate::t!("DirectLook ayarları").into(),
        new_window: String::new(),
        settings: String::new(),
        quit: crate::t!("Çıkış").into(),
    }
}

/// An arrow key: tells rustyfiles to move its selection by one (see `ToApp::Step`). Nothing happens when rustyfiles is not running
/// or the preview was not opened from it: it then has no list to step through.
pub(crate) fn step(forward: bool) {
    std::thread::spawn(move || {
        let _ = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &ToApp::Step(forward).encode());
    });
}

/// The preview was pressed with the pointer: a Space held meanwhile no longer closes it when it is let go (issue 404). The Space may
/// be watched by the system-wide hook here or, for a preview opened from rustyfiles, by the list, which has the keyboard: both hear.
pub(crate) fn pointer_used() {
    rf_win::look::hook::pointer_in_preview();
    std::thread::spawn(|| {
        let _ = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &ToApp::Used.encode());
    });
}

/// Delete (Shift+Delete: `permanently`) on the shown file: rustyfiles deletes it from the list the preview was opened from, asking
/// its own question, and answers with `Msg::AfterDelete`. Nothing is deleted here: the list holds the file and knows the user's
/// way of deleting (the Recycle Bin, Total Commander's question). The window that asks may come in front of this one, so this
/// process lets it take the foreground.
pub(crate) fn delete(path: std::path::PathBuf, permanently: bool) {
    rf_win::look::win::allow_any_foreground();
    std::thread::spawn(move || {
        let _ = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &ToApp::Delete(path, permanently).encode());
    });
}

/// Tells rustyfiles which keys the preview on the screen knows (`ToApp::Keys`), when they are others than it was told last. Through one
/// thread, so that the last word is the one that stays.
pub(crate) fn tell_keys(keys: Vec<&'static str>) {
    static TOLD: std::sync::Mutex<Option<Vec<&'static str>>> = std::sync::Mutex::new(None);
    static SENDER: std::sync::OnceLock<std::sync::mpsc::Sender<ToApp>> = std::sync::OnceLock::new();
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if told.as_ref() == Some(&keys) {
        return;
    }
    let sender = SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ToApp>();
        std::thread::spawn(move || {
            for m in rx {
                let _ = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &m.encode());
            }
        });
        tx
    });
    let _ = sender.send(ToApp::Keys(keys.iter().map(|k| k.to_string()).collect()));
    *told = Some(keys);
}

/// Ayarlar sayfasını rustyfiles'ta açar (çalışmıyorsa başlatır).
fn open_settings() {
    std::thread::spawn(|| {
        if rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &ToApp::OpenSettings.encode()) {
            return;
        }
        if let Ok(me) = std::env::current_exe() {
            let _ = std::process::Command::new(me.with_file_name("rustyfiles.exe")).arg("--settings=preview/directlook").spawn();
        }
    });
}

/// DirectLook's own icon: when its setting is on and rustyfiles has none (rustyfiles running in
/// the background has one, with the settings in its menu): one icon, not two. `app_has_icon`: rustyfiles' icon is there now (its
/// sign, `background::tray_sign`); the setting alone left no icon at all once rustyfiles had quit with background mode on.
fn tray_wanted(own_setting: bool, app_has_icon: bool) -> bool {
    own_setting && !app_has_icon
}

/// The word that the icon is to be looked at again reaches the app through this (the wait below runs on a thread of its own).
static AGAIN: std::sync::OnceLock<futures::channel::mpsc::UnboundedSender<Msg>> = std::sync::OnceLock::new();

#[derive(Default)]
struct PngSaves {
    pending: usize,
    quit_requested: bool,
}

impl Global for PngSaves {}

impl PngSaves {
    fn request_quit(&mut self) -> bool {
        self.quit_requested = self.pending != 0;
        !self.quit_requested
    }

    fn finish(&mut self) -> bool {
        self.pending -= 1;
        self.pending == 0 && std::mem::take(&mut self.quit_requested)
    }
}

pub(super) fn png_save_started(cx: &mut App) {
    cx.default_global::<PngSaves>().pending += 1;
}

pub(super) fn png_save_finished(cx: &mut App) {
    if cx.default_global::<PngSaves>().finish() {
        quit(cx);
    }
}

fn quit(cx: &mut App) {
    rf_win::tray::hide();
    super::config::save_volume_now();
    // (a page may still be up, or just closed: a process that ends without letting the handler go leaves `prevhost.exe` behind until
    // Windows notices, minutes later; bounded, quitting must not hang on it)
    #[cfg(windows)]
    rf_win::preview_host::let_go(std::time::Duration::from_millis(500));
    cx.quit();
}

fn sync_tray(cx: &App) {
    let sign = crate::background::tray_sign();
    let app_has_icon = rf_win::single_instance::is_announced(&sign);
    if tray_wanted(cx.global::<LookSettings>().look_tray_icon, app_has_icon) {
        rf_win::tray::show(tray_labels());
    } else {
        rf_win::tray::hide();
    }
    if app_has_icon {
        // one thread sleeps until rustyfiles' icon is gone (it quit, crashed, or background mode was turned off), then ours is
        // looked at again; no polling
        static WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !WAITING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            std::thread::spawn(move || {
                rf_win::single_instance::wait_until_gone(&sign);
                // (never a tight loop, whatever the other side does)
                std::thread::sleep(std::time::Duration::from_millis(300));
                WAITING.store(false, std::sync::atomic::Ordering::Release);
                if let Some(tx) = AGAIN.get() {
                    let _ = tx.unbounded_send(Msg::TrayAgain);
                }
            });
        }
    }
}

fn handle(msg: Msg, cx: &mut App) {
    match msg {
        Msg::Show(p, o) => LookManager::show(p, o, cx),
        Msg::Toggle(p) => match LookManager::toggle_action_for(cx) {
            ToggleAction::Close => LookManager::close(cx),
            ToggleAction::Open | ToggleAction::Raise => {
                super::system::app_source(cx);
                super::system::show_filtered(p, ShowOpts::default(), cx);
            }
        },
        Msg::Follow(p) => {
            if LookManager::is_visible(cx) {
                super::system::follow(p, cx);
            }
        }
        Msg::Compare(a, b) => {
            // (the type filter is not asked: two files were chosen to be compared, whatever they are)
            LookManager::toggle_compare(a, b, cx);
        }
        Msg::Close => LookManager::close(cx),
        Msg::AfterDelete(Some(p)) if super::system::allowed(&p, cx) => LookManager::show_after_delete(p, cx),
        Msg::AfterDelete(_) => LookManager::close(cx),
        Msg::Key(key) => LookManager::key(&key, cx),
        Msg::Reload => {
            cx.set_global(LookSettings::load());
            look_for_f3d(cx);
            // rustyfiles' settings too: language, theme, and whether it has a tray icon
            let settings = crate::settings::Settings::load();
            let changed = crate::settings::window_theme_changed(cx.global::<crate::settings::Settings>(), &settings);
            cx.set_global(settings);
            if changed {
                crate::settings::apply_window_theme(cx);
                cx.refresh_windows();
            }
            sync_tray(cx);
        }
        Msg::Quit => {
            // A standalone rustyfiles picker can send Quit as it hands back the save path.
            if cx.default_global::<PngSaves>().request_quit() {
                quit(cx);
            } else {
                log::debug!("look: waiting for pending PNG saves before quitting");
            }
        }
        Msg::Wake => {}
        Msg::TrayAgain => sync_tray(cx),
        // (with a preview on screen it stays: closing that preview finds rustyfiles gone and leaves then, issue 440)
        Msg::ParentGone => {
            if !cx.global::<LookSettings>().stays_alone() && !LookManager::is_visible(cx) {
                log::info!("look: the rustyfiles that started DirectLook has ended, and nothing else needs it: leaving");
                handle(Msg::Quit, cx);
            }
        }
    }
}

/// The rustyfiles that started DirectLook (`--parent <pid>`, see `ipc::send`) is waited for on a thread of its own; when it ends,
/// DirectLook leaves too unless it serves the whole system or shows a preview. Issue 440 made it leave when a preview closed with
/// rustyfiles gone, but one that had shown nothing stayed for good after rustyfiles crashed or was ended (seven stayed behind seven
/// ended test copies, 2026-12-13).
fn watch_parent(args: &[String], tx: futures::channel::mpsc::UnboundedSender<Msg>) {
    let Some(pid) = parent_of(args) else { return };
    let _ = std::thread::Builder::new().name("look-parent".into()).spawn(move || {
        rf_win::single_instance::wait_for_process(pid);
        let _ = tx.unbounded_send(Msg::ParentGone);
    });
}

/// The pid after `--parent`.
fn parent_of(args: &[String]) -> Option<u32> {
    let at = args.iter().position(|a| a == super::ipc::PARENT_ARG)?;
    args.get(at + 1)?.parse().ok()
}

/// The first argument of rustyfiles.exe that runs DirectLook in it (rf-launcher's directlook.exe passes it on).
pub const DISPATCH_ARG: &str = "--directlook";

/// DirectLook: `rustyfiles.exe --directlook ...` (see [`DISPATCH_ARG`]).
pub fn main() {
    // (not in the installation folder: see `rf_win::ownfolder`)
    rf_win::ownfolder::leave();
    crate::install_panic_log();
    rf_win::fp_guard::install();
    rf_win::shell::suppress_critical_error_dialogs();
    rf_win::thumbs::keep_gdiplus_alive();
    // Into rustyfiles.log too, as the app's own lines (the file takes lines from several processes). WHY (issue 660): DirectLook has no
    // console, so its warnings went to a stderr nobody reads; "no audio-related lines in the log" while its sound failed to open.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .target(env_logger::Target::Pipe(crate::logfile::Later::new()))
        .format_timestamp_millis()
        .init();
    crate::background::DIRECTLOOK_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);

    // (the tray icon is DirectLook's own: resource 2 of rustyfiles.exe, see rustyfiles.rc)
    rf_win::tray::set_icon_resource(2);
    let raw: Vec<String> = crate::args().skip(1).skip_while(|a| a == DISPATCH_ARG).collect();
    let first = parse_args(&raw.iter().map(String::as_str).collect::<Vec<_>>());
    let _instance = match rf_win::single_instance::acquire_app(&app_name(), &first.encode()) {
        rf_win::single_instance::Role::Forwarded => return,
        rf_win::single_instance::Role::Primary(g) => g,
    };
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Msg>();
    let _ = AGAIN.set(tx.clone());
    watch_parent(&raw, tx.clone());
    {
        let tx = tx.clone();
        rf_win::single_instance::serve_app(&app_name(), move |m| {
            if let Some(msg) = Msg::decode(&m) {
                let _ = tx.unbounded_send(msg);
            }
        });
    }
    let (tray_tx, mut tray_rx) = futures::channel::mpsc::unbounded::<rf_win::tray::TrayEvent>();
    rf_win::tray::set_handler(move |e| {
        let _ = tray_tx.unbounded_send(e);
    });

    // (DirectLook opens on the card: the fast start is for the file manager's own window only, see `fast_start::before_app`)
    crate::fast_start::before_app(false);
    gpui_platform_windows::hybrid::set_mode(crate::settings::start_renderer_mode(false));
    crate::run_ui(rf_ui::Interface::Viewer, move |cx| {
        // rustyfiles'ın ayarları: yalnız dil, tema, tarih biçimi için okunur, asla yazılmaz
        cx.set_global(crate::settings::Settings::load());
        crate::configure_text_encoding();
        crate::settings::apply_window_theme(cx);
        crate::theme::follow_system_accent(cx);
        #[cfg(windows)]
        crate::image_cache::follow_default_apps(cx);
        cx.set_global(LookSettings::load());
        look_for_f3d(cx);
        sync_tray(cx);
        // önizleme penceresi kapanınca DirectLook çalışmayı sürdürür (arka planda bekler)
        cx.set_quit_mode(QuitMode::Explicit);
        // A drive that is about to be ejected: a preview of a file on it closes (issue 4225: Windows' event log named directlook.exe
        // beside rustyfiles.exe as holding the disk; the file shown, its folder's watch and the working directory are handles on it).
        // The working directory is left by `rf_win::removal` itself.
        {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<(char, std::sync::mpsc::Sender<()>)>();
            rf_win::removal::start(move |letter, ack| {
                let _ = tx.unbounded_send((letter, ack));
            });
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some((letter, ack)) = rx.next().await {
                    cx.update(|cx| LookManager::release_drive(letter, cx));
                    let _ = ack.send(());
                }
            })
            .detach();
        }
        cx.on_window_closed(|cx, _| {
            if !LookManager::is_visible(cx) {
                let stays = cx.global::<LookSettings>().stays_alone();
                std::thread::spawn(move || {
                    let told = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &ToApp::LookClosed.encode());
                    // rustyfiles is gone and nothing else needs DirectLook (issue 440): it leaves too
                    if !told && !stays && let Some(tx) = AGAIN.get() {
                        // (Enter opens the file on the shell thread and closes this window at once: leaving before that is done kept
                        // the file out of the recent items)
                        let _ = rf_win::sta::call(std::time::Duration::from_secs(5), || ());
                        let _ = tx.unbounded_send(Msg::Quit);
                    }
                });
                // with no preview open for a while, the memory the last one used goes back to Windows (issue 440: ~200 MB idle)
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(20)).await;
                    if !cx.update(LookManager::is_visible) {
                        rf_win::memory::trim_working_set();
                    }
                })
                .detach();
            }
        })
        .detach();
        super::system::sync(cx);
        cx.observe_global::<LookSettings>(|cx| {
            super::system::sync(cx);
            sync_tray(cx);
        })
        .detach();
        handle(first.clone(), cx);
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(m) = rx.next().await {
                cx.update(|cx| handle(m, cx));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(e) = tray_rx.next().await {
                match e {
                    rf_win::tray::TrayEvent::Quit => cx.update(|cx| handle(Msg::Quit, cx)),
                    _ => open_settings(),
                }
            }
        })
        .detach();
        drop(tx);
    });
}

/// F3D is looked for ahead of the first model, off the UI thread.
fn look_for_f3d(cx: &App) {
    #[cfg(windows)]
    if cx.global::<LookSettings>().look_f3d {
        cx.background_executor().spawn(async { crate::f3d::look_for() }).detach();
    }
    #[cfg(not(windows))]
    let _ = cx;
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{PngSaves, parent_of, parse_args};
    use crate::look::ShowOpts;
    use crate::look::ipc::Msg;

    /// The rustyfiles that started DirectLook is named after `--parent`, behind the message or `--background`; a start from Windows
    /// or the command line has none, and the first argument still decides the message.
    #[test]
    fn the_parent_is_read_after_its_flag() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parent_of(&args(&["--background", "--parent", "4242"])), Some(4242));
        assert_eq!(parent_of(&args(&["--msg", "x", "--parent", "7"])), Some(7));
        assert_eq!(parent_of(&args(&["--background"])), None);
        assert_eq!(parent_of(&args(&["--parent"])), None);
        assert_eq!(parse_args(&["--background", "--parent", "4242"]), Msg::Wake);
    }

    #[test]
    fn a_picker_quit_waits_for_every_pending_png_save() {
        let mut saves = PngSaves { pending: 2, ..PngSaves::default() };
        assert!(!saves.request_quit());
        assert!(!saves.finish());
        assert!(saves.finish());
        assert!(saves.request_quit());
    }

    #[test]
    fn one_icon_in_the_notification_area_and_never_none() {
        use super::tray_wanted;
        assert!(tray_wanted(true, false), "rustyfiles has no icon (it quit, or background mode is off): ours is there");
        assert!(!tray_wanted(true, true), "rustyfiles' icon is there: not two");
        assert!(!tray_wanted(false, false) && !tray_wanted(false, true), "turned off in DirectLook's settings");
    }

    #[test]
    fn launch_arguments() {
        assert_eq!(parse_args(&["--background"]), Msg::Wake);
        assert_eq!(parse_args(&[]), Msg::Wake);
        let m = Msg::Toggle(PathBuf::from(r"C:\a.jpg"));
        assert_eq!(parse_args(&["--msg", &m.encode()]), m);
        assert_eq!(parse_args(&["--look", r"C:\x.mp4", "top"]), Msg::Show(PathBuf::from(r"C:\x.mp4"), ShowOpts { topmost: true, pin: false }));
        assert_eq!(parse_args(&[r"C:\y.png"]), Msg::Show(PathBuf::from(r"C:\y.png"), ShowOpts::default()));
    }
}
