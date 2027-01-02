//! The file-list context menu (Files style): quick action buttons, our own commands, and the
//! shell's items loaded in the background into "Open with", "New" and "Show more options".
//! Shift+right-click still opens the classic Explorer menu.

use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::oneshot;
use rf_ui::IconName as L;
use gpui::*;
use rf_core::{Location, SortDir, SortKey};
use rf_win::ctxmenu::{MenuOutcome, ShellItem, ShellTarget};
use rf_win::fileops::Transfer;
#[cfg(windows)]
use windows::Win32::Foundation::POINT;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::fluent_menu::{self, Item, Menu, MenuIcon, Pending, Quick, Sub};
use crate::folder_view::{FolderEvent, FolderView, GroupBy, ViewMode};
use crate::t;

/// Shell verbs we show as our own commands (or that make no sense here), hidden from
/// "Show more options" — the same idea as Files' filter list.
const HIDDEN_VERBS: &[&str] = &[
    "open",
    // (our own entry for Explorer's menu, `rf_win::default_fm::MENU_VERB`)
    "rustyfiles.open",
    "opennewwindow",
    "opennewtab",
    "opennewprocess",
    "explore",
    "cut",
    "copy",
    "paste",
    "pastelink",
    "delete",
    "rename",
    "properties",
    "link",
    "copyaspath",
    "pintohome",
    "pintohomefile",
    // Windows' "Pin to Start" and "Unpin from Start": its handler pins only when Explorer asks (measured on Windows 11 26300: the verb
    // run from a process that is not Explorer returns without pinning anything, and the Start list is left as it was), so here the
    // entry would do nothing (a Discord report, "Can't pin files to start menu")
    "pintostartscreen",
    "unpinfromstartscreen",
    "windows.modernshare",
    "windows.share",
    "openas",
    "newfolder",
    // Windows Terminal's "Open in Terminal" (we have our own)
    "{9f156763-7844-4dc4-b2b1-901f640f5155}",
];

type Me = WeakEntity<FolderView>;

#[cfg(windows)]
static BRIDGE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Bridge registers its versioned install folder in App Paths. Look it up once off the UI thread
/// so opening the menu never waits for the registry or for the executable on disk.
#[cfg(windows)]
pub(crate) fn find_bridge() {
    use rf_win::dock::pins::{Disk, RealDisk};
    if let Some(exe) = RealDisk.registered("Adobe Bridge.exe")
        && exe.is_absolute() && exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Adobe Bridge.exe")) && exe.is_file()
    {
        let _ = BRIDGE.set(exe);
    }
}

/// The add-on RustyTree's id in `addons.json`, and the name of the key it writes for "Scan with RustyTree" in Windows' menu, which
/// is that entry's verb (told by it: the entry's text is in RustyTree's language).
const RUSTYTREE: &str = "rustytree";

static HAS_RUSTYTREE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Looks whether RustyTree is installed: at the start and after an add-on came or went, so that a menu does not ask the disk for it
/// while it opens. Reads a file: call it off the interface thread.
pub(crate) fn find_rustytree() {
    HAS_RUSTYTREE.store(crate::addons::installed(RUSTYTREE).is_some(), std::sync::atomic::Ordering::Relaxed);
}

/// Whether the menu of the folder or drive `dir` has our "Scan with RustyTree" row. (The caller knows about archives.)
pub(crate) fn scans_with_rustytree(dir: &std::path::Path, cx: &App) -> bool {
    rustytree_row_wanted(cx.global::<crate::settings::Settings>().menu.rustytree, HAS_RUSTYTREE.load(std::sync::atomic::Ordering::Relaxed), dir)
}

/// Not for a folder on an FTP site or a server's list of shares: neither is a folder RustyTree could read.
fn rustytree_row_wanted(on: bool, installed: bool, dir: &std::path::Path) -> bool {
    on && installed && !rf_win::ftp::is_remote(dir) && rf_win::network::server_root(dir).is_none()
}

/// "Scan with RustyTree": the add-on, started on `dir`.
pub(crate) fn rustytree_row(dir: &std::path::Path) -> Item {
    let dir = dir.to_path_buf();
    Item::action(t!("RustyTree ile tara"), icon(L::LayoutPanelLeft), move |_, cx| {
        let dir = dir.clone();
        cx.spawn(async move |cx| {
            // (asked now, not kept from before: an update of the add-on moves its program)
            let Some(exe) = cx.background_spawn(async { crate::addons::program(RUSTYTREE) }).await else {
                log::warn!("rustytree: no program to start");
                return;
            };
            // the folder is an argument of its own, so a space in it or the backslash of `D:\` needs no care
            let _ = cx.update(|cx| crate::addons_page::start_program_with(exe, vec![dir], cx));
        })
        .detach();
    })
}

/// Whether `it` is the entry RustyTree itself puts in Windows' menu: left out of "Show more options" where our own row stands.
fn is_rustytree_entry(it: &ShellItem) -> bool {
    it.verb.eq_ignore_ascii_case(RUSTYTREE)
}

#[cfg(windows)]
fn bridge_file(items: &[PathBuf], single_dir: bool, in_archive: bool) -> Option<&PathBuf> {
    let [file] = items else { return None };
    (!single_dir && !in_archive && file.is_absolute() && !rf_win::ftp::is_remote(file)).then_some(file)
}

// A search can have a root and a library a save folder. Neither is the folder on screen.
// Use cached drive information and names only, even for a possible split archive.
#[cfg(windows)]
fn bridge_folder(location: &Location, local: impl FnOnce(char) -> bool) -> Option<&PathBuf> {
    use std::path::{Component, Prefix};
    let Location::Path(dir) = location else { return None };
    let Some(Component::Prefix(prefix)) = dir.components().next() else { return None };
    let Prefix::Disk(letter) = prefix.kind() else { return None };
    (dir.is_absolute() && local(letter as char) && !dir.ancestors().any(crate::archive_view::may_be_archive_name)).then_some(dir)
}

#[cfg(windows)]
fn bridge_row(me: &Me, exe: &'static PathBuf, path: PathBuf) -> Item {
    Item::action(t!("Adobe Bridge'de aç"), icon(L::Images), act(me, move |_, _, cx| {
        let path = path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { std::process::Command::new(exe).arg(path).spawn() }).await;
            if let Err(e) = result {
                let _ = this.update(cx, |v, cx| v.show_error(format!("Adobe Bridge: {e}"), cx));
            }
        })
        .detach();
    }))
}

/// "Pin to Start" for one shortcut, while the dock's own Start is in use (issue 4730). The dock does the pinning.
#[cfg(windows)]
fn pin_to_start_row(me: &Me, items: &[PathBuf], single_dir: bool, in_archive: bool, cx: &App) -> Option<Item> {
    let s = cx.global::<crate::settings::Settings>();
    let [link] = items else { return None };
    if !(crate::dock::parts::dock_runs(s) && s.dock_own_start && rf_win::dock::startpins::takes(link, single_dir)) || in_archive || rf_win::ftp::is_remote(link) {
        return None;
    }
    let link = link.clone();
    Some(Item::action(t!("Başlat'a sabitle"), icon(L::Pin), act(me, move |_, w, cx| {
        let link = link.clone();
        cx.spawn_in(w, async move |this, cx| {
            // (a notice: `show_error` puts its text in place of the folder's list)
            if !cx.background_spawn(async move { crate::dock::control::send_pin_path(&link) }).await {
                let _ = this.update_in(cx, |_, w, cx| crate::prompt::notice(t!("Başlat'a sabitle"), t!("Başlat'a sabitlenemedi.").into(), w, cx));
            }
        })
        .detach();
    })))
}

/// A menu action that runs on the folder view.
fn act(me: &Me, f: impl Fn(&mut FolderView, &mut Window, &mut Context<FolderView>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let me = me.clone();
    move |w, cx| {
        let _ = me.update(cx, |v, cx| f(v, w, cx));
    }
}

fn icon(l: L) -> MenuIcon {
    MenuIcon::Lucide(l)
}

/// The lazy keys of the submenus the shell's worker leaves for later (`ShellItem::deferred` is the index).
const DEFERRED_KEYS: [&str; rf_win::ctxmenu::MAX_DEFERRED] = ["shell-later-0", "shell-later-1", "shell-later-2", "shell-later-3"];

/// How long the pointer rests on an item before its menu is prepared (Settings › "Prepare the menu ahead").
const PREPARE_AFTER: std::time::Duration = std::time::Duration::from_millis(350);
/// How long a prepared menu is used for a right click; older, it is built again.
const PREPARED_FOR: std::time::Duration = std::time::Duration::from_secs(30);
/// When a prepared menu is built anew for a pointer that still rests there: before it is too old, so that a right click after a long
/// rest finds one as well (issue 6605).
const RENEW_AFTER: std::time::Duration = std::time::Duration::from_secs(25);
const _: () = assert!(RENEW_AFTER.as_secs() < PREPARED_FOR.as_secs());
/// How often that is done for one rest (five minutes): a pointer left on a file does not keep the shell's extensions busy for hours.
const RENEWALS: u8 = 12;

/// What the shell's worker gives for a menu: the classic menu (session, items), Windows 11's packaged commands.
type MenuFirst = (Result<(u64, Vec<ShellItem>), String>, Vec<Packaged>);
/// The submenus the worker left for later, filled right after: (`ShellItem::deferred`, items).
type MenuLater = Result<Vec<(u8, Vec<ShellItem>)>, String>;
/// "Open with"'s handlers, read on their own background thread (issue 2115, 2756).
type MenuOpenWith = Vec<rf_win::openwith::App>;

/// A menu being built (or built) on the shell's worker: its first part, the submenus left for later,
/// and "Open with"'s handlers on their own thread.
pub(crate) struct MenuJob {
    first: oneshot::Receiver<MenuFirst>,
    later: oneshot::Receiver<MenuLater>,
    open_with: oneshot::Receiver<MenuOpenWith>,
}

/// A menu prepared while the pointer rested on these items (Settings › "Prepare the menu ahead").
pub(crate) struct PreparedMenu {
    key: Vec<PathBuf>,
    at: std::time::Instant,
    job: MenuJob,
}

/// Builds a menu's shell parts on the shell's worker: the classic menu (its self-filling submenus left for a second step that
/// follows at once) and Windows 11's packaged commands. "Open with"'s handlers are read on their own background thread
/// (issue 2115, 2756), so that submenu no longer waits behind this job: it used to be filled at the very end of it, behind a
/// `CoCreateInstance` that can hang for good (issue 2713).
fn start_menu_job(target: ShellTarget, pkg_items: Vec<PathBuf>, background: bool) -> MenuJob {
    let (tx, first) = oneshot::channel();
    // The submenus the shell fills only when they open ("Cast to device") are left out of the first answer and filled
    // right after it: filling one took 70–210 ms, and nothing of Windows' showed until it was done.
    let (tx_later, later) = oneshot::channel();
    let pkg_for_menu = pkg_items.clone();
    rf_win::sta::run_menu(move |owner| {
        let packaged = packaged_commands(rf_win::pkgverbs::for_items(&pkg_for_menu, background));
        // (the empty area's menu fills "New" at once: its submenu is how "New" is told)
        let built = if background { rf_win::ctxmenu::build(owner, &target, false) } else { rf_win::ctxmenu::build_deferring(owner, &target) };
        let built = built.map_err(|e| format!("{e:#}"));
        let later = built.as_ref().ok().filter(|(_, items)| items.iter().any(|i| i.deferred.is_some())).map(|(s, _)| *s);
        let _ = tx.send((built, packaged));
        let _ = tx_later.send(match later {
            Some(session) => rf_win::ctxmenu::fill_deferred(session).map_err(|e| format!("{e:#}")),
            None => Ok(Vec::new()),
        });
    });
    // "Open with"'s handlers, on a background thread of their own (issue 2115, 2756):
    // `SHAssocEnumHandlers` needs no shell STA, and a menu thread stuck in a packaged command
    // (issue 2713) must not hold them. The user's own programs and Send to are read by the
    // caller alongside (see `show_context_menu`), not here.
    let (tx_ow, open_with) = oneshot::channel();
    std::thread::spawn(move || {
        // (on Linux this reads files that have no extension)
        let ext = rf_win::openwith::ext_for_items(&pkg_items);
        let handlers = ext.as_deref().map(rf_win::openwith::handlers).unwrap_or_default();
        let _ = tx_ow.send(handlers);
    });
    MenuJob { first, later, open_with }
}

#[cfg(windows)]
fn cursor() -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

#[cfg(not(windows))]
fn cursor() -> (i32, i32) {
    (0, 0)
}

impl FolderView {
    /// Opens our context menu for the selection (or the folder background) at the mouse.
    pub fn show_context_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        // (Linux: files another program copied make Paste available)
        #[cfg(target_os = "linux")]
        crate::linux_clipboard::pull(cx);
        if self.location().cloud_address().is_some() {
            if self.loading || self.error.is_some() { return }
            // Never ask a shell extension for verbs on a cloud address.
            let me = cx.entity().downgrade();
            let mut menu = Menu::default();
            if background {
                menu.items.extend([own_new_folder(&me), own_new_text(&me)]);
            } else {
                menu.items.push(Item::action(t!("Aç"), icon(L::FolderOpen), act(&me, |v, _, cx| v.open_from_menu(cx))).hint(crate::keymap_editor::menu_keys("Enter", cx)));
                menu.items.push(Item::action(t!("Kes"), icon(L::Scissors), act(&me, |v, w, cx| v.copy_to_clipboard(Transfer::Move, w, cx))));
                menu.items.push(Item::action(t!("Kopyala"), icon(L::Copy), act(&me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))));
                if self.selected.len() == 1 {
                    menu.items.push(Item::action(t!("Yeniden adlandır"), icon(L::TextCursorInput), act(&me, |v, w, cx| v.begin_rename(w, cx))).hint("F2"));
                }
                // (Shift held at the click deletes for good, as Shift+Del does: Discord 2026-12-25. The keyboard is asked too: the menu
                // is a window of its own, and the main window behind it may not have heard of a Shift pressed after it opened)
                menu.items.push(Item::action(t!("Sil"), icon(L::Trash), act(&me, |v, w, cx| v.delete_selected(shift_down() || w.modifiers().shift, w, cx))).hint("Del"));
            }
            if background || self.selected_is_single_dir() {
                menu.items.push(Item::action(t!("Yapıştır"), icon(L::ClipboardPaste), act(&me, move |v, w, cx| {
                    if background { v.paste(w, cx); } else { v.paste_into_selected(w, cx); }
                })).enabled(crate::ops::cloud_clipboard() || crate::archive_view::can_paste_files()));
            }
            if background {
                menu.items.push(Item::action(t!("Yenile"), icon(L::RotateCw), act(&me, |v, _, cx| v.refresh(cx))));
            }
            fluent_menu::show_context(menu, window.mouse_position(), window, cx);
            return;
        }
        // Linux: a share of a server has no path before it is connected, so the menus below took a click on one for the background
        #[cfg(target_os = "linux")]
        if !background && !self.selected.is_empty() && self.location().path().is_some_and(|p| rf_win::network::server_root(p).is_some()) {
            let me = cx.entity().downgrade();
            let mut menu = Menu::default();
            menu.items.push(Item::action(t!("Aç"), icon(L::FolderOpen), act(&me, |v, _, cx| v.open_from_menu(cx))).hint(crate::keymap_editor::menu_keys("Enter", cx)));
            if !self.is_picking() && let Some(uri) = self.selected_network_place() {
                let pin = rf_win::gvfs::folder_address(&uri).filter(|_| cx.global::<crate::settings::Settings>().menu.pin);
                menu.items.extend(self.network_place_rows(uri, &me, cx));
                if let Some(address) = pin {
                    menu.items.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(&me, move |v, _, cx| v.pin(PathBuf::from(&address), cx))));
                }
            }
            fluent_menu::show_context(menu, window.mouse_position(), window, cx);
            return;
        }
        if matches!(self.location(), rf_core::history::Location::Shell { .. }) {
            if shift_down() {
                self.show_shell_folder_menu(background, cx);
            } else {
                self.show_shell_fluent_menu(background, window, cx);
            }
            return;
        }
        #[cfg(windows)]
        let shift = unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
            GetKeyState(VK_SHIFT.0 as i32) < 0
        };
        #[cfg(not(windows))]
        let shift = false;
        // Shift held: our menu with every command (issue 833: the settings promised that, and Shift opened Windows' classic menu
        // instead), or the classic menu by Settings › Menu › "Shift+right-click opens Windows' classic menu"; always, by the other setting
        let menu_set = &cx.global::<crate::settings::Settings>().menu;
        if (shift && menu_set.shift_classic) || menu_set.always_classic {
            self.show_native_menu(background, window, cx);
            return;
        }
        let items = if background { Vec::new() } else { self.selection_paths() };
        let Some(dir) = self.menu_dir(&items) else { return };
        let background = background || items.is_empty();
        let me = cx.entity().downgrade();
        let menu = if background { self.background_menu(&me, &dir, cx) } else { self.items_menu(&me, &dir, &items, crate::theme::Palette::for_window(window).text, cx) };
        // Shell items in the background: QueryContextMenu can take a second with slow extensions.
        let target = if background { ShellTarget::Background(dir.clone()) } else { ShellTarget::Items(items.clone()) };
        // Start the shell and Send to together. The popup waits for the merged rows (issue 1998).
        let pkg_items = if background { vec![dir.clone()] } else { items.clone() };
        let job = match self.prepared_menu.take() {
            Some(p) if !background && p.key == items && p.at.elapsed() < PREPARED_FOR => p.job,
            _ => start_menu_job(target, pkg_items, background),
        };
        let pos = window.mouse_position();
        // With Windows' own rows under "Show more options" the menu opens at once: our rows are all there without them, those of the
        // file's type (Install, Mount, Extract) too. The row is there from the start and stays, so nothing moves when they come
        // (issues 368, 5948: it showed for a moment and went, or came late).
        // Listed in the menu itself they change its height, so there the row is held back and the menu waits for them a moment
        // (issues 1998, 4146, 4058). So it is where no rows can come: inside an archive, on an FTP or SFTP server,
        // and on Linux.
        let inline_more = cx.global::<crate::settings::Settings>().menu.effective_inline_more();
        // (told by the names: a disk that sleeps or a share that is gone must not hold the menu. A folder named like an archive waits as
        // well, no harm)
        let by_name = crate::archive_view::is_browsable_path_by_name;
        let in_archive = if background { by_name(&dir) } else { items.iter().any(|p| p.parent().is_some_and(by_name)) };
        let menu_view = if inline_more || in_archive || rf_win::ftp::is_remote(&dir) || !cfg!(windows) {
            fluent_menu::show_context_holding(menu, pos, "more", window, cx)
        } else {
            fluent_menu::show_context_at_once(menu, pos, act(&me, move |v, w, cx| v.show_native_menu(background, w, cx)), window, cx)
        };
        let kind = if background { "folder background" } else if self.selected_are_dirs() { "folders" } else { "files" };
        let file_type = if kind == "files" { file_type_of(&items) } else { String::new() };
        menu_view.update(cx, |m, _| m.expect_rows(kind, file_type));
        if !background {
            self.prepare_again_after(&menu_view, items.clone(), cx);
        }
        // The user's own programs for the first selected file's type (Settings > File types): read with their icons
        // on the Open with task below, never on the UI thread (a registry read here would stall the click).
        let send_to = !background && send_to_fits(&items, cx);
        let drives = if send_to { self.send_to_drives(cx) } else { Vec::new() };
        let send_items = items.clone();
        // the selection's and the folder's names, which programs write into their commands ("Compress to "Song.zip""): taken out
        // where commands are hidden one by one, so a command is the same one whatever it is given
        let names = variable_names(&items, &dir);
        // the packaged apps' commands of Windows 11's new menu (issue 107), read on the worker with their icons
        // a menu prepared while the pointer rested on these same items is used as it is (Settings › "Prepare the menu ahead"); any
        // other prepared one is dropped
        // Our own "Set as desktop background" stands for one picture: Windows' row of the same name goes then (issue 2007: both were
        // listed). With several pictures it stays, since Windows makes a slideshow of them and ours does not.
        let own_wallpaper = !background && items.len() == 1 && rf_win::fileactions::is_image(&items[0]);
        // (as `items_menu` decides it: the row and the entry it replaces go together)
        let own_scan = !background && items.len() == 1 && self.selected_is_single_dir() && scans_with_rustytree(&items[0], cx);
        let MenuJob { first: rx, later: rx_later, open_with: rx_ow } = job;
        let menu_weak = menu_view.downgrade();
        // "Open with" on its own thread (issue 2115, 2756): it must not wait for the menu job above.
        let ow_weak = menu_weak.clone();
        let ow_me = me.clone();
        let ow_items = items.clone();
        // The user's own programs (Settings > File types) and their icons are read on the same
        // background task as the handlers: `programs_for` is a registry read, `get_image` a
        // shell call, and neither may run on the UI executor this coroutine runs on.
        let ow_first = if background { None } else { items.first().cloned() };
        let type_items = items.clone();
        cx.spawn(async move |_, cx| {
            let (ow_ext, apps, own, others) = cx
                .background_spawn(async move {
                    let mut apps = rx_ow.await.unwrap_or_default();
                    let ow_ext = rf_win::openwith::ext_for_items(&type_items);
                    let ow_only = ow_ext.as_deref().is_some_and(|e| rf_core::openrules::only_these(&rf_win::openrules::rules(), e.trim_start_matches('.')));
                    let own: Vec<OwnProgram> = ow_first
                        .map(|f| rf_win::openrules::programs_for(&f))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|program| {
                            let icon = rf_win::thumbs::get_image(std::path::Path::new(&program), 32, rf_win::thumbs::Kind::Icon).ok();
                            (program, icon)
                        })
                        .collect();
                    // the user wants their own list alone for this type (issue 2970)
                    if ow_only && !own.is_empty() {
                        apps.clear();
                    }
                    // Linux has no chooser to hand "Choose another app" to: its programs are a submenu, read here too
                    #[cfg(target_os = "linux")]
                    let others = ow_ext.as_deref().map(rf_win::openwith::other_apps).unwrap_or_default();
                    #[cfg(not(target_os = "linux"))]
                    let others: Vec<rf_win::openwith::App> = Vec::new();
                    (ow_ext, apps, own, others)
                })
                .await;
            let _ = cx.update(|cx| {
                if let Some(m) = ow_weak.upgrade() {
                    let pending = open_with_pending(&ow_me, own, ow_ext, apps, others, ow_items.clone(), cx);
                    m.update(cx, |m, cx| m.set_pending("openwith", pending, cx));
                }
            });
        })
        .detach();
        // "Send to" on its own thread (issue 2756): its entries are read from the SendTo folder,
        // not from the shell menu, so a stuck menu job must not hold it either.
        // The names of our "Send to" entries, for telling Windows' own "Send to" submenu in the shell's menu and leaving it out
        // (issue 3144: since "Send to" moved to its own thread the split got no names and Windows' submenu was listed as well).
        let send_names: std::sync::Arc<parking_lot::Mutex<Option<Vec<String>>>> = std::sync::Arc::new(parking_lot::Mutex::new(None));
        if send_to {
            let st_weak = menu_weak.clone();
            let st_drives = drives.clone();
            // in the Explorer look the drives wear Windows' own icons, as in the sidebar (issue 8822): asked for now, drawn if they are
            // there when the submenu is filled (a share that is gone must not hold it; the next menu has them)
            let prefs = cx.global::<crate::settings::Settings>();
            let st_images = (prefs.windows_file_explorer_theme || prefs.menu_windows_icons).then(|| self.images.clone());
            if let Some(images) = &st_images {
                drive_icons(drives.clone(), Some(images), cx);
            }
            let st_items = send_items.clone();
            let st_names = send_names.clone();
            cx.spawn(async move |_, cx| {
                let (tx, rx) = oneshot::channel::<Vec<SendTarget>>();
                std::thread::spawn(move || {
                    let targets = send_to_targets();
                    *st_names.lock() = Some(targets.iter().map(|(t, _)| t.name.clone()).collect());
                    let _ = tx.send(targets);
                });
                let targets = rx.await.unwrap_or_default();
                let _ = cx.update(|cx| {
                    if let Some(m) = st_weak.upgrade() {
                        let pending = send_to_items(targets, drive_icons(st_drives, st_images.as_ref(), cx), st_items);
                        m.update(cx, |m, cx| m.set_pending("sendto", pending, cx));
                    }
                });
            })
            .detach();
        }
        cx.spawn(async move |_, cx| {
            let (result, packaged) = rx.await.unwrap_or_else(|_| (Err("cancelled".into()), Vec::new()));
            // the SendTo folder is read from a cache in a few ms, long before the shell's menu is done; a short wait covers a first,
            // slow read, and after it the shell's submenu stays rather than the menu waiting on "Send to"
            if send_to {
                for _ in 0..25 {
                    if send_names.lock().is_some() {
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
                }
            }
            let send_names: Vec<String> = send_names.lock().clone().unwrap_or_default();
            let session = result.as_ref().ok().map(|(s, _)| *s);
            cx.update(|cx| {
                let (more, _open_with, new) = match result {
                    Ok((session, mut shell)) => {
                        // The shell's own "Open with" (the `openas` submenu) is ours now, read from
                        // `rf_win::openwith` (issue 2115, 2756): drop it here so it is not listed twice.
                        shell.retain(|it| !(it.deferred.is_some() && it.verb.eq_ignore_ascii_case("openas")) && !(it.verb.eq_ignore_ascii_case("openas") && !it.children.is_empty()));
                        if own_wallpaper {
                            shell.retain(|it| !it.verb.eq_ignore_ascii_case("setdesktopwallpaper"));
                        }
                        if own_scan {
                            shell.retain(|it| !is_rustytree_entry(it));
                        }
                        split_shell_items(&me, session, shell, background, &send_names, cx)
                    }
                    Err(e) => {
                        log::warn!("shell menu: {e}");
                        (Pending::Failed, Pending::Failed, Pending::Failed)
                    }
                };
                let _ = _open_with;
                // (inalterm as the terminal: Windows Terminal's packaged "Open in Terminal" goes; our row, named inalterm, stays)
                let mut packaged = packaged;
                if rf_win::shell::is_inalterm_selected() {
                    packaged.retain(|p| !rf_win::pkgverbs::is_windows_terminal_family(&p.family));
                }
                let more = with_packaged(packaged, more, &cx.global::<crate::settings::Settings>().menu, &names);
                let inline = cx.global::<crate::settings::Settings>().menu.effective_inline_more();
                if let Some(m) = menu_weak.upgrade() {
                    m.update(cx, |m, cx| {
                        m.set_pending("more", more, cx);
                        m.set_pending("new", new, cx);
                        // Settings: shell extensions listed in the menu itself, not in a submenu
                        if inline {
                            m.inline_pending("more", cx);
                        }
                    });
                }
            });
            // the submenus left for later, filled by the worker right after the rest
            let filled = rx_later.await.unwrap_or_else(|_| Err("cancelled".into()));
            let Some(session) = session else { return };
            let _ = cx.update(|cx| {
                let Some(m) = menu_weak.upgrade() else { return };
                match filled {
                    Ok(subs) => {
                        for (k, children) in subs {
                            let items = Pending::Ready(Rc::new(to_items(&me, session, &tidy(children), cx)));
                            if let Some(&key) = DEFERRED_KEYS.get(k as usize) {
                                m.update(cx, |m, cx| m.set_pending(key, items, cx));
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("shell menu, submenus left for later: {e}");
                        for key in DEFERRED_KEYS {
                            m.update(cx, |m, cx| m.set_pending(key, Pending::Failed, cx));
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Settings › "Prepare the menu ahead". The pointer came onto item `vi` (`on`) or left it: once it has rested there
    /// `PREPARE_AFTER`, the item's menu is built in the background, so that a right click on it opens at once.
    pub(crate) fn menu_prefetch_hover(&mut self, vi: usize, on: bool, cx: &mut Context<Self>) {
        self.prefetch_serial += 1;
        if !on || !cx.global::<crate::settings::Settings>().menu.prepare_on_hover {
            return;
        }
        let serial = self.prefetch_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREPARE_AFTER).await;
            let _ = this.update(cx, |v, cx| {
                if v.prefetch_serial == serial {
                    v.prepare_menu_for(vi, cx);
                }
            });
        })
        .detach();
    }

    fn prepare_menu_for(&mut self, vi: usize, cx: &mut Context<Self>) {
        if fluent_menu::is_open(cx) || self.native_menu || self.renaming.is_some() {
            return;
        }
        if matches!(self.location(), rf_core::history::Location::Shell { .. }) {
            return;
        }
        let Some(&ei) = self.visible.get(vi) else { return };
        // what a right click on it would show the menu of: the selection if it is in it, else the item alone
        let items: Vec<PathBuf> = if self.selected.contains(&ei) { self.selection_paths() } else { self.path_of(ei).into_iter().collect() };
        if items.is_empty() || self.menu_dir(&items).is_none() {
            return;
        }
        if self.prepared_menu.as_ref().is_some_and(|p| p.key == items && p.at.elapsed() < RENEW_AFTER) {
            return;
        }
        self.prepare_menu(items, RENEWALS, cx);
    }

    /// Builds the menu of `items` ahead, and builds it anew up to `renewals` times while the pointer rests and nothing used it.
    fn prepare_menu(&mut self, items: Vec<PathBuf>, renewals: u8, cx: &mut Context<Self>) {
        let job = start_menu_job(ShellTarget::Items(items.clone()), items.clone(), false);
        let at = std::time::Instant::now();
        self.prepared_menu = Some(PreparedMenu { key: items.clone(), at, job });
        if renewals == 0 {
            return;
        }
        let serial = self.prefetch_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RENEW_AFTER).await;
            let _ = this.update(cx, |v, cx| {
                let unused = v.prepared_menu.as_ref().is_some_and(|p| p.at == at);
                if unused && v.prefetch_serial == serial && !fluent_menu::is_open(cx) && !v.native_menu && v.renaming.is_none() {
                    v.prepare_menu(items, renewals - 1, cx);
                }
            });
        })
        .detach();
    }

    /// The menu `menu` of `items` took the prepared one with it. When it closes and the pointer is still where it was, the next one
    /// is prepared: no hover comes for a pointer that did not move, and a second right click there waited for the shell (issue 6605).
    fn prepare_again_after(&mut self, menu: &Entity<fluent_menu::MenuView>, items: Vec<PathBuf>, cx: &mut Context<Self>) {
        // (where the pointer's place is not known, `cursor` says the same always)
        if !cfg!(windows) || !cx.global::<crate::settings::Settings>().menu.prepare_on_hover {
            return;
        }
        let at = cursor();
        cx.observe_release(menu, move |v, _, cx| {
            // (a command of the menu may have renamed the item, or taken it away)
            let same = cursor() == at && v.selection_paths() == items;
            if same && v.prepared_menu.is_none() && !fluent_menu::is_open(cx) && !v.native_menu && v.renaming.is_none() {
                v.prepare_menu(items.clone(), RENEWALS, cx);
            }
        })
        .detach();
    }

    /// Whether this is a server's list of shares (`\\server`), which is no folder: nothing can be made in it or pasted into it.
    pub(crate) fn lists_shares(&self) -> bool {
        self.location().path().is_some_and(|p| rf_win::network::server_root(p).is_some())
    }

    fn quick_clipboard(&self, me: &Me, with_items: bool) -> Vec<Quick> {
        #[cfg(target_os = "linux")]
        if self.location().path().is_some_and(|p| rf_win::network::server_root(p).is_some()) {
            return Vec::new();
        }
        let paste_ok = crate::ops::cloud_clipboard() || crate::archive_view::can_paste();
        if !with_items {
            let paste_ok = paste_ok && !self.lists_shares();
            return vec![
                Quick::new(L::ClipboardPaste, t!("Yapıştır  (Ctrl+V)"), paste_ok, act(me, |v, w, cx| v.paste(w, cx))).keys("Ctrl+V").key('p'),
                Quick::new(L::Wrench, t!("Özellikler  (Alt+Enter)"), true, act(me, |v, _, cx| v.folder_properties(cx))).keys("Alt+Enter").key('r'),
            ];
        }
        // (the shares of a server, as a drive in the sidebar's menu: Windows offers none of these for them either)
        let root = crate::status_center::has_root(&self.selection_paths());
        let mut quick = vec![
            Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), !root, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Move, w, cx))).keys("Ctrl+X").key('t'),
            Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))).keys("Ctrl+C").key('c'),
            Quick::new(
                L::ClipboardPaste,
                t!("Yapıştır  (Ctrl+V)"),
                paste_ok,
                act(me, |v, w, cx| if v.selected_is_single_dir() { v.paste_into_selected(w, cx) } else { v.paste(w, cx) }),
            )
            .keys("Ctrl+V")
            .key('p'),
            Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), !root, act(me, |v, w, cx| v.rename_selection(w, cx))).keys("F2").key('m'),
            Quick::new(L::Share2, t!("Paylaş"), true, act(me, |v, w, cx| v.share(w, cx))),
            Quick::new(L::Trash, t!("Sil  (Del)"), !root, act(me, |v, w, cx| v.delete_selected(shift_down() || w.modifiers().shift, w, cx))).keys("Del").key('d'),
            Quick::new(L::Wrench, t!("Özellikler  (Alt+Enter)"), true, act(me, |v, _, cx| v.properties(cx))).keys("Alt+Enter").key('r'),
        ];
        // (Share is Windows' share sheet: Linux has none, and the button did nothing there)
        if cfg!(target_os = "linux") {
            quick.retain(|q| q.icon != L::Share2);
        }
        quick
    }

    /// `text` is the menu's text colour, for the line icon of "Open" in the Explorer look.
    fn items_menu(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf], text: gpui::Hsla, cx: &mut Context<Self>) -> Menu {
        let single_dir = items.len() == 1 && self.selected_is_single_dir();
        // Members of an archive (ZIP, 7z, RAR... opened like a folder) have no file of their own: the rows that need one are left out
        // (a shortcut, running as administrator, compressing, tags, the Shelf, the terminal...), and the few that make sense take an
        // extracted copy first (the desktop background, installing a font). Copying out, dragging out, renaming and deleting inside work.
        let in_archive = items.iter().any(|p| crate::archive_view::split(p).is_some() && !p.exists());
        // one archive that opens like a folder: it can open in a new tab or window too (Discord, 2026-11-20).
        // An archive inside another archive counts too (issue 2973): it opens from its copy.
        let single_archive = items.len() == 1
            && !single_dir
            && cx.global::<crate::settings::Settings>().browse_archives
            // (the name first: the disk was asked about every file right-clicked, and a sleeping share held the window for that)
            && ((crate::archive_view::may_be_archive_name(&items[0]) && items[0].exists() && crate::archive_view::is_browsable(&items[0]))
                || (in_archive && crate::archive_view::is_browsable_by_name(&items[0])));
        let has_files = !self.selected_is_single_dir() || items.len() > 1;
        let target_dir = if single_dir { items[0].clone() } else { dir.to_path_buf() };
        let prefs = cx.global::<crate::settings::Settings>();
        let (mp, show_flatten, explorer_theme) = (prefs.menu.clone(), prefs.show_flatten, prefs.windows_file_explorer_theme);
        let mut v: Vec<Item> = Vec::new();

        // (Settings › "Plain icon beside Open" keeps the line icon in the Explorer look too, issue 6427; in the text's colour as the
        // glyphs of the other rows, since this icon has no Windows glyph and would be drawn blue)
        let open_icon = if explorer_theme && mp.open_plain_icon {
            MenuIcon::Tinted(L::SquareArrowOutUpRight, text)
        } else if explorer_theme {
            items
                .first()
                .and_then(|path| {
                    let parsing = path.to_string_lossy();
                    self.images.update(cx, |images, cx| {
                        // (on rustyfiles itself the icon chosen in Settings, as the Dock and the taskbar show it, issue 3416)
                        let ours = rf_win::app_icon::points_at_us(&parsing).then(|| images.chosen_app_icon_ui(16, cx)).flatten();
                        ours.or_else(|| images.shell_icon_ui(&parsing, 16, cx))
                    })
                })
                .map(MenuIcon::Image)
                // while that one is on its way, the icon its row shows, which is most often at hand already (issues 3393, 3571: the
                // menu is built once, so its first opening showed a plain outline); with Settings › "Windows' icons while pictures
                // load", none rather than ours when the row has none either
                .or_else(|| {
                    if let Some(img) = items.first().and_then(|p| self.row_icon_of(p, cx)) {
                        return Some(MenuIcon::Image(img));
                    }
                    let first_is_dir = single_dir || items.first().is_some_and(|p| p.is_dir());
                    crate::settings::windows_placeholder_icons_for(first_is_dir).then_some(MenuIcon::None)
                })
                .unwrap_or_else(|| {
                    if single_dir {
                        MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true))
                    } else {
                        let ext = items.first().and_then(|path| path.extension()).map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_default();
                        MenuIcon::Lucide(crate::icons::icon_for(crate::icons::category_for_ext(&ext)))
                    }
                })
        } else {
            icon(L::SquareArrowOutUpRight)
        };
        // (the row of Open, which a variant of it can sit beside: in a new tab for a folder, as administrator for a program)
        let mut open_row = None;
        if mp.open {
            open_row = Some(v.len());
            v.push(Item::action(t!("Aç"), open_icon, act(me, |v, _, cx| v.open_from_menu(cx))).hint(crate::keymap_editor::menu_keys("Enter", cx)));
        }
        // a shortcut's "Open file location" right under Open, as in Explorer (issue 317): its target's folder, with the target selected
        if items.len() == 1 && !in_archive && items[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            let link = items[0].clone();
            v.push(Item::action(t!("Dosya konumunu aç"), icon(L::FolderOpen), act(me, move |_, _, cx| {
                let link = link.clone();
                cx.spawn(async move |this, cx| {
                    let target = cx.background_executor().spawn(async move { rf_win::shortcut::resolve(&link).ok().map(|i| i.target) }).await;
                    let Some(target) = target.filter(|t| !t.as_os_str().is_empty()) else { return };
                    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { return };
                    let (parent, name) = (parent.to_path_buf(), name.to_string_lossy().into_owned());
                    let _ = this.update(cx, |v, cx| {
                        v.set_reselect(name);
                        v.navigate(Location::Path(parent), cx);
                    });
                })
                .detach();
            })));
        }
        // the commands of the file's own type go here, right below Open (see `raise`)
        let mut type_at = v.len();
        if single_dir || single_archive {
            let opened = if single_archive { items[0].clone() } else { target_dir.clone() };
            let (a, bg, b) = (opened.clone(), opened.clone(), opened);
            if mp.open_in_new_tab {
                let run = act(me, move |_, _, cx| cx.emit(FolderEvent::OpenInNewTab(Location::Path(a.clone()))));
                // With "Open in new tab in background" also shown, both are rows, so the background one sits right below its sibling.
                match open_row {
                    Some(ix) if !mp.open_in_background_tab => {
                        v[ix] = v[ix].clone().side(L::SquarePlus, t!("Yeni sekmede aç"), false, run)
                    }
                    _ => v.push(Item::action(t!("Yeni sekmede aç"), icon(L::SquarePlus), run).hint(crate::keymap_editor::menu_keys("Shift+Enter", cx))),
                }
            }
            if mp.open_in_background_tab {
                let run = act(me, move |_, _, cx| cx.emit(FolderEvent::OpenInBackgroundTab(Location::Path(bg.clone()))));
                v.push(Item::action(t!("Yeni sekmede arka planda aç"), icon(L::SquarePlus), run));
            }
            if mp.open_in_new_tab || mp.open_in_background_tab {
                // the file's own commands (Install, Mount...) go below the open rows
                type_at = v.len();
            }
            if mp.open_in_new_window {
                v.push(Item::action(t!("Yeni pencerede aç"), icon(L::AppWindow), act(me, move |_, _, cx| {
                    cx.emit(FolderEvent::OpenInNewWindow(Location::Path(b.clone())))
                })));
            }
            if self.dual {
                let c = target_dir.clone();
                v.push(Item::action(t!("Diğer panelde aç"), icon(L::Columns2), act(me, move |_, _, cx| {
                    cx.emit(FolderEvent::OpenInOtherPane(Location::Path(c.clone())))
                })));
            }
        }
        // (Settings › "Programs without Open with": for programs alone with Shift only, or with "Always show every command", as `full`
        // below: issue 3017)
        let (leave_out, all) = (cx.global::<crate::settings::Settings>().menu_programs_no_open_with, cx.global::<crate::settings::Settings>().menu_show_all);
        if has_files && (!leave_out || all || shift_down() || open_with_fits(items, |p| !rf_win::openrules::programs_for(p).is_empty())) {
            let icon = icon(L::LayoutGrid);
            v.push(Item::Sub { hint: None,
                mnemonic: None,
                label: t!("Şununla aç").into(),
                icon,
                items: Sub::Pending { key: "openwith", fallback: None },
                click: None,
            });
        }
        #[cfg(windows)]
        if mp.open_in_bridge && let Some(exe) = BRIDGE.get()
            && let Some(file) = bridge_file(items, single_dir, in_archive)
        {
            v.push(bridge_row(me, exe, file.clone()));
        }
        if explorer_theme && (crate::ops::cloud_clipboard() || crate::archive_view::can_paste()) {
            v.push(
                Item::action(
                    t!("Yapıştır"),
                    icon(L::ClipboardPaste),
                    act(me, |v, w, cx| if v.selected_is_single_dir() { v.paste_into_selected(w, cx) } else { v.paste(w, cx) }),
                )
                .hint(crate::keymap_editor::menu_keys("Ctrl+V", cx)),
            );
        }
        // Explorer's "Send to" in the first menu (issue 117): its entries come with the shell's items (see `show_context_menu`)
        if send_to_fits(items, cx) {
            v.push(Item::Sub { hint: None, mnemonic: None, label: t!("Gönder").into(), icon: icon(L::Send), items: Sub::Pending { key: "sendto", fallback: None }, click: None });
        }
        // (Home's recent item with rustyfiles' own menu too: the folder a recent file is in)
        if (self.is_search() || matches!(self.location(), Location::Home)) && items.len() == 1 {
            let p = items[0].clone();
            v.push(Item::action(t!("Dosya konumunu aç"), icon(L::FolderOpen), act(me, move |v, _, cx| v.show_location(&p, cx))));
        }
        v.push(Item::Separator);
        if mp.copy_path {
            // the same in quotation marks, as File Explorer's "Copy as path" gives it, beside the row (discussion 1033: pasting into a
            // terminal a path with a space in it; Ctrl+Alt+C did it already, but nothing in the menu said so)
            v.push(
                Item::action(t!("Öğe yolunu kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_path(cx)))
                    .hint(crate::keymap_editor::menu_keys("Ctrl+Shift+C", cx))
                    .side(L::Quote, t!("Tırnak içinde kopyala"), false, act(me, |v, _, cx| v.copy_path_with(true, cx)))
                    // (its keys apart from its name: as a row of its own they go to the shortcut column, issue 1400)
                    .side_keys("Ctrl+Alt+C"),
            );
            if mp.copy_name {
                let mut row = Item::action(t!("Adı kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_names(false, cx)));
                if has_files {
                    row = row.side(L::TextCursorInput, t!("Adı uzantısız kopyala"), false, act(me, |v, _, cx| v.copy_names(true, cx)));
                }
                v.push(row);
            }
        }
        // The commands seldom needed come with Shift held (Shift+right-click, Shift+F10), as Explorer's extended commands do, or always
        // with Settings › General › "Always show every command" (the full menus are long).
        let full = shift_down() || cx.global::<crate::settings::Settings>().menu_show_all;
        if full && !in_archive {
            v.push(Item::action(t!("Çoğalt"), icon(L::CopyPlus), act(me, |v, _, cx| v.duplicate_selected(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+Alt+D", cx)));
            // which programs hold these open (the reason a delete or a move says another program uses a file)
            let held = items.to_vec();
            v.push(Item::action(t!("Kullanan programlar"), icon(L::Lock), act(me, move |v, w, cx| v.show_lockers(held.clone(), w, cx))));
            // past the Recycle Bin, as Shift+Delete (issue 458: it was only the shortcut)
            v.push(Item::action(t!("Kalıcı olarak sil"), icon(L::TrashOff), act(me, |v, w, cx| v.delete_selected(true, w, cx))).hint(crate::keymap_editor::menu_keys("Shift+Del", cx)).enabled(!crate::status_center::has_root(items)));
        }
        if full && mp.create_shortcut && !in_archive {
            let link_items = items.to_vec();
            v.push(Item::action(t!("Kısayol oluştur"), icon(L::Link), move |_, cx| create_shortcuts(link_items.clone(), cx)));
        }
        // in the normal menu too when several items in a plain folder are selected (issue 3041: the website names this command
        // but only the full menu showed it and Show more options holds the shell rows only)
        let plain_folder = matches!(self.location(), Location::Path(_)) && !rf_win::ftp::is_ftp(dir) && rf_win::network::server_root(dir).is_none();
        if !self.is_search() && !in_archive && (full || (items.len() > 1 && plain_folder)) {
            let sel = items.to_vec();
            v.push(Item::action(t!("Seçimle klasör oluştur"), icon(L::FolderInput), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx))));
        }
        if mp.disk_usage && full && single_dir && crate::archive_view::split(&target_dir).is_none() && !rf_win::ftp::is_remote(&target_dir) {
            let d = target_dir.clone();
            v.push(Item::action(t!("Disk kullanımını göster"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
        // (in the short menu too: whoever installs the add-on wants it at hand, and its own entry was a submenu away)
        if single_dir && !in_archive && scans_with_rustytree(&target_dir, cx) {
            v.push(rustytree_row(&target_dir));
        }
        #[cfg(windows)]
        v.extend(pin_to_start_row(me, items, single_dir, in_archive, cx));
        match pin_kind(items, single_dir).filter(|_| mp.pin) {
            Some(false) => {
                let d = target_dir.clone();
                v.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(me, move |v, _, cx| v.pin(d.clone(), cx))));
            }
            // a shortcut: the folder it points at, read when pressed (issue 1325)
            Some(true) => {
                let link = items[0].clone();
                v.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(me, move |v, _, cx| v.pin_shortcut(link.clone(), cx))));
            }
            None => {}
        }
        // a server's share, in the short menu too: Windows' own window with the address filled in (issue 1666)
        if single_dir && let Some(share) = rf_win::network::share_root(&target_dir) {
            v.push(Item::action(t!("Ağ sürücüsüne bağlan…"), icon(L::Network), move |w, _| {
                let (owner, share) = (crate::workspace::Workspace::hwnd(w).unwrap_or(0), share.clone());
                std::thread::spawn(move || rf_win::network::map_share_dialog(owner, &share));
            }));
        }
        // a folder of the user's own in the sidebar's Drives section (issue 408)
        if full && single_dir && crate::archive_view::split(&target_dir).is_none() && target_dir.parent().is_some() {
            let d = target_dir.clone();
            let listed = cx.global::<crate::settings::Settings>().drive_places.contains(&d);
            let label = if listed { t!("Sürücüler bölümünden kaldır") } else { t!("Sürücüler bölümüne ekle") };
            v.push(Item::action(label, icon(L::HardDrive), move |_, cx| crate::places::toggle_drive_place(d.clone(), cx)));
        }
        // the sidebar's folder groups, while they are on: Add to group, Remove from group. In the short menu too, beside Pin to
        // sidebar: they are there only for a user who switched the groups on, to fill them as quickly as OneCommander's
        if single_dir && crate::archive_view::split(&target_dir).is_none() && target_dir.parent().is_some() {
            v.extend(crate::sidebar_groups::menu_items(&target_dir, cx));
        }
        if full && single_dir && crate::archive_view::split(&target_dir).is_none() {
            let d = target_dir.clone();
            let label = match crate::aliases::name_of(&d) {
                Some(n) => format!("{} (@{n})…", t!("Takma adı düzenle")),
                None => format!("{}…", t!("Takma ad ver")),
            };
            v.push(Item::action(label, icon(L::AtSign), move |w, cx| crate::aliases::edit_dialog(d.clone(), w, cx)));
        }
        // leave a folder (a build output, a huge cache) out of the search index
        if full && single_dir && cx.global::<crate::settings::Settings>().name_index && crate::archive_view::split(&target_dir).is_none() {
            let key = target_dir.to_string_lossy().trim_end_matches('\\').to_string();
            let out = cx.global::<crate::settings::Settings>().index_excluded.iter().any(|e| e.eq_ignore_ascii_case(&key));
            v.push(
                Item::action(t!("Aramada dizine alma"), icon(L::SearchSlash), move |_, cx| {
                    let key = key.clone();
                    crate::settings::update(cx, |s| {
                        if out {
                            s.index_excluded.retain(|e| !e.eq_ignore_ascii_case(&key));
                        } else {
                            s.index_excluded.push(key);
                        }
                    });
                })
                .checked(out),
            );
        }
        if single_dir && show_flatten && !in_archive {
            let d = target_dir.clone();
            v.push(Item::action(t!("Klasörü düzleştir"), icon(L::FolderTree), act(me, move |v, w, cx| v.flatten_folder(d.clone(), w, cx))));
        }
        // type-specific actions (Files: rotate, set as background, install font, run as administrator)
        let type_from = v.len();
        if !items.is_empty() && items.iter().all(|p| rf_win::rotate::can_rotate(p) && crate::archive_view::split(p).is_none()) {
            // one row, two halves: left and right; two rows when the two names are too long to share one (issue 1145: in Polish
            // "Obróć w lewo" stood cut off beside "Obróć w prawo")
            let (left, right) = (t!("Sola döndür"), t!("Sağa döndür"));
            if pair_fits(left, right) {
                v.push(Item::Pair {
                    left: crate::fluent_menu::Half::new(left, L::RotateCcwSquare, act(me, |v, w, cx| v.rotate_selection(false, w, cx))),
                    right: crate::fluent_menu::Half::new(right, L::RotateCwSquare, act(me, |v, w, cx| v.rotate_selection(true, w, cx))),
                });
            } else {
                v.push(Item::action(left, icon(L::RotateCcwSquare), act(me, |v, w, cx| v.rotate_selection(false, w, cx))));
                v.push(Item::action(right, icon(L::RotateCwSquare), act(me, |v, w, cx| v.rotate_selection(true, w, cx))));
            }
        }
        if items.len() == 1 {
            let p = items[0].clone();
            if rf_win::fileactions::is_image(&p) {
                v.push(background_item(p));
            } else if rf_win::fileactions::is_msi(&p) && !in_archive {
                // a Windows Installer package: the verbs Windows gives it (it has no "run as administrator"; the installer asks for it
                // itself), as in Explorer's menu (issue 211)
                for (label, verb, ic) in [(t!("Kur"), "open", L::Package), (t!("Onar"), "repair", L::Wrench), (t!("Programı kaldır"), "uninstall", L::Trash)] {
                    let p = p.clone();
                    v.push(Item::action(label, icon(ic), move |_, _| {
                        let p = p.clone();
                        rf_win::sta::run(move |owner| {
                            if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::One(p), verb, cursor()) {
                                log::warn!("msi {verb}: {e:#}");
                            }
                        });
                    }));
                }
            } else if rf_win::fileactions::is_disk_image(&p) && !in_archive && rf_win::fileactions::has_verb(&p, "mount") {
                // a disk image: Windows' own Mount, which was only under "Show more options" (issue 310)
                v.push(Item::action(t!("Bağla"), icon(L::Disc3), move |_, _| {
                    let p = p.clone();
                    rf_win::sta::run(move |owner| {
                        if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::One(p), "mount", cursor()) {
                            log::warn!("mount: {e:#}");
                        }
                    });
                }));
            } else if rf_win::fileactions::is_inf(&p) && !in_archive && rf_win::fileactions::has_verb(&p, "install") {
                // a setup information file: the Install verb Windows gives it which was only under Show more options (issue 3375)
                v.push(Item::action(t!("Kur"), icon(L::Package), move |_, _| {
                    let p = p.clone();
                    rf_win::sta::run(move |owner| {
                        if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::One(p), "install", cursor()) {
                            log::warn!("inf install: {e:#}");
                        }
                    });
                }));
            } else if !in_archive && (rf_win::fileactions::is_runnable(&p) || rf_win::fileactions::is_program_shortcut(&p)) {
                let run = move |_: &mut Window, _: &mut App| {
                    let p = p.clone();
                    rf_win::sta::run(move |owner| {
                        if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::One(p), "runas", cursor()) {
                            log::warn!("runas: {e:#}");
                        }
                    });
                };
                match open_row {
                    Some(ix) => v[ix] = v[ix].clone().side(L::ShieldCheck, t!("Yönetici olarak çalıştır"), true, run),
                    None => v.push(Item::action(t!("Yönetici olarak çalıştır"), icon(L::ShieldCheck), run)),
                }
            }
        }
        if !items.is_empty() && items.iter().all(|p| rf_win::fileactions::is_font(p)) {
            let fonts = items.to_vec();
            v.push(Item::action(t!("Yazı tipini yükle"), icon(L::Type), move |w, cx| {
                let fonts = fonts.clone();
                let title = format!("{} {}", t!("Yazı tipi yükleniyor:"), crate::i18n::items(fonts.len()));
                crate::status_center::start_with(cx, title, move |t| {
                    let total = fonts.len() as u32;
                    let installed = fonts.iter().enumerate().try_for_each(|(done, f)| {
                        // Cancel stops between two fonts (issue 5672)
                        if t.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                            return Ok(());
                        }
                        (t.on_progress)(total, done as u32, f.file_name().map(|n| n.to_string_lossy().into_owned()));
                        // (a font inside an archive is installed from a copy extracted first)
                        let real = if f.exists() { Some(f.clone()) } else { crate::archive_view::real_copy(f) };
                        let real = real.ok_or_else(|| anyhow::anyhow!("{}", t!("Arşivden çıkarılamadı")))?;
                        rf_win::fileactions::install_font_for_user(&real).map(drop)
                    });
                    // (also after a failure: the fonts before it are installed)
                    rf_win::fileactions::fonts_changed();
                    installed.map(|()| !t.cancel.load(std::sync::atomic::Ordering::Relaxed))
                }, None);
                let _ = w;
            }));
        }
        // Print, for files a program on this PC has a print command for (issue 1125; a switch in Settings, off by default). Looked up
        // for a short selection only: each file's type is asked.
        if mp.print && !in_archive && !items.is_empty() && items.len() <= 32 && items.iter().all(|p| p.is_file() && rf_win::fileactions::can_print(p)) {
            let files = items.to_vec();
            v.push(Item::action(t!("Yazdır"), icon(L::Printer), move |_, _| {
                let files = files.clone();
                rf_win::sta::run(move |owner| {
                    if let Err(e) = rf_win::fileactions::print(owner, files, cursor()) {
                        log::warn!("print: {e:#}");
                    }
                });
            }));
        }
        // Linux: a file can be made executable or have its execute bits cleared (issue 4512). The row is checked
        // when every selected file is executable; folders are left out, since their x bit means their contents can be entered.
        // The listing already read the mode with the size, so the menu does not touch the disk on the interface thread.
        #[cfg(target_os = "linux")]
        if !in_archive && let Some(all_exec) = self.selection_all_executable(items, cx) {
            let paths = items.to_vec();
            let label = if all_exec { t!("Çalıştırma iznini kaldır") } else { t!("Çalıştırılabilir yap") };
            v.push(
                Item::action(label, icon(L::Play), act(me, move |v, w, cx| v.toggle_executable(paths.clone(), !all_exec, w, cx)))
                    .checked(all_exec),
            );
        }
        raise(&mut v, type_from, &mut type_at);
        v.push(Item::Separator);

        // archives
        if mp.compress && !in_archive {
            let compress_icon = icon(L::Archive);
            let quick = cx.global::<crate::settings::Settings>().quick_compress;
            let quick_items = items.to_vec();
            let sub_items = compress_menu(items);
            // (a click on the row compresses at once in the format chosen in Settings; hovering shows the other ways)
            v.push(match quick_compress_format(quick) {
                Some(f) => Item::sub_click(t!("Sıkıştır"), compress_icon, sub_items, move |_, cx| quick_compress(cx, quick_items.clone(), f)),
                None => Item::sub(t!("Sıkıştır"), compress_icon, sub_items),
            });
        }
        // the converter's rows (pictures, archives, text and documents, PDF pages, tables, audio, video): the same rows the convert
        // ring offers while dragging
        let folders = self.selected_are_dirs();
        if mp.convert && !in_archive && !folders && let Some(rows) = convert_rows(items) {
            v.push(Item::sub(t!("Dönüştür"), icon(L::Replace), rows));
        }
        // every picture in a folder (issue 1151). In the full menu only: whether the folder has any is not known before it is read
        if full && mp.convert && !in_archive && folders && let Some(rows) = folder_convert_rows(items) {
            v.push(Item::sub(t!("Resimleri dönüştür"), icon(L::Replace), rows));
        }
        // a .torrent file, with HyperDownload installed: downloaded next to it
        if items.len() == 1
            && items[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
            && items[0].is_file()
            && crate::addons::installed(crate::hyperdownload::ID).is_some()
        {
            let file = items[0].clone();
            v.push(Item::action(t!("hyperdownload ile indir"), icon(L::Download), move |_, cx| {
                let dir = file.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                crate::hyperdownload::download_torrent(file.clone(), dir, cx)
            }));
        }
        let extract_from = v.len();
        if mp.compress && !items.is_empty() && items.iter().all(|p| rf_archive::is_supported(p)) {
            v.push(extract_item(items, cx));
        } else if mp.compress && in_archive && let Some(archive) = crate::archive_view::archive_of_all(items) {
            // files and folders inside an open archive: only what is selected comes out (issue 6925)
            v.push(extract_members_item(items, &archive, cx));
        }
        raise(&mut v, extract_from, &mut type_at);
        // in a tag's view: take that tag off here, without going to the item's folder (issue 469)
        if let rf_core::history::Location::Tag(id) = self.location().clone() {
            let paths = items.to_vec();
            v.push(Item::action(t!("Etiketi kaldır"), icon(L::Tag), act(me, move |this, _, cx| {
                crate::tags::update(cx, |t| {
                    let on: Vec<PathBuf> = paths.iter().filter(|p| t.has(p, id)).cloned().collect();
                    t.toggle(&on, id);
                });
                this.refresh(cx);
            })));
        }
        if mp.tags && !in_archive {
            v.push(Item::sub(t!("Etiketler"), icon(L::Tag), tag_items(me, items, cx)));
            // outside a tag's view, where "Remove tag" already takes that one tag off (issue 4904)
            if !matches!(self.location(), rf_core::history::Location::Tag(_))
                && cx.global::<crate::tags::Tags>().0.any_tagged(items)
            {
                let paths = items.to_vec();
                v.push(Item::action(t!("Tüm etiketleri kaldır"), icon(L::Tag), act(me, move |_, _, cx| {
                    crate::tags::update(cx, |t| t.clear(&paths));
                    cx.notify();
                })));
            }
        }
        if mp.select {
            v.push(Item::sub(t!("Seç"), icon(L::SquareCheck), select_items(me, true, self.is_compared(), cx)));
        }
        if full && mp.shelf && !in_archive {
            let shelf_items = items.to_vec();
            v.push(Item::action(t!("Rafa ekle"), icon(L::Inbox), act(me, move |_, _, cx| cx.emit(FolderEvent::AddToShelf(shelf_items.clone())))).hint(crate::keymap_editor::menu_keys("Ctrl+Shift+S", cx)));
        }
        if !in_archive && crate::ferry::running(cx) {
            v.push(Item::sub(t!("Ferry ile gönder"), icon(L::Send), crate::ferry::menu_items(items, cx)));
        }
        if !self.is_search() && !in_archive && crate::bulk_rename::can_bulk_rename(items) {
            let b = items.to_vec();
            v.push(Item::action(t!("Toplu yeniden adlandır…"), icon(L::PencilLine), act(me, move |_, _, cx| cx.emit(FolderEvent::BulkRename(b.clone())))).hint("F2"));
        }
        // "Move to a folder": the selection into one of this folder's own folders, or into a new one made for it, without opening
        // the folder or cutting and pasting. Only in a plain folder: search results come from many folders, and an FTP server or a
        // server's list of shares takes no move (as the other pane's move does not). A switch in Settings, off by default
        if mp.move_to && !in_archive && matches!(self.location(), Location::Path(_)) && !rf_win::ftp::is_ftp(dir) && rf_win::network::server_root(dir).is_none() {
            v.push(Item::sub(t!("Klasöre taşı"), icon(L::FolderInput), self.move_to_items(me, dir, items)));
        }
        if self.dual && !in_archive {
            let (c, m) = (items.to_vec(), items.to_vec());
            v.push(
                Item::action(t!("Diğer panele kopyala"), icon(L::CopyPlus), act(me, move |_, _, cx| cx.emit(FolderEvent::ToOtherPane(Transfer::Copy, c.clone()))))
                    .hint(crate::keymap_editor::menu_keys("Shift+F5", cx))
                    .side(L::MoveRight, t!("Diğer panele taşı"), false, act(me, move |_, _, cx| cx.emit(FolderEvent::ToOtherPane(Transfer::Move, m.clone())))),
            );
        }
        if single_dir && mp.terminal && can_open_terminal(&target_dir) {
            v.push(Item::Separator);
            let d = target_dir.clone();
            v.push(with_admin_terminal(
                Item::action(terminal_labels().0, icon(L::SquareTerminal), {
                    let d = d.clone();
                    move |_, _| open_terminal(d.clone())
                })
                .hint(crate::keymap_editor::menu_keys("Ctrl+Shift+`", cx)),
                &d,
            ));
        }
        if single_dir && can_open_terminal(&target_dir) {
            if let Some(row) = inalterm_row(&target_dir) {
                v.push(row);
            }
        }
        if self.home_target().is_some() {
            // Home's recent items: take one off this list (issue 2360). The file stays, and Windows' own recent items are left
            // alone; the item comes back when it is used again, as with "Clear" above the list.
            let gone: Vec<PathBuf> = items.to_vec();
            v.push(Item::action(t!("Son kullanılanlardan kaldır"), icon(L::ListX), move |_, cx| {
                let at = crate::places::now_ms_pub();
                crate::settings::update(cx, |s| {
                    for p in &gone {
                        if let Some(e) = s.recent_removed.iter_mut().find(|(q, _)| q == p) {
                            e.1 = at;
                        } else {
                            s.recent_removed.push((p.clone(), at));
                        }
                    }
                });
            }));
        }
        v.push(Item::Separator);
        v.push(Item::Sub { hint: (!full).then(|| "Shift".into()),
            mnemonic: None,
            label: t!("Diğer seçenekleri göster").into(),
            icon: icon(L::Ellipsis),
            items: Sub::Pending { key: "more", fallback: None },
            click: None,
        });
        if explorer_theme && mp.properties {
            v.push(Item::action(t!("Özellikler"), icon(L::Wrench), act(me, |v, _, cx| v.properties(cx))).hint(crate::keymap_editor::menu_keys("Alt+Enter", cx)));
        }
        let mut quick = self.quick_clipboard(me, true);
        // The Properties switch in Settings (issue 5140): the Explorer look has a row for it, the default look the wrench of the
        // quick bar, which stayed there with the switch off.
        quick.retain(|q| match q.icon {
            L::Wrench => !explorer_theme && mp.properties,
            L::Share2 => mp.share,
            L::ClipboardPaste => !explorer_theme,
            _ => true,
        });
        if in_archive {
            // (Windows' share sheet needs real files)
            quick.retain(|q| q.icon != L::Share2);
        }
        own_access_keys(&mut v);
        Menu { quick, items: v }
    }

    /// The rows of "Klasöre taşı": a new folder for the selection (made, filled and then named in the list, as "Seçimle klasör
    /// oluştur" does), any other folder (discussion 2799), then the folders the list shows here. From the loaded listing, so opening
    /// the menu reads nothing from the disk; the move itself goes through the Status Center (progress, the same-name question, Undo).
    fn move_to_items(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf]) -> Vec<Item> {
        let (sel, any) = (items.to_vec(), items.to_vec());
        let mut v = vec![
            Item::action(t!("Yeni klasör"), icon(L::FolderPlus), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx))),
            Item::action(t!("Klasör seç…"), icon(L::FolderSearch), move |_, cx| crate::status_center::move_pick(cx, any.clone())),
        ];
        let shown = self.visible.iter().map(|&ei| self.entry(ei)).filter(|e| e.is_dir()).map(|e| &*e.name);
        let targets = move_targets(shown, items);
        if !targets.is_empty() {
            v.push(Item::Separator);
        }
        let folder = MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true));
        for name in targets {
            let (sources, dest) = (items.to_vec(), dir.join(&name));
            v.push(Item::action(name, folder.clone(), move |_, cx| crate::status_center::transfer(cx, Transfer::Move, sources.clone(), dest.clone())));
        }
        v
    }

    fn background_menu(&self, me: &Me, dir: &std::path::Path, cx: &mut Context<Self>) -> Menu {
        let mode = self.view_mode;
        let sort = self.sort;
        let group = self.group;
        let mp = cx.global::<crate::settings::Settings>().menu.clone();
        let mut v: Vec<Item> = Vec::new();
        if mp.layout {
            v.push(Item::sub(t!("Sayfa düzeni"), icon(L::LayoutGrid), layout_items(me, mode, self.grid_style, cx)));
        }
        if mp.sort {
            let mut sort_menu = sort_items(me, sort, self.sort_offers(cx), self.property_sort_items(me, cx));
            if self.can_pin_folder_layout(cx) {
                sort_menu.push(Item::Separator);
                sort_menu.push(
                    Item::action(t!("Bu klasörün düzenini koru"), icon(L::Pin), act(me, |v, _, cx| v.toggle_pin_folder_layout(cx)))
                        .checked(self.is_folder_layout_pinned(cx)),
                );
            }
            v.push(Item::sub(t!("Sırala"), icon(L::ArrowUpDown), sort_menu));
        }
        if mp.group_by {
            let mut group_menu = group_items(me, group, self.items_have_paths());
            group_menu.extend(self.property_group_items(me, cx));
            if self.can_pin_folder_layout(cx) {
                group_menu.push(Item::Separator);
                group_menu.push(
                    Item::action(t!("Bu klasörün düzenini koru"), icon(L::Pin), act(me, |v, _, cx| v.toggle_pin_folder_layout(cx)))
                        .checked(self.is_folder_layout_pinned(cx)),
                );
            }
            v.push(Item::sub(t!("Gruplandır"), icon(L::ListTree), group_menu));
        }
        if mp.refresh {
            v.push(Item::action(t!("Yenile"), icon(L::RotateCw), act(me, |v, _, cx| v.refresh(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+R", cx)));
        }
        if cx.global::<crate::settings::Settings>().menu.select {
            v.push(Item::sub(t!("Seç"), icon(L::SquareCheck), select_items(me, !self.selected.is_empty(), self.is_compared(), cx)));
        }
        v.push(Item::Separator);
        // what Ctrl+Z and Ctrl+Y would do, when there is something (issue 55: Explorer's "Undo Delete")
        let (undo, redo) = crate::undo::next_labels();
        if undo.is_some() {
            v.push(Item::action(undo_text(undo), icon(L::Undo2), |_, cx| crate::undo::undo(cx)).hint(crate::keymap_editor::menu_keys("Ctrl+Z", cx)));
        }
        if redo.is_some() {
            v.push(Item::action(redo_text(redo), icon(L::Redo2), |_, cx| crate::undo::redo(cx)).hint(crate::keymap_editor::menu_keys("Ctrl+Y", cx)));
        }
        let shares = self.lists_shares();
        if !shares {
            let fallback = Rc::new(own_new_items(me));
            v.push(Item::Sub { hint: None, mnemonic: None, label: t!("Yeni").into(), icon: icon(L::CirclePlus), items: Sub::Pending { key: "new", fallback: Some(fallback) }, click: None });
        }
        // (the archive's top level is the archive FILE, which exists: only a real folder is not inside one, issue 447)
        let in_archive = crate::archive_view::split(dir).is_some() && !dir.is_dir();
        if !in_archive && !shares {
            v.push(Item::action(t!("Kısayol yapıştır"), icon(L::ClipboardPaste), act(me, |v, w, cx| v.paste_shortcuts(w, cx))).enabled(rf_win::clipboard::has_files()));
        }
        // HyperDownload installed: a link downloaded into this folder (it was only in the command palette)
        if !in_archive && !shares && !rf_win::ftp::is_remote(dir) && crate::addons::installed(crate::hyperdownload::ID).is_some() {
            v.push(Item::action(t!("Bağlantıdan indir…"), icon(L::Download), act(me, |v, w, cx| v.download_from_link(w, cx))));
        }
        // the other pane to this folder (issue 2881); a folder's own menu has "Open in other pane" for the folder clicked
        if self.dual {
            let here = self.location().clone();
            v.push(Item::action(t!("Klasörü diğer panelde göster"), icon(L::Columns2), act(me, move |_, _, cx| cx.emit(FolderEvent::OpenInOtherPane(here.clone())))));
        }
        let d = dir.to_path_buf();
        // (the switches that take these out of an item's menu take them out of the empty space's too)
        if mp.pin {
            v.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(me, move |v, _, cx| v.pin(d.clone(), cx))));
        }
        if mp.copy_path {
            v.push(Item::action(t!("Yolu kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_path(cx))));
            if mp.copy_name {
                let folder = dir.to_path_buf();
                v.push(Item::action(t!("Adı kopyala"), icon(L::TextCursorInput), move |_, cx| crate::ops::copy_folder_name(&folder, cx)));
            }
        }
        #[cfg(windows)]
        if mp.open_in_bridge && let Some(exe) = BRIDGE.get()
            && let Some(folder) = bridge_folder(self.location(), |letter| self.has_local_drive(letter, cx))
        {
            v.push(bridge_row(me, exe, folder.clone()));
        }
        if mp.disk_usage && !shares && !self.is_search() && !crate::archive_view::is_browsable_path(dir) && !rf_win::ftp::is_remote(dir) {
            let d = dir.to_path_buf();
            v.push(Item::action(t!("Disk kullanımını göster"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
        if !in_archive && !shares && !self.is_search() && scans_with_rustytree(dir, cx) {
            v.push(rustytree_row(dir));
        }
        let show_hidden = self.filter.show_hidden;
        if mp.show_hidden {
            v.push(Item::action(t!("Gizli öğeleri göster"), icon(L::Eye), act(me, |v, _, cx| v.toggle_hidden(cx))).checked(show_hidden).hint(crate::keymap_editor::menu_keys("Ctrl+H", cx)));
        }
        v.push(Item::Separator);
        // (the switch under Settings › Context menu takes it out of the background's menu too, issue 2335; the tab's menu keeps it)
        if mp.terminal && can_open_terminal(dir) {
            let d = dir.to_path_buf();
            v.push(with_admin_terminal(
                Item::action(terminal_labels().0, icon(L::SquareTerminal), {
                    let d = d.clone();
                    move |_, _| open_terminal(d.clone())
                })
                .hint(crate::keymap_editor::menu_keys("Ctrl+Shift+`", cx)),
                &d,
            ));
            if let Some(row) = inalterm_row(dir) {
                v.push(row);
            }
        }
        // the folder organizer: only where the folder has rules
        if !self.is_search() && crate::organizer::has_rules_for(dir, cx) {
            let d = dir.to_path_buf();
            v.push(Item::action(t!("Klasörü düzenle"), icon(L::WandSparkles), move |w, cx| crate::organizer::organize_folder(d.clone(), w, cx)));
        }
        // Git (Files: initialize / clone from the folder background)
        if !self.is_search() && !shares && !crate::archive_view::is_browsable_path(dir) && mp.git_menu {
            let mut git_items = Vec::new();
            // (inside a repository there is nothing to start and nothing to clone into: issue 1923 found "Clone repository" offered
            // in a folder that is already one; the submenu then only shows when it has something to offer)
            if self.git.is_none() {
                let (m, d) = (me.clone(), dir.to_path_buf());
                git_items.push(Item::action(t!("Git deposu başlat"), icon(L::GitBranchPlus), move |_, cx| crate::git_ui::init_repo(m.clone(), d.clone(), cx)));
                let (m, d) = (me.clone(), dir.to_path_buf());
                git_items.push(Item::action(t!("Depoyu klonla…"), icon(L::GitFork), move |w, cx| crate::git_ui::clone_dialog(m.clone(), d.clone(), w, cx)));
            }
            if !git_items.is_empty() {
                v.push(Item::sub("Git", icon(L::GitBranch), git_items));
            }
        }
        v.push(Item::Separator);
        v.push(Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None });
        own_access_keys(&mut v);
        let mut quick = self.quick_clipboard(me, false);
        // (the same Properties and Share switches as in the menu of an item, issues 5140 and 9418)
        quick.retain(|q| (q.icon != L::Wrench || mp.properties) && (q.icon != L::Share2 || mp.share));
        Menu { quick, items: v }
    }

    /// F2 from the menu: bulk rename for several items, inline for one.
    pub(crate) fn rename_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // (Home's recent item has no row to rename in: the rename dialog)
        if self.selection_paths().len() > 1 || self.home_target().is_some() {
            cx.emit(FolderEvent::BulkRename(self.selection_paths()));
        } else {
            self.begin_rename(window, cx);
        }
    }

    /// Windows' share sheet for the selection, over this window (`rf_win::share`: the context menu's verb failed, issue 48).
    pub(crate) fn share(&self, window: &Window, cx: &mut App) {
        crate::share::open(crate::look::window::hwnd_of(window), self.selection_paths(), cx);
    }

    /// Properties of the current folder (background menu).
    pub(crate) fn folder_properties(&self, cx: &mut App) {
        let Some(dir) = self.current_dir() else { return };
        crate::properties_view::open(vec![dir], self.images.clone(), cx);
    }
}

/// The "Open in Terminal" row with "as administrator" as its side button, not a row of its own. Linux has no administrator
/// terminal to open (`rf_linux::shell::open_terminal_admin` fails), so there the row stands alone.
fn with_admin_terminal(row: Item, dir: &std::path::Path) -> Item {
    if cfg!(target_os = "linux") {
        return row;
    }
    let d = dir.to_path_buf();
    row.side(L::ShieldCheck, terminal_labels().1, true, move |_, _| open_terminal_admin(d.clone()))
}

/// The terminal rows of a menu for `dir`: "Open in terminal" (named for the terminal chosen) with "as administrator" as its side
/// button, and inalterm's own row where `inalterm_row` wants it. For the menus that are not the file list's (the sidebar), which
/// had two rows of their own, always named for Windows Terminal (the user, 2026-12-23).
pub(crate) fn terminal_rows(dir: &std::path::Path) -> Vec<Item> {
    let d = dir.to_path_buf();
    let mut rows = vec![with_admin_terminal(Item::action(terminal_labels().0, icon(L::SquareTerminal), move |_, _| open_terminal(d.clone())), dir)];
    rows.extend(inalterm_row(dir));
    rows
}

/// The "Open in inalterm" row beside the terminal's own, with its administrator button: only while inalterm is installed and is NOT
/// the terminal chosen. When it is, the terminal row itself is inalterm's (`terminal_labels`) and a second one showed the same row
/// twice (the user, 2026-12-23); and the row had no way to start inalterm as administrator.
fn inalterm_row(dir: &std::path::Path) -> Option<Item> {
    if !inalterm_row_wanted(crate::addons::installed(INALTERM).is_some(), rf_win::shell::is_inalterm_selected()) {
        return None;
    }
    let (d, a) = (dir.to_path_buf(), dir.to_path_buf());
    Some(
        Item::action(t!("inalterm'de aç"), icon(L::SquareTerminal), move |_, _| open_in_inalterm(d.clone()))
            .side(L::ShieldCheck, t!("inalterm'de yönetici olarak aç"), true, move |_, _| open_in_inalterm_admin(a.clone())),
    )
}

/// Whether the menus get a row of inalterm's own next to the terminal row (see `inalterm_row`).
fn inalterm_row_wanted(installed: bool, chosen_terminal: bool) -> bool {
    installed && !chosen_terminal
}

/// The terminal rows' names: "Open in inalterm" while inalterm is rustyfiles' terminal (it replaces Windows Terminal's own row in
/// the menus, user 2026-12-23), else "Open in terminal". (open, as administrator)
pub(crate) fn terminal_labels() -> (&'static str, &'static str) {
    #[cfg(windows)]
    if rf_win::shell::is_inalterm_selected() {
        return (t!("inalterm'de aç"), t!("inalterm'de yönetici olarak aç"));
    }
    (t!("Terminalde aç"), t!("Terminalde yönetici olarak aç"))
}

/// "Geri al: Silme", or plain "Geri al" when there is nothing to undo.
/// Moves the rows added since `from` up to row `to`, and `to` past them.
///
/// WHY (issue 310): the commands of the file's own type (Install, Mount, Extract, Run as administrator) are what a right click on
/// such a file is usually for, and they sat in the second and third blocks, below Copy path and Compress.
fn raise(v: &mut Vec<Item>, from: usize, to: &mut usize) {
    let moved: Vec<Item> = v.drain(from..).collect();
    let n = moved.len();
    v.splice(*to..*to, moved);
    *to += n;
}

fn undo_text(what: Option<&str>) -> String {
    match what {
        Some(w) => format!("{}: {w}", t!("Geri al")),
        None => t!("Geri al").to_string(),
    }
}

fn redo_text(what: Option<&str>) -> String {
    match what {
        Some(w) => format!("{}: {w}", t!("Yinele")),
        None => t!("Yinele").to_string(),
    }
}

fn layout_items(me: &Me, mode: ViewMode, style: crate::folder_view::GridStyle, cx: &App) -> Vec<Item> {
    use crate::folder_view::GridStyle;
    let layout = |label: &str, l: L, m: ViewMode, st: GridStyle, hint: &'static str| {
        let on = mode == m && (m != ViewMode::Grid || style == st);
        Item::action(label.to_string(), icon(l), act(me, move |v, _, cx| v.set_layout(m, st, cx))).checked(on).hint(crate::keymap_editor::menu_keys(hint, cx))
    };
    vec![
        layout(t!("Ayrıntılar"), L::List, ViewMode::Details, GridStyle::Tiles, "Ctrl+Shift+1"),
        layout(t!("Liste"), L::TextAlignJustify, ViewMode::Grid, GridStyle::List, "Ctrl+Shift+5"),
        layout(t!("Kartlar"), L::LayoutList, ViewMode::Grid, GridStyle::Cards, "Ctrl+Shift+4"),
        layout(t!("Izgara"), L::LayoutGrid, ViewMode::Grid, GridStyle::Tiles, "Ctrl+Shift+2"),
        // (Photos after the grid and Columns last, the order Ctrl+wheel goes through them, issue 1710)
        layout(t!("Fotoğraflar"), L::Images, ViewMode::Grid, GridStyle::Photos, "Ctrl+Shift+6"),
        layout(t!("Sütunlar"), L::Columns3, ViewMode::Columns, GridStyle::Tiles, "Ctrl+Shift+3"),
    ]
}

fn sort_items(me: &Me, sort: rf_core::SortSpec, offers: crate::folder_view::sort_ext::SortOffers, props: (Vec<Item>, bool)) -> Vec<Item> {
    let (prop_items, by_prop) = props;
    let by = |label: &str, k: SortKey| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let s = v.sort.with_key(k);
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.key == k && !by_prop)
    };
    let dir_item = |label: &str, d: SortDir| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let mut s = v.sort;
            s.dir = d;
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.dir == d)
    };
    let mut v = vec![
        by(t!("Ad"), SortKey::Name),
        by(t!("Değiştirme tarihi"), SortKey::Modified),
        by(t!("Oluşturma tarihi"), SortKey::Created),
        by(t!("Tür"), SortKey::Type),
        by(t!("Boyut"), SortKey::Size),
    ];
    // the keys that need more than the entry: tag, the folder (results from several folders), sync state
    if offers.tag {
        v.push(by(t!("Etiket"), SortKey::Tag));
    }
    if offers.path {
        v.push(by(t!("Konum"), SortKey::Path));
    }
    if offers.sync {
        v.push(by(t!("Eşitleme durumu"), SortKey::Sync));
    }
    // properties (Date taken, the folder's property columns): in every layout, not only from a Details column's header
    v.extend(prop_items);
    v.push(Item::Separator);
    v.push(dir_item(t!("Artan"), SortDir::Asc));
    v.push(dir_item(t!("Azalan"), SortDir::Desc));
    v
}

/// Folders first / files first / mixed (Files' three radio items under Sort and Group).
fn order_items(me: &Me, sort: rf_core::SortSpec) -> Vec<Item> {
    let order = |label: &str, dirs: bool, files: bool| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let mut s = v.sort;
            s.dirs_first = dirs;
            s.files_first = files;
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.dirs_first == dirs && (dirs || sort.files_first == files))
    };
    vec![
        order(t!("Önce klasörleri sırala"), true, false),
        order(t!("Önce dosyaları sırala"), false, true),
        order(t!("Dosyaları ve klasörleri birlikte sırala"), false, false),
    ]
}

/// Which fixed group keys the Group menu offers. Tag and Folder need file-system paths, so a shell folder without paths (a connected
/// phone, Network; issue 1084) leaves them out unless one is already active and needs to show its check mark.
fn group_keys(group: GroupBy, has_paths: bool) -> Vec<GroupBy> {
    let mut v = vec![
        GroupBy::None,
        GroupBy::Name,
        GroupBy::Type,
        GroupBy::Modified,
        GroupBy::Year,
        GroupBy::Month,
        GroupBy::Day,
        GroupBy::Created,
        GroupBy::Size,
    ];
    if has_paths || group == GroupBy::Tag {
        v.push(GroupBy::Tag);
    }
    if has_paths || group == GroupBy::Folder {
        v.push(GroupBy::Folder);
    }
    v
}

fn group_items(me: &Me, group: GroupBy, has_paths: bool) -> Vec<Item> {
    let label_of = |g: GroupBy| match g {
        GroupBy::None => t!("Yok"),
        GroupBy::Name => t!("Ad"),
        GroupBy::Type => t!("Tür"),
        GroupBy::Modified => t!("Değiştirme tarihi"),
        GroupBy::Year => t!("Yıl"),
        GroupBy::Month => t!("Ay"),
        GroupBy::Day => t!("Gün"),
        GroupBy::Created => t!("Oluşturma tarihi"),
        GroupBy::Size => t!("Boyut"),
        GroupBy::Tag => t!("Etiket"),
        GroupBy::Folder | GroupBy::Property => t!("Klasör"),
    };
    group_keys(group, has_paths)
        .into_iter()
        .map(|g| Item::action(label_of(g).to_string(), MenuIcon::None, act(me, move |v, _, cx| v.set_group(g, cx))).checked(group == g))
        .collect()
}

/// Drop-down menus of the command bar.
pub enum BarMenu {
    New,
    Sort,
    /// The "…" button: undo and redo, the selection commands, the folder's properties, Settings (issue 55: as Explorer's "See more"
    /// menu has them). First the commands the bar had no room for.
    More(Vec<Item>),
    /// Layout + view toggles; the live workspace handle backs the flyout so toggling dual pane keeps it working.
    View { workspace: WeakEntity<crate::workspace::Workspace>, dual: bool, can_split: bool, shelf: bool },
    /// The optional Compress button: the "Sıkıştır" submenu for the selection (discussion 677).
    Compress,
    /// The optional Extract button: the "Çıkar" submenu for the selected archives (discussion 677).
    Extract,
    /// The optional Ferry button: the "Ferry ile gönder" submenu for the selection, the devices nearby in one click.
    Ferry,
}

impl FolderView {
    pub fn show_bar_menu(&mut self, which: BarMenu, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let explorer_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let new_menu = matches!(&which, BarMenu::New);
        let sort_menu = matches!(&which, BarMenu::Sort);
        let layout_menu = matches!(&which, BarMenu::View { .. });
        let original_icons = explorer_theme && (new_menu || sort_menu || layout_menu);
        let context_style = matches!(&which, BarMenu::More(_)) || original_icons;
        let items = match which {
            BarMenu::New if self.location().cloud_address().is_some() => vec![own_new_folder(&me), own_new_text(&me)],
            BarMenu::New => {
                let Some(dir) = self.current_dir() else { return };
                let menu = Menu { quick: Vec::new(), items: own_new_items(&me) };
                let view = if original_icons {
                    fluent_menu::show_context_original_icons(menu, pos, window, cx)
                } else {
                    fluent_menu::show_context(menu, pos, window, cx)
                };
                // the shell's templates (Word, Excel…) join as soon as the shell answers
                let (tx, rx) = oneshot::channel();
                rf_win::sta::run_menu(move |owner| {
                    let _ = tx.send(rf_win::ctxmenu::build(owner, &ShellTarget::Background(dir), false).ok());
                });
                let weak = view.downgrade();
                cx.spawn(async move |_, cx| {
                    let Ok(Some((session, shell))) = rx.await else { return };
                    let _ = cx.update(|cx| {
                        if let (_, _, Pending::Ready(items)) = split_shell_items(&me, session, shell, true, &[], cx) {
                            if let Some(m) = weak.upgrade() {
                                m.update(cx, |m, cx| m.set_root((*items).clone(), cx));
                            }
                        }
                    });
                })
                .detach();
                return;
            }
            BarMenu::Compress => {
                let sel = self.selection_paths();
                if sel.is_empty() {
                    return;
                }
                compress_menu(&sel)
            }
            BarMenu::Extract => {
                // inside an archive: the archive that is open (its members are not files to extract one by one)
                if let Some(archive) = self.location().path().and_then(crate::archive_view::open_archive_by_name) {
                    extract_menu(&[archive])
                } else {
                    let sel = self.selection_paths();
                    if sel.is_empty() || !sel.iter().all(|p| rf_archive::is_supported(p)) {
                        return;
                    }
                    extract_menu(&sel)
                }
            }
            BarMenu::Ferry => {
                let sel = self.selection_paths();
                // (members of an archive have no file of their own to send, as in the right-click menu)
                if sel.is_empty() || sel.iter().any(|p| crate::archive_view::split(p).is_some() && !p.exists()) {
                    return;
                }
                crate::ferry::menu_items(&sel, cx)
            }
            BarMenu::More(no_room) => {
                // (what it holds: `MORE_KEYS`, less what `more_left_out` takes away)
                let (undo, redo) = crate::undo::next_labels();
                let none = self.selected.is_empty();
                // A command that stands on the toolbar as a button of its own is not asked for here a second time (issue 402), as
                // Explorer's "See more" has only what its bar has no room for. (The bar hidden: all of them.)
                let st = cx.global::<crate::settings::Settings>();
                let left_out = |key: &str| more_left_out(st, key);
                let keyed: Vec<(&str, Item)> = vec![
                    ("undo", Item::action(
                        undo_text(undo),
                        icon(L::Undo2),
                        move |_, cx| crate::undo::undo(cx),
                    )
                    .hint(crate::keymap_editor::menu_keys("Ctrl+Z", cx))
                    .enabled(undo.is_some())),
                    ("redo", Item::action(
                        redo_text(redo),
                        icon(L::Redo2),
                        move |_, cx| crate::undo::redo(cx),
                    )
                    .hint(crate::keymap_editor::menu_keys("Ctrl+Y", cx))
                    .enabled(redo.is_some())),
                    ("", Item::Separator),
                    ("selectall", Item::action(
                        t!("Tümünü seç"),
                        icon(L::SquareCheck),
                        act(&me, |v, _, cx| v.select_all_items(cx)),
                    )
                    .hint(crate::keymap_editor::menu_keys("Ctrl+A", cx))),
                    ("selectnone", Item::action(
                        t!("Hiçbirini seçme"),
                        icon(L::Square),
                        act(&me, |v, _, cx| v.select_no_items(cx)),
                    )
                    .enabled(!none)),
                    ("invertsel", Item::action(
                        t!("Seçimi tersine çevir"),
                        icon(L::ArrowLeftRight),
                        act(&me, |v, _, cx| v.invert_selected_items(cx)),
                    )),
                    // (discussion 1419: the right-click menu's "Select same type" here too, and on the bar when asked for)
                    ("selectsame", Item::action(
                        t!("Aynı türdekileri seç"),
                        icon(L::Files),
                        act(&me, |v, _, cx| v.select_same_type(cx)),
                    )
                    .hint(crate::keymap_editor::given_keys("SelectSameType", cx))
                    .enabled(!none)),
                    ("", Item::Separator),
                    ("props", Item::action(
                        t!("Özellikler"),
                        icon(L::Wrench),
                        act(&me, |v, _, cx| v.folder_properties(cx)),
                    )),
                    ("settings", Item::action(
                        t!("Ayarlar"),
                        icon(L::Settings),
                        |w, cx| w.dispatch_action(Box::new(crate::actions::GoSettings), cx),
                    )
                    .hint(crate::keymap_editor::menu_keys("Ctrl+,", cx))),
                    // (closing the window leaves rustyfiles running with background mode or the Dock: issue 410)
                    (MORE_EXIT, Item::action(t!("Çıkış"), icon(L::LogOut), |_, cx| cx.defer(crate::background::quit_all))),
                ];
                // (the button switched off, or a page that is no folder: it stands there only for what the bar has no room for)
                let own = self.location().path().is_some() && !st.toolbar_hidden.iter().any(|h| h == "more");
                let mut v = no_room;
                v.push(Item::Separator);
                v.extend(keyed.into_iter().filter(|(k, _)| own && (k.is_empty() || !left_out(k))).map(|(_, it)| it));
                crate::fluent_menu::without_stray_separators(v)
            }
            BarMenu::Sort => {
                // Files' layout: Sort ▸ / Group ▸, then the folder/file order; these apply to
                // this folder only (each folder remembers its own) unless "sync" is on
                let mut v = vec![
                    Item::sub(t!("Sırala"), icon(L::ArrowUpDown), sort_items(&me, self.sort, self.sort_offers(cx), self.property_sort_items(&me, cx))),
                    Item::sub(t!("Gruplandır"), icon(L::ListTree), {
                        // (the chosen property columns follow the fixed keys; none chosen: nothing is added)
                        let mut g = group_items(&me, self.group, self.items_have_paths());
                        g.extend(self.property_group_items(&me, cx));
                        g
                    }),
                    Item::Separator,
                ];
                v.extend(order_items(&me, self.sort));
                // the "Recent changes heatmap": every item's box tinted by how lately it changed (as One Commander has it); for
                // every folder, as the alternating rows are
                v.push(Item::Separator);
                v.push(
                    Item::action(t!("Son değişiklikler ısı haritası"), icon(L::CalendarClock), |_, cx| crate::settings::update(cx, |s| s.heatmap = !s.heatmap))
                        .checked(cx.global::<crate::settings::Settings>().heatmap),
                );
                if !cx.global::<crate::settings::Settings>().sync_layout && matches!(self.location(), Location::Path(_) | Location::Shell { .. }) {
                    v.push(Item::Separator);
                    v.push(Item::action(t!("Tüm klasörler için varsayılan yap"), icon(L::CopyCheck), act(&me, |v, _, cx| v.make_layout_default(cx))));
                    // this folder's layout and columns as the default its subfolders open with
                    // (issue 3590); the remove is offered only where this folder has a default of its own
                    v.push(Item::action(t!("Alt klasörler için varsayılan yap"), icon(L::FolderTree), act(&me, |v, _, cx| v.make_folder_default(cx))));
                    if let Some(p) = self.location().path() {
                        if crate::layouts::own_default(p, cx).is_some() {
                            v.push(Item::action(t!("Varsayılanı alt klasörlerde kullan"), icon(L::CopyCheck), act(&me, |v, window, cx| v.reset_subfolder_layouts(window, cx))));
                            v.push(Item::action(t!("Klasör varsayılanını kaldır"), icon(L::FolderX), act(&me, |v, _, cx| v.remove_folder_default(cx))));
                        }
                    }
                } else if self.can_pin_folder_layout(cx) {
                    v.push(Item::Separator);
                    v.push(
                        Item::action(t!("Bu klasörün düzenini koru"), icon(L::Pin), act(&me, |v, _, cx| v.toggle_pin_folder_layout(cx)))
                            .checked(self.is_folder_layout_pinned(cx)),
                    );
                }
                v
            }
            BarMenu::View { workspace, .. } if !crate::fluent_menu::in_window_menus() => {
                // Files' layout flyout (tiles, size slider, switches)
                // opened after this update: its first frame reads the live workspace
                window.defer(cx, move |window, cx| crate::layout_panel::open(workspace, pos, window, cx));
                return;
            }
            BarMenu::View { dual, can_split, shelf, .. } => {
                let mut v = layout_items(&me, self.view_mode, self.grid_style, cx);
                v.push(Item::Separator);
                // (an item pinned to the command bar is left out here, so it is not offered twice: discussion 2971)
                let pinned = {
                    let st = cx.global::<crate::settings::Settings>();
                    |key: &str| crate::toolbar_layout::view_item_pinned(st.show_toolbar, &st.toolbar_extra, key)
                };
                if !pinned("hidden") {
                    v.push(
                        Item::action(t!("Gizli öğeleri göster"), icon(L::Eye), act(&me, |v, _, cx| v.toggle_hidden(cx)))
                            .checked(self.filter.show_hidden)
                            .hint(crate::keymap_editor::menu_keys("Ctrl+H", cx)),
                    );
                }
                if !pinned("dual") {
                    v.push(
                        Item::action(t!("Çift panel"), icon(L::Columns2), |w, cx| w.dispatch_action(Box::new(crate::actions::ToggleDualPane), cx))
                            .checked(dual)
                            .enabled(can_split)
                            .hint("Ctrl+Shift+D"),
                    );
                }
                if dual {
                    v.push(
                        Item::action(t!("Panelleri karşılaştır"), icon(L::GitCompareArrows), |w, cx| w.dispatch_action(Box::new(crate::actions::ComparePanes), cx))
                            .checked(self.is_compared())
                            .hint("Shift+F2"),
                    );
                }
                if !pinned("shelf") {
                    v.push(Item::action(t!("Raf"), icon(L::Inbox), |w, cx| w.dispatch_action(Box::new(crate::actions::ToggleShelf), cx)).checked(shelf));
                }
                v
            }
        };
        if context_style {
            let menu = Menu { quick: Vec::new(), items };
            if original_icons {
                fluent_menu::show_context_original_icons(menu, pos, window, cx);
            } else {
                fluent_menu::show_context(menu, pos, window, cx);
            }
        } else {
            fluent_menu::show(Menu { quick: Vec::new(), items }, pos, window, cx);
        }
    }
}

fn own_new_items(me: &Me) -> Vec<Item> {
    vec![own_new_folder(me), own_new_many(me), own_new_text(me)]
}

/// Folders from a list of names, one per line (issue 2428).
fn own_new_many(me: &Me) -> Item {
    Item::action(t!("Listeden klasörler…"), icon(L::FolderPlus), act(me, |v, w, cx| v.create_many_folders(w, cx)))
}

fn own_new_folder(me: &Me) -> Item {
    Item::action(t!("Klasör"), MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true)), act(me, |v, w, cx| v.create_new(true, w, cx)))
        .hint("Ctrl+Shift+N")
}

fn own_new_text(me: &Me) -> Item {
    Item::action(t!("Metin belgesi"), icon(L::FileText), act(me, |v, w, cx| v.create_new(false, w, cx)))
}

/// The order of the New menu: Folder and Shortcut first, a line, then every kind of file by its name, A to Z, ours (Text document)
/// among them. The shell lists its templates by their extension (.bmp, .cdr ... .txt, .zip), which reads as no order at all (issue
/// 369). `labels` are the shell templates' names; the answer is where each goes, with `None` for Text document's place.
fn new_menu_order(labels: &[&str], text_label: &str) -> Vec<Option<usize>> {
    let mut order: Vec<Option<usize>> = (0..labels.len()).map(Some).chain(std::iter::once(None)).collect();
    let name = |o: &Option<usize>| o.map_or(text_label, |i| labels[i]);
    order.sort_by(|a, b| rf_core::sort::natural_cmp(&name(a).to_lowercase(), &name(b).to_lowercase()));
    order
}

/// The most folders "Klasöre taşı" lists. A folder with thousands of folders in it (a node_modules) made a menu that took long to
/// open and was no way to find one anyway; the list is in name order, so the ones left out are at its end.
const MOVE_TO_MAX: usize = 300;

/// The folders "Klasöre taşı" offers: `shown` are the names of the folders the list shows, and the selected items are left out (a
/// folder cannot be moved into itself; Windows' names ignore case). In name order, as the New menu sorts (numbers by their value,
/// case ignored), at most [`MOVE_TO_MAX`].
fn move_targets<'a>(shown: impl Iterator<Item = &'a str>, selected: &[PathBuf]) -> Vec<String> {
    let picked: std::collections::HashSet<String> = selected.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase()).collect();
    let mut names: Vec<(String, &str)> = shown.map(|n| (n.to_lowercase(), n)).filter(|(low, _)| !picked.contains(low)).collect();
    names.sort_by(|a, b| rf_core::sort::natural_cmp(&a.0, &b.0));
    names.into_iter().take(MOVE_TO_MAX).map(|(_, n)| n.to_string()).collect()
}

/// "Seç": select all, select none, invert (the same commands as the toolbar's "..." menu); `has_selection` enables "Hiçbirini seçme".
/// In a compared pane (`compared`, Shift+F2) also "Farklı olanları seç".
fn select_items(me: &Me, has_selection: bool, compared: bool, cx: &App) -> Vec<Item> {
    let mut v = vec![
        Item::action(t!("Tümünü seç"), icon(L::SquareCheck), act(me, |v, _, cx| v.select_all_items(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+A", cx)),
        Item::action(t!("Hiçbirini seçme"), icon(L::Square), act(me, |v, _, cx| v.select_no_items(cx))).enabled(has_selection),
        Item::action(t!("Seçimi tersine çevir"), icon(L::ArrowLeftRight), act(me, |v, _, cx| v.invert_selected_items(cx))),
        // (discussion 906)
        Item::action(t!("Aynı türdekileri seç"), icon(L::Files), act(me, |v, _, cx| v.select_same_type(cx))).hint(crate::keymap_editor::given_keys("SelectSameType", cx)).enabled(has_selection),
        // (issue 2034)
        Item::action(t!("Aynı karakterle başlayanları seç"), icon(L::CaseSensitive), act(me, |v, _, cx| v.select_same_start(cx))).hint(crate::keymap_editor::given_keys("SelectSameStart", cx)).enabled(has_selection),
    ];
    if compared {
        v.push(Item::action(t!("Farklı olanları seç"), icon(L::ListChecks), act(me, |v, _, cx| v.select_compare_differences(cx))));
    }
    v
}

fn tag_items(me: &Me, items: &[PathBuf], cx: &App) -> Vec<Item> {
    let store = &cx.global::<crate::tags::Tags>().0;
    // one lookup per selected path, counted per tag, instead of re-keying every path for every tag
    let mut counts = vec![0usize; store.defs.len()];
    if !store.defs.is_empty() {
        let mut at: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
        for (i, d) in store.defs.iter().enumerate() {
            at.entry(d.id).or_default().push(i);
        }
        for (done, p) in items.iter().enumerate() {
            let tags = store.tags_of(p);
            for (i, id) in tags.iter().enumerate() {
                if !tags[..i].contains(id)
                    && let Some(rows) = at.get(id)
                {
                    for &d in rows {
                        counts[d] += 1;
                    }
                }
            }
            // every row is already known unchecked, as the old per-tag `all` would have stopped
            if counts.iter().all(|&c| c <= done) {
                break;
            }
        }
    }
    let shared: Rc<[PathBuf]> = Rc::from(items);
    store
        .defs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let all = counts[i] == items.len();
            let (paths, id) = (shared.clone(), d.id);
            let color = crate::tags::color(d.color);
            Item::action(crate::i18n::td(&d.name), MenuIcon::Dot(color), act(me, move |_, _, cx| {
                crate::tags::update(cx, |t| t.toggle(&paths, id));
                cx.notify();
            }))
            .checked(all)
        })
        .collect()
}

/// Default archive name for `items`: the item's name (one) or the folder's name (several).
fn archive_stem(items: &[PathBuf]) -> Option<(PathBuf, String)> {
    let first = items.first()?;
    let dir = first.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let stem = if items.len() == 1 {
        if first.is_dir() {
            first.file_name().map(|s| s.to_string_lossy().into_owned())
        } else {
            first.file_stem().map(|s| s.to_string_lossy().into_owned())
        }
        .unwrap_or_else(|| t!("Arşiv").into())
    } else if dir.file_name().is_none() {
        // a drive or filesystem root has no folder name to borrow: "A:" is not a file name, and the
        // archive came out as a bare ".zip" (issue 5380), so it takes the same fallback as one item
        t!("Arşiv").into()
    } else {
        rf_core::history::display_name(&dir)
    };
    Some((dir, stem))
}

/// The "Dönüştür" submenu's rows for `items`, or None when the converter has nothing for them. One kind of file at a time, in this
/// order: pictures (and one PDF of them), archives, text and documents, PDF pages, tables, audio, video. The right-click menu and
/// the convert ring (`convert_ring`) both take their rows from here.
pub(crate) fn convert_rows(items: &[PathBuf]) -> Option<Vec<Item>> {
    let exts = rf_convert::distinct_exts(items);
    let targets = convert_targets(&exts);
    if !targets.is_empty() {
        let mut rows = convert_menu(items, &targets);
        // (pictures can also be one PDF: the rows go above the "Shift+click" hint)
        let at = rows.len().saturating_sub(2);
        rows.splice(at..at, picture_pdf_rows(items));
        return Some(rows);
    }
    let archive_targets = archive_convert_targets(items);
    if !archive_targets.is_empty() {
        // archives: into another archive format, each beside itself (the converter's step 1e)
        return Some(archive_convert_menu(items, &archive_targets));
    }
    // text files: plain text, Markdown and HTML into one another; documents: Markdown, HTML and text into PDF and DOCX; DOCX, EPUB
    // and ODT into text
    let text_targets = text_convert_targets(&exts);
    let doc_targets = crate::convert_documents::doc_targets(&exts);
    if !text_targets.is_empty() || !doc_targets.is_empty() {
        let mut rows = if text_targets.is_empty() { Vec::new() } else { text_convert_menu(items, &text_targets) };
        // (what the text rows already offer is not offered twice)
        let rest: Vec<rf_convert::DocFormat> =
            doc_targets.into_iter().filter(|f| text_targets.is_empty() || matches!(f, rf_convert::DocFormat::Pdf | rf_convert::DocFormat::Docx)).collect();
        rows.extend(document_menu(items, &rest));
        return Some(rows);
    }
    if crate::convert_documents::all_pdf(&exts) {
        return Some(pdf_pages_menu(items));
    }
    // tables and data: CSV, XLSX, ODS, JSON... into one another, or into an HTML or a Markdown table
    let table_targets = table_convert_targets(&exts);
    if !table_targets.is_empty() {
        return Some(table_convert_menu(items, &table_targets));
    }
    // audio files: into one another (MP3, AAC, FLAC, WAV)
    let audio_targets = audio_convert_targets(&exts);
    if !audio_targets.is_empty() {
        return Some(audio_convert_menu(items, &audio_targets));
    }
    // videos: into MP4, the sound alone, a GIF or a picture of one frame (Windows' Media Foundation, in a helper process)
    let video_targets = crate::convert_video::targets(&exts);
    (!video_targets.is_empty()).then(|| crate::convert_video::menu(items, &video_targets))
}

/// The picture formats the selection `items` can be converted to; empty when one of them is no picture the converter takes.
/// Told by the names alone (no disk is asked while the menu is built): a folder named like a picture fails in the work, by name.
fn convert_targets(exts: &[String]) -> Vec<rf_convert::PictureFormat> {
    rf_convert::picture_targets(exts.iter().map(String::as_str))
}

/// The "Resimleri dönüştür" submenu's rows for `folders`: every picture format, since what is in them is read only when one is
/// chosen. None for a folder that has no path of its own (on a phone, on an FTP server).
fn folder_convert_rows(folders: &[PathBuf]) -> Option<Vec<Item>> {
    if folders.is_empty() || !folders.iter().all(|p| p.is_absolute() && !rf_win::ftp::is_remote(p)) {
        return None;
    }
    let mut rows = picture_format_rows(folders, &rf_convert::PictureFormat::ALL);
    rows.extend(options_hint());
    Some(rows)
}

/// The archive formats a selection of archives can be turned into: zip, 7z and tar.zst, less the one every item already is. Empty
/// when an item is no archive rustyfiles reads (told by the name, as for pictures).
fn archive_convert_targets(items: &[PathBuf]) -> Vec<rf_archive::Format> {
    use rf_archive::Format;
    if items.is_empty() || !items.iter().all(|p| crate::archive_view::is_browsable(p)) {
        return Vec::new();
    }
    let is = |p: &PathBuf, f: Format| {
        let ext = f.extension().as_bytes();
        p.file_name().is_some_and(|n| {
            let name = n.as_encoded_bytes();
            name.len() > ext.len() && name[name.len() - ext.len() - 1] == b'.' && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
        })
    };
    [Format::Zip, Format::SevenZ, Format::TarZst].into_iter().filter(|&f| !items.iter().all(|p| is(p, f))).collect()
}

/// The text formats the selection `items` can be turned into (`rf_convert::text_targets`); empty when one of them is no text file
/// of those formats.
fn text_convert_targets(exts: &[String]) -> Vec<rf_convert::TextFormat> {
    rf_convert::text_targets(exts.iter().map(String::as_str))
}

/// Whether "Open with" is in the first menu of `items` with Settings › "Programs without Open with": not when they are all programs
/// (.exe, .com). A program is run, seldom opened with another one, and a wrong "Always" there is hard to undo (issue 3017). `own` says
/// the user chose programs for a file's type (Settings > File types: a disassembler for .exe): that list is in this row, so the row
/// stays. On Linux .exe files are opened with a program of course (Wine).
fn open_with_fits(items: &[PathBuf], own: impl Fn(&std::path::Path) -> bool) -> bool {
    cfg!(not(windows)) || items.iter().any(|p| !matches!(rf_convert::ext_of(p).as_str(), "exe" | "com") || own(p))
}

#[cfg(all(test, windows))]
mod open_with_tests {
    use super::open_with_fits;
    use std::path::PathBuf;

    #[test]
    fn programs_alone_have_no_open_with() {
        let fits = |names: &[&str], own: bool| open_with_fits(&names.iter().map(PathBuf::from).collect::<Vec<_>>(), |_| own);
        assert!(!fits(&["setup.exe"], false) && !fits(&["A.EXE", "old.com"], false));
        assert!(fits(&["notes.txt"], false) && fits(&["screen.scr"], false) && fits(&["run.bat"], false));
        assert!(fits(&["setup.exe", "notes.txt"], false), "a mixed selection keeps it");
        assert!(fits(&["setup.exe"], true), "the user's own programs for .exe are in it");
    }
}

/// The audio formats the selection `items` can be converted to (`rf_convert::audio_targets`); empty when one of them is no audio
/// file the converter reads.
fn audio_convert_targets(exts: &[String]) -> Vec<rf_convert::AudioFormat> {
    rf_convert::audio_targets(exts.iter().map(String::as_str))
}

/// The "Dönüştür" submenu of audio files: one row a target format; Shift+click asks for the bitrate, rate, channels and the rest first.
fn audio_convert_menu(items: &[PathBuf], targets: &[rf_convert::AudioFormat]) -> Vec<Item> {
    let mut rows: Vec<Item> = targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label(), icon(L::FileMusic), move |window, cx| {
                if shift_down() {
                    audio_options_dialog(items.clone(), format, window, cx);
                } else {
                    let options = crate::convert_defaults::rows(cx, &format!("audio:{}", format.label()), 5)
                        .map(|v| audio_options(v[0], v[1], v[2], v[3], v[4]))
                        .unwrap_or_default();
                    crate::status_center::convert_audio(cx, items.clone(), format, options);
                }
            })
        })
        .collect();
    // the format the files are in already, with its options first, as for pictures (issue 2847: an MP3 at a lower bitrate)
    let exts = rf_convert::distinct_exts(items);
    if let Some(own) = rf_convert::audio_own_format(exts.iter().map(String::as_str)) {
        let items = items.to_vec();
        rows.push(Item::action(format!("{}…", own.label()), icon(L::FileMusic), move |window, cx| audio_options_dialog(items.clone(), own, window, cx)));
    }
    rows.push(Item::Separator);
    rows.push(Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false));
    rows
}

/// What the audio options dialog's rows offer: bitrates (kbit/s) and sample rates (Hz, after "as the source's").
const AUDIO_BITRATES: [u32; 6] = [96, 128, 160, 192, 256, 320];
const AUDIO_RATES: [u32; 4] = [48_000, 44_100, 32_000, 22_050];

/// What the dialog's rows stand for: the bitrate at `bitrate`, the sample rate at `rate` (0: the source's), the channels at `channels`
/// (0: the source's, 1: stereo, 2: mono), the bit depth at `bits` (0: by the source, 1: 16, 2: 24) and the tags at `tags` (0: kept).
/// A row out of range is what a plain click does.
fn audio_options(bitrate: usize, rate: usize, channels: usize, bits: usize, tags: usize) -> rf_convert::AudioOptions {
    rf_convert::AudioOptions {
        bitrate_kbps: AUDIO_BITRATES.get(bitrate).copied().unwrap_or(192),
        sample_rate: rate.checked_sub(1).and_then(|i| AUDIO_RATES.get(i)).copied(),
        channels: match channels {
            1 => Some(2),
            2 => Some(1),
            _ => None,
        },
        bits: match bits {
            1 => Some(16),
            2 => Some(24),
            _ => None,
        },
        keep_tags: tags != 1,
    }
}

#[cfg(test)]
mod audio_convert_tests {
    use super::{audio_convert_targets, audio_options};
    use rf_convert::AudioFormat;
    use std::path::PathBuf;

    #[test]
    fn audio_selections_are_offered_the_other_audio_formats() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(audio_convert_targets(&rf_convert::distinct_exts(&[p("a.WAV"), p("b.wav")])), [AudioFormat::Mp3, AudioFormat::Flac, AudioFormat::M4a]);
        assert_eq!(audio_convert_targets(&rf_convert::distinct_exts(&[p("a.opus")])), AudioFormat::ALL);
        assert!(audio_convert_targets(&rf_convert::distinct_exts(&[p("a.mp3"), p("b.png")])).is_empty());
        assert!(audio_convert_targets(&[]).is_empty());
    }

    #[test]
    fn the_audio_options_rows_stand_for_options() {
        assert_eq!(audio_options(3, 0, 0, 0, 0), rf_convert::AudioOptions::default(), "the rows as the dialog opens: what a plain click does");
        let o = audio_options(1, 2, 2, 2, 1);
        assert_eq!((o.bitrate_kbps, o.sample_rate, o.channels, o.bits, o.keep_tags), (128, Some(44_100), Some(1), Some(24), false));
        assert_eq!(audio_options(99, 99, 99, 99, 99).bitrate_kbps, 192);
    }
}

/// Shift+click on a target of "Dönüştür" for audio: the bitrate, sample rate, channels, bit depth and tags, then the conversion.
fn audio_options_dialog(items: Vec<PathBuf>, format: rf_convert::AudioFormat, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let cell = || std::rc::Rc::new(std::cell::Cell::new(0usize));
    let (bitrate, rate, channels, bits, tags) = (std::rc::Rc::new(std::cell::Cell::new(3usize)), cell(), cell(), cell(), cell());
    let key = format!("audio:{}", format.label());
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&bitrate, &rate, &channels, &bits, &tags]);
    let same = || SharedString::from(t!("Kaynağın aynısı"));
    let mut choices = Vec::new();
    if format.lossy() {
        choices.push(Choice { label: t!("Bit hızı").into(), options: AUDIO_BITRATES.iter().map(|b| SharedString::from(format!("{b} kb/s"))).collect(), selected: bitrate.clone() });
    }
    choices.push(Choice {
        label: t!("Örnekleme hızı").into(),
        options: std::iter::once(same()).chain(AUDIO_RATES.iter().map(|r| SharedString::from(format!("{r} Hz")))).collect(),
        selected: rate.clone(),
    });
    choices.push(Choice {
        label: t!("Kanallar").into(),
        options: vec![same(), SharedString::from(t!("Stereo")), SharedString::from(t!("Mono"))],
        selected: channels.clone(),
    });
    if format.has_bit_depth() {
        choices.push(Choice { label: t!("Bit derinliği").into(), options: vec![SharedString::from(t!("Otomatik")), "16".into(), "24".into()], selected: bits.clone() });
    }
    choices.push(Choice {
        label: t!("Etiketler (ad, sanatçı, kapak)").into(),
        options: vec![SharedString::from(t!("Koru")), SharedString::from(t!("Atla"))],
        selected: tags.clone(),
    });
    let title = t!("{format} biçimine dönüştür").replace("{format}", format.label());
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, &key, &[&bitrate, &rate, &channels, &bits, &tags]);
        }
        crate::status_center::convert_audio(cx, items.clone(), format, audio_options(bitrate.get(), rate.get(), channels.get(), bits.get(), tags.get()));
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}


/// The document family's rows (PDF, DOCX, and text from a DOCX / EPUB / ODT): one conversion of each selected file, beside it.
fn document_menu(items: &[PathBuf], targets: &[rf_convert::DocFormat]) -> Vec<Item> {
    targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label().to_string(), icon(L::FileText), move |_, cx| crate::convert_documents::convert_documents(cx, items.clone(), format))
        })
        .collect()
}

/// A selection of pictures into a PDF: one file with a page a picture, in the selection's name order (and, for more than one
/// picture, a PDF each). Shift+click asks for the quality first.
fn picture_pdf_rows(items: &[PathBuf]) -> Vec<Item> {
    let mut rows = Vec::new();
    for one_file in [true, false] {
        if !one_file && items.len() < 2 {
            continue;
        }
        let label = match (items.len() > 1, one_file) {
            (false, _) => "PDF".to_string(),
            (true, true) => t!("PDF (tek dosya)").to_string(),
            (true, false) => t!("PDF (her resim ayrı)").to_string(),
        };
        let items = items.to_vec();
        rows.push(Item::action(label, icon(L::FileText), move |window, cx| {
            if shift_down() {
                crate::convert_documents::pictures_pdf_options_dialog(items.clone(), one_file, window, cx);
            } else {
                crate::convert_documents::convert_pictures_to_pdf(cx, items.clone(), crate::convert_documents::pictures_pdf_defaults(cx), one_file);
            }
        }));
    }
    rows
}

/// The pages of PDFs as pictures, one file a page (Shift+click: the resolution first).
fn pdf_pages_menu(items: &[PathBuf]) -> Vec<Item> {
    let mut rows: Vec<Item> = crate::convert_documents::PAGE_FORMATS
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(t!("{format} (her sayfa ayrı)").replace("{format}", format.label()), icon(L::FileImage), move |window, cx| {
                if shift_down() {
                    crate::convert_documents::pdf_pages_options_dialog(items.clone(), format, window, cx);
                } else {
                    let (options, dpi) = crate::convert_documents::pdf_pages_defaults(cx, format);
                    crate::convert_documents::convert_pdf_pages(cx, items.clone(), format, options, dpi);
                }
            })
        })
        .collect();
    rows.push(Item::Separator);
    rows.push(Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false));
    rows
}


/// The table formats the selection `items` can be turned into (`rf_convert::table_targets`); empty when one of them is no table file.
fn table_convert_targets(exts: &[String]) -> Vec<rf_convert::TableFormat> {
    rf_convert::table_targets(exts.iter().map(String::as_str))
}

/// The "Dönüştür" submenu of tables: one row a target format. A click converts every selected file beside itself; with Shift held
/// the formats that have a choice (CSV's separator, JSON's layout) ask first. The last row says so.
fn table_convert_menu(items: &[PathBuf], targets: &[rf_convert::TableFormat]) -> Vec<Item> {
    use rf_convert::TableFormat as F;
    let mut rows: Vec<Item> = targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label().to_string(), icon(L::FileSpreadsheet), move |window, cx| {
                if shift_down() && matches!(format, F::Csv | F::Json) {
                    table_options_dialog(items.clone(), format, window, cx);
                } else {
                    let options = crate::convert_defaults::rows(cx, &format!("table:{}", format.label()), 1).map(|v| table_options(format, v[0])).unwrap_or_default();
                    crate::status_center::convert_tables(cx, items.clone(), format, options);
                }
            })
        })
        .collect();
    rows.push(Item::Separator);
    rows.push(Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false));
    rows
}

/// Shift+click on CSV or JSON in a table's "Dönüştür": the separator or the layout, then the conversion.
fn table_options_dialog(items: Vec<PathBuf>, format: rf_convert::TableFormat, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let pick = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let (label, options): (SharedString, Vec<SharedString>) = if format == rf_convert::TableFormat::Csv {
        (t!("Ayırıcı").into(), vec![t!("Virgül (,)").into(), t!("Noktalı virgül (;)").into()])
    } else {
        (t!("Düzen").into(), vec![t!("Girintili").into(), t!("Tek satır").into()])
    };
    let key = format!("table:{}", format.label());
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&pick]);
    let choices = vec![Choice { label, options, selected: pick.clone() }];
    let title = t!("{format} biçimine dönüştür").replace("{format}", format.label());
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, &key, &[&pick]);
        }
        crate::status_center::convert_tables(cx, items.clone(), format, table_options(format, pick.get()));
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

/// A table dialog's row as options: the second choice is a semicolon for CSV, one line for JSON.
fn table_options(format: rf_convert::TableFormat, pick: usize) -> rf_convert::TableOptions {
    let second = pick == 1;
    rf_convert::TableOptions { semicolon: second && format == rf_convert::TableFormat::Csv, compact_json: second && format == rf_convert::TableFormat::Json }
}

fn text_convert_menu(items: &[PathBuf], targets: &[rf_convert::TextFormat]) -> Vec<Item> {
    targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label().to_string(), icon(L::FileText), move |_, cx| crate::status_center::convert_texts(cx, items.clone(), format))
        })
        .collect()
}

fn archive_convert_menu(items: &[PathBuf], targets: &[rf_archive::Format]) -> Vec<Item> {
    targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            let label = match format {
                rf_archive::Format::Zip => "ZIP".to_string(),
                other => other.extension().to_string(),
            };
            Item::action(label, icon(L::FileArchive), move |_, cx| {
                crate::status_center::convert_archives(cx, items.clone(), format)
            })
        })
        .collect()
}

/// One row a target format. A click converts every picture of `items` (pictures, or folders of them), next to its original, as the
/// options last chosen say; a click with Shift held asks for the options first (quality, size).
fn picture_format_rows(items: &[PathBuf], targets: &[rf_convert::PictureFormat]) -> Vec<Item> {
    targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label(), icon(L::FileImage), move |window, cx| {
                if shift_down() {
                    convert_options_dialog(items.clone(), format, window, cx);
                } else {
                    let options = crate::convert_defaults::rows(cx, &convert_key(format), 4)
                        .map(|v| convert_options(format, v[0], v[1], v[2], v[3]))
                        .unwrap_or_default();
                    crate::status_center::convert_pictures(cx, items.clone(), format, options);
                }
            })
        })
        .collect()
}

/// The last row of the picture rows: that Shift+click asks for the options.
fn options_hint() -> [Item; 2] {
    [Item::Separator, Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false)]
}

/// The "Dönüştür" submenu of pictures: the formats, then the one they are in already.
fn convert_menu(items: &[PathBuf], targets: &[rf_convert::PictureFormat]) -> Vec<Item> {
    let mut rows = picture_format_rows(items, targets);
    // the format the files are in already (issue 2847: a smaller JPEG of a JPEG). It always asks for the options first, hence the "…":
    // at the usual ones the copy would only be the same again, a little worse
    let exts = rf_convert::distinct_exts(items);
    if let Some(own) = rf_convert::picture_own_format(exts.iter().map(String::as_str)) {
        let items = items.to_vec();
        rows.push(Item::action(format!("{}…", own.label()), icon(L::FileImage), move |window, cx| convert_options_dialog(items.clone(), own, window, cx)));
    }
    rows.extend(options_hint());
    rows
}

/// The qualities and the longest sides the options dialog offers.
const CONVERT_QUALITIES: [u8; 6] = [60, 75, 85, 90, 95, 100];
const CONVERT_SIDES: [u32; 5] = [4000, 2560, 1920, 1280, 800];
/// The sizes an icon file can hold (issue 2947): the dialog offered 4000 px for ICO, which no icon file can mean.
const CONVERT_ICO_SIDES: [u32; 7] = [256, 128, 64, 48, 32, 24, 16];

/// Where a format's kept dialog rows live. The ICO key is its own: rows kept under the old key name the old
/// longest sides (4000 and down) and would read as icon sizes at the same places (issue 2947).
fn convert_key(format: rf_convert::PictureFormat) -> String {
    if format == rf_convert::PictureFormat::Ico { "picture:ICO:icon".to_string() } else { format!("picture:{}", format.label()) }
}

/// The longest sides the dialog offers for `format`: an ICO gets only the sizes an icon file can hold.
fn convert_sides(format: rf_convert::PictureFormat) -> &'static [u32] {
    if format == rf_convert::PictureFormat::Ico { &CONVERT_ICO_SIDES } else { &CONVERT_SIDES }
}

/// What the options dialog's two rows stand for: the quality at `quality` (the usual 90 when out of range) and the longest side at
/// `side` (0: the picture's own size).
fn convert_options(format: rf_convert::PictureFormat, quality: usize, side: usize, metadata: usize, frames: usize) -> rf_convert::PictureOptions {
    use rf_convert::Metadata;
    rf_convert::PictureOptions {
        quality: CONVERT_QUALITIES.get(quality).copied().unwrap_or(90),
        max_side: side.checked_sub(1).and_then(|i| convert_sides(format).get(i)).copied(),
        metadata: match metadata {
            1 => Metadata::KeepWithoutLocation,
            2 => Metadata::Keep,
            _ => Metadata::Remove,
        },
        first_frame_only: frames == 1,
        ..Default::default()
    }
}

#[cfg(test)]
mod convert_tests {
    use super::{archive_convert_targets, convert_options, convert_sides, folder_convert_rows};

    #[test]
    fn archives_are_offered_the_other_archive_formats() {
        use rf_archive::Format;
        use std::path::PathBuf;
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(archive_convert_targets(&[p("a.zip")]), [Format::SevenZ, Format::TarZst]);
        assert_eq!(archive_convert_targets(&[p("a.RAR"), p("b.tar.gz")]), [Format::Zip, Format::SevenZ, Format::TarZst]);
        assert_eq!(archive_convert_targets(&[p("a.zip"), p("b.7z")]), [Format::Zip, Format::SevenZ, Format::TarZst], "a mixed selection");
        assert!(archive_convert_targets(&[p("a.zip"), p("b.txt")]).is_empty(), "not all archives");
        assert!(archive_convert_targets(&[]).is_empty());
    }

    /// Issue 1151: a folder is offered every format, and the hint; one that is not on a drive is offered nothing.
    #[test]
    fn a_folder_is_offered_every_picture_format() {
        let here = std::env::temp_dir();
        let rows = folder_convert_rows(&[here.join("a"), here.join("b.png")]).unwrap();
        assert_eq!(rows.len(), rf_convert::PictureFormat::ALL.len() + 2);
        assert!(folder_convert_rows(&[here, "ftp://nas/photos".into()]).is_none());
        assert!(folder_convert_rows(&[]).is_none());
    }

    #[test]
    fn the_options_rows_stand_for_a_quality_and_a_longest_side() {
        use rf_convert::PictureFormat as F;
        let plain = convert_options(F::Png, 3, 0, 0, 0);
        assert_eq!((plain.quality, plain.max_side), (90, None), "the rows as the dialog opens: what a plain click does");
        assert_eq!(plain, rf_convert::PictureOptions::default());
        let small = convert_options(F::Png, 0, 3, 0, 0);
        assert_eq!((small.quality, small.max_side), (60, Some(1920)));
        assert_eq!(convert_options(F::Png, 5, 5, 0, 0).max_side, Some(800));
        // an ICO is offered only the sizes an icon file can hold, never 4000 (issue 2947)
        assert_eq!(convert_sides(F::Ico), [256, 128, 64, 48, 32, 24, 16]);
        assert_eq!(convert_options(F::Ico, 3, 1, 0, 0).max_side, Some(256));
        assert_eq!(convert_options(F::Ico, 3, 7, 0, 0).max_side, Some(16));
        // (a row out of range: the usual quality, the picture's own size, no notes)
        let odd = convert_options(F::Png, 99, 99, 99, 0);
        assert_eq!((odd.quality, odd.max_side, odd.metadata), (90, None, rf_convert::Metadata::Remove));
        // the notes and the frames
        assert_eq!(convert_options(F::Png, 3, 0, 1, 0).metadata, rf_convert::Metadata::KeepWithoutLocation);
        assert_eq!(convert_options(F::Png, 3, 0, 2, 1).metadata, rf_convert::Metadata::Keep);
        assert!(convert_options(F::Png, 3, 0, 0, 1).first_frame_only && !convert_options(F::Png, 3, 0, 0, 0).first_frame_only);
    }
}

/// Shift+click on a target of "Dönüştür": the quality (for a format that has one) and the longest side, then the conversion.
fn convert_options_dialog(items: Vec<PathBuf>, format: rf_convert::PictureFormat, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let quality = std::rc::Rc::new(std::cell::Cell::new(3usize));
    let side = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let metadata = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let frames = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let key = convert_key(format);
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&quality, &side, &metadata, &frames]);
    let mut choices = Vec::new();
    if format.lossy() {
        // (WebP: the last quality, 100, is the lossless file)
        let label = if format == rf_convert::PictureFormat::Webp { t!("Kalite (WebP'de 100: kayıpsız)") } else { t!("Kalite") };
        choices.push(Choice { label: label.into(), options: CONVERT_QUALITIES.iter().map(|q| SharedString::from(q.to_string())).collect(), selected: quality.clone() });
    }
    choices.push(Choice {
        label: t!("En uzun kenar").into(),
        options: std::iter::once(SharedString::from(t!("Asıl boyut"))).chain(convert_sides(format).iter().map(|s| SharedString::from(format!("{s} px")))).collect(),
        selected: side.clone(),
    });
    // the camera's notes, for the formats that can hold them
    if matches!(format, rf_convert::PictureFormat::Jpeg | rf_convert::PictureFormat::Png | rf_convert::PictureFormat::Webp) {
        choices.push(Choice {
            label: t!("Üst veri (EXIF)").into(),
            options: vec![SharedString::from(t!("Kaldır")), SharedString::from(t!("Konum hariç sakla")), SharedString::from(t!("Hepsini sakla"))],
            selected: metadata.clone(),
        });
    }
    // the frames of an animated picture, for the formats that can hold them
    if rf_convert::holds_animation(format) {
        choices.push(Choice {
            label: t!("Kareler").into(),
            options: vec![SharedString::from(t!("Tüm kareler")), SharedString::from(t!("Yalnızca ilk kare"))],
            selected: frames.clone(),
        });
    }
    let title = t!("{format} biçimine dönüştür").replace("{format}", format.label());
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, &key, &[&quality, &side, &metadata, &frames]);
        }
        crate::status_center::convert_pictures(cx, items.clone(), format, convert_options(format, quality.get(), side.get(), metadata.get(), frames.get()));
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

/// The "Sıkıştır" submenu for `items`: the archive dialog, then ZIP, 7z and (with WinRAR) RAR at once. Also the toolbar's Compress
/// button's menu (discussion 677).
pub(crate) fn compress_menu(items: &[PathBuf]) -> Vec<Item> {
    let zip_items = items.to_vec();
    let z7_items = items.to_vec();
    let dlg_items = items.to_vec();
    vec![
        Item::action(t!("Arşiv oluştur…"), icon(L::Archive), move |w, cx| create_archive_dialog(dlg_items.clone(), w, cx)),
        Item::Separator,
        Item::action(t!("ZIP olarak sıkıştır"), icon(L::FileArchive), move |_, cx| compress(cx, zip_items.clone(), rf_archive::Format::Zip)),
        Item::action(t!("7z olarak sıkıştır"), icon(L::FileArchive), move |_, cx| compress(cx, z7_items.clone(), rf_archive::Format::SevenZ)),
    ]
    .into_iter()
    .chain(crate::archive_view::winrar().is_some().then(|| {
        let rar_items = items.to_vec();
        Item::action(t!("RAR olarak sıkıştır"), icon(L::FileArchive), move |_, cx| {
            if let Some((dir, stem)) = archive_stem(&rar_items) {
                let dest = rf_win::fileops::unique_name(&dir, &stem, ".rar");
                crate::status_center::compress_rar(cx, rar_items.clone(), dest, 5, None);
            }
        })
    }))
    .collect()
}

/// Where a click on "Çıkar" extracts to: `None` when it only opens the submenu.
pub(crate) fn quick_extract_to(q: crate::settings::QuickExtract) -> Option<crate::status_center::ExtractTo> {
    use crate::settings::QuickExtract as X;
    use crate::status_center::ExtractTo;
    match q {
        X::Menu => None,
        X::Named => Some(ExtractTo::Named),
        X::Smart => Some(ExtractTo::Smart),
        X::Here => Some(ExtractTo::Here),
    }
}

/// The "Çıkar" submenu for archives `items`: here, smartly, into a folder of its name, or to a folder chosen. Also the toolbar's
/// Extract button's menu (discussion 677).
fn extract_menu(items: &[PathBuf]) -> Vec<Item> {
    use crate::status_center::ExtractTo;
    let list = items.to_vec();
    let act = |label: String, ic: L, to: ExtractTo| {
        let list = list.clone();
        Item::action(label, icon(ic), move |_, cx| crate::status_center::extract_to(cx, list.clone(), to.clone()))
    };
    let named = if items.len() > 1 {
        t!("Her birini kendi klasörüne çıkar").to_string()
    } else {
        // the folder's own separator after its name: "archive/" on Linux and macOS, it said "archive\" there
        format!("{} {}{}", t!("Klasöre çıkar:"), items.first().map(|i| rf_archive::own_dir_name(i)).unwrap_or_default(), std::path::MAIN_SEPARATOR)
    };
    let pick = list.clone();
    vec![
        act(t!("Buraya çıkar").to_string(), L::FolderDown, ExtractTo::Here),
        act(t!("Akıllı çıkar").to_string(), L::Zap, ExtractTo::Smart),
        act(named, L::FolderInput, ExtractTo::Named),
        Item::action(t!("Şuraya çıkar…"), icon(L::FolderSearch), move |_, cx| crate::status_center::extract_pick(cx, pick.clone())),
    ]
}

/// The "Çıkar" row for archives `items`: the submenu above, and a click on the row itself extracts at once, as a click on "Sıkıştır"
/// compresses (Settings › Files and folders). In a file window's menu and in the desktop's.
pub(crate) fn extract_item(items: &[PathBuf], cx: &App) -> Item {
    use crate::settings::QuickExtract as X;
    use crate::status_center::ExtractTo;
    let sub_items = extract_menu(items);
    let to = match cx.global::<crate::settings::Settings>().quick_extract {
        X::Menu => return Item::sub(t!("Çıkar"), icon(L::FolderOutput), sub_items),
        X::Named => ExtractTo::Named,
        X::Smart => ExtractTo::Smart,
        X::Here => ExtractTo::Here,
    };
    let list = items.to_vec();
    Item::sub_click(t!("Çıkar"), icon(L::FolderOutput), sub_items, move |_, cx| crate::status_center::extract_to(cx, list.clone(), to.clone()))
}

/// The "Çıkar" row for `items` inside `archive`, which is open like a folder: only they come out, beside the archive or into a folder
/// chosen. They are copied out as F5 copies them, so names already there are asked about and a password is asked for.
fn extract_members_item(items: &[PathBuf], archive: &std::path::Path, cx: &App) -> Item {
    // (beside the archive, where "Buraya çıkar" puts the whole of it: the open place itself is inside the file)
    let dir = archive.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let list = items.to_vec();
    let here = move |_: &mut Window, cx: &mut App| crate::status_center::transfer(cx, Transfer::Copy, list.clone(), dir.clone());
    let pick = items.to_vec();
    let sub_items = vec![
        Item::action(t!("Buraya çıkar"), icon(L::FolderDown), here.clone()),
        Item::action(t!("Şuraya çıkar…"), icon(L::FolderSearch), move |_, cx| {
            crate::status_center::copy_pick_titled(cx, pick.clone(), t!("Çıkarılacak klasör").to_string())
        }),
    ];
    // (a click on the row extracts at once only with "Buraya çıkar" chosen in Settings: the other ways make a folder for a whole archive)
    match cx.global::<crate::settings::Settings>().quick_extract {
        crate::settings::QuickExtract::Here => Item::sub_click(t!("Çıkar"), icon(L::FolderOutput), sub_items, here),
        _ => Item::sub(t!("Çıkar"), icon(L::FolderOutput), sub_items),
    }
}

/// What a click on "Sıkıştır" makes: `None` when it only opens the submenu (or RAR is chosen and WinRAR is gone).
pub(crate) fn quick_compress_format(q: crate::settings::QuickCompress) -> Option<Option<rf_archive::Format>> {
    use crate::settings::QuickCompress as Q;
    match q {
        Q::Menu => None,
        Q::Zip => Some(Some(rf_archive::Format::Zip)),
        Q::SevenZ => Some(Some(rf_archive::Format::SevenZ)),
        Q::TarZst => Some(Some(rf_archive::Format::TarZst)),
        Q::TarGz => Some(Some(rf_archive::Format::TarGz)),
        Q::Tar => Some(Some(rf_archive::Format::Tar)),
        // (None inside: RAR, through WinRAR)
        Q::Rar => crate::archive_view::winrar().is_some().then_some(None),
    }
}

pub(crate) fn quick_compress(cx: &mut App, items: Vec<PathBuf>, format: Option<rf_archive::Format>) {
    match format {
        Some(f) => compress(cx, items, f),
        None => {
            if let Some((dir, stem)) = archive_stem(&items) {
                let dest = rf_win::fileops::unique_name(&dir, &stem, ".rar");
                crate::status_center::compress_rar(cx, items, dest, 5, None);
            }
        }
    }
}

fn compress(cx: &mut App, items: Vec<PathBuf>, format: rf_archive::Format) {
    let Some((dir, stem)) = archive_stem(&items) else { return };
    let dest = dir.join(format!("{stem}.{}", format.extension()));
    crate::status_center::compress(cx, items, dest, format);
}

/// Files' "Create archive" dialog (see `archive_dialog`), for the archive beside the first item.
fn create_archive_dialog(items: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let Some((dir, stem)) = archive_stem(&items) else { return };
    crate::archive_dialog::show(items, dir, stem, window, cx);
}

/// Whether a terminal can start in `dir`: not on an FTP site, not on a server's list of shares (`\\server`), and not in an archive
/// opened like a folder (its top level is the archive file itself). A folder that is only named like an archive is a plain folder.
/// The menus leave their terminal rows out where this is false, and the two launchers below ask it again, so that the toolbar
/// button, the shortcut and the command palette do nothing there. It asks the disk only for a name that looks like an archive's.
pub(crate) fn can_open_terminal(dir: &std::path::Path) -> bool {
    !rf_win::ftp::is_remote(dir) && rf_win::network::server_root(dir).is_none() && crate::archive_view::split(dir).is_none()
}

pub(crate) fn open_terminal(d: PathBuf) {
    if rf_win::shell::is_inalterm_selected() && crate::addons::installed(INALTERM).is_some() {
        open_in_inalterm(d);
        return;
    }
    std::thread::spawn(move || {
        if can_open_terminal(&d) {
            let _ = rf_win::shell::open_terminal(&d);
        }
    });
}

/// The terminal add-on's id in `addons.json` (inalterm, `gelenmedya/inalterm`).
pub(crate) const INALTERM: &str = "inalterm";

/// What inalterm is started with: the folder, and rustyfiles' theme and language, so its window matches from its first frame (as
/// HyperTask is started, `dock::actions::addon_launch`). The folder is an argument of its own, so a space in it needs no quoting.
fn inalterm_args(dir: &std::path::Path, lang: &str, theme: crate::settings::ThemePref) -> Vec<std::ffi::OsString> {
    vec!["--cwd".into(), dir.as_os_str().to_owned(), "--theme".into(), theme.code().into(), "--lang".into(), lang.into()]
}

/// "Open in inalterm": the terminal add-on, started in `d`. Off the UI thread, as [`open_terminal`]; only where a terminal can start.
pub(crate) fn open_in_inalterm(d: PathBuf) {
    let args = inalterm_args(&d, crate::i18n::active().code(), crate::settings::theme_override());
    std::thread::spawn(move || {
        if !can_open_terminal(&d) {
            return;
        }
        let Some(exe) = crate::addons::program(INALTERM) else { return };
        if let Err(e) = std::process::Command::new(&exe).args(&args).spawn() {
            log::warn!("inalterm: could not start {}: {e}", exe.display());
        }
    });
}

/// "Open in inalterm as administrator" (Windows asks for permission). Off the UI thread, as [`open_in_inalterm`].
pub(crate) fn open_in_inalterm_admin(d: PathBuf) {
    let args: Vec<String> = inalterm_args(&d, crate::i18n::active().code(), crate::settings::theme_override()).iter().map(|a| a.to_string_lossy().into_owned()).collect();
    std::thread::spawn(move || {
        if !can_open_terminal(&d) {
            return;
        }
        let Some(exe) = crate::addons::program(INALTERM) else { return };
        if let Err(e) = rf_win::shell::run_elevated(&exe, &args, &d) {
            log::warn!("inalterm (admin): could not start {}: {e:#}", exe.display());
        }
    });
}

/// "Open in Terminal as administrator" (Windows asks for permission). Off the UI thread, as [`open_terminal`].
pub(crate) fn open_terminal_admin(d: PathBuf) {
    // inalterm as the terminal chosen: it is the one that starts as administrator (the user, 2026-12-18: the row opened Windows
    // Terminal whatever was chosen)
    if rf_win::shell::is_inalterm_selected() && crate::addons::installed(INALTERM).is_some() {
        open_in_inalterm_admin(d);
        return;
    }
    std::thread::spawn(move || {
        if can_open_terminal(&d)
            && let Err(e) = rf_win::shell::open_terminal_admin(&d)
        {
            log::warn!("terminal (admin): {e:#}");
        }
    });
}

/// Whether a click on a terminal button opens the terminal as administrator: Ctrl+Shift held, as Ctrl+Shift+click runs a program
/// elevated in Explorer (issue 4619). Linux has no administrator terminal to open (see `with_admin_terminal`), so there it never does.
pub(crate) fn wants_admin_terminal(m: &Modifiers) -> bool {
    !cfg!(target_os = "linux") && m.control && m.shift
}

/// A tab's terminal button: as administrator with Ctrl+Shift held ([`wants_admin_terminal`]), the plain terminal otherwise.
pub(crate) fn open_terminal_on_click(d: PathBuf, m: &Modifiers) {
    if wants_admin_terminal(m) { open_terminal_admin(d) } else { open_terminal(d) }
}

/// "<name> - Kısayol.lnk" next to each item (unique name), like Explorer's "Create shortcut"; "<name>.lnk" with Settings › Short names
/// for new shortcuts. The first one that could not be made is told, as for a new folder.
fn create_shortcuts(items: Vec<PathBuf>, cx: &mut App) {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        rf_win::shell::ensure_com();
        let end = crate::ops::SHORTCUT_END;
        let mut made = Vec::new();
        let mut failed = None;
        let mut refused: Vec<(PathBuf, PathBuf)> = Vec::new();
        for target in items {
            let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { continue };
            let base = crate::ops::short_shortcut_name(&target).unwrap_or_else(|| format!("{} - {}", name.to_string_lossy(), t!("Kısayol")));
            let mut link = parent.join(format!("{base}{end}"));
            let mut n = 2;
            while link.exists() || refused.iter().any(|(l, _)| *l == link) {
                link = parent.join(format!("{base} ({n}){end}"));
                n += 1;
            }
            match rf_win::shortcut::create(&link, &target) {
                Ok(()) => made.push(link),
                Err(e) if rf_win::shortcut::is_access_denied(&e) => refused.push((link, target)),
                Err(e) => {
                    log::warn!("shortcut {link:?}: {e:#}");
                    failed.get_or_insert(e);
                }
            }
        }
        // (a folder that only an administrator may write in: Windows asks, as for a copy into it, issue 7547)
        if !refused.is_empty() {
            let (more, e) = rf_win::shortcut::create_asking(&refused);
            made.extend(more);
            failed = failed.or(e);
        }
        // (a folder of the Store's apps takes none from an administrator either: the desktop is offered, as Explorer does)
        let left: Vec<PathBuf> = if failed.is_some() { refused.into_iter().filter(|(l, _)| !made.contains(l)).map(|(_, t)| t).collect() } else { Vec::new() };
        // (Ctrl+Z takes them away, and does not undo the operation before them: see `paste_shortcuts`)
        if !made.is_empty() {
            crate::undo::push(crate::undo::UndoOp::CreatedAll { paths: made });
        }
        let _ = tx.send((failed, left));
    });
    cx.spawn(async move |cx| {
        let Ok((Some(e), left)) = rx.await else { return };
        let desktop = if left.is_empty() { None } else { rf_win::known::known_folders().into_iter().find(|(k, _)| *k == rf_win::known::KnownFolder::Desktop).map(|(_, p)| p) };
        let Some(desktop) = desktop else { return crate::ops::tell_new_item_failed(e, cx) };
        log::warn!("shortcut refused, the desktop is offered: {e:#}");
        let text = t!("Bu klasörde kısayol oluşturulamıyor. Masaüstünde oluşturulsun mu?").to_string();
        let answer = cx.update(|cx| cx.active_window().and_then(|w| w.update(cx, |_, window, cx| crate::prompt::ask(t!("Kısayol oluştur"), text, window, cx)).ok()));
        let Some(answer) = answer else { return };
        if answer.await == Ok(true)
            && let Err(e) = cx.background_spawn(async move { crate::ops::make_shortcuts(&left, &desktop) }).await
        {
            crate::ops::tell_new_item_failed(e, cx);
        }
    })
    .detach();
}

/// One of the user's own programs for a kind of file, and its icon when the shell gave one.
type OwnProgram = (String, Option<rf_win::thumbs::Bgra>);

/// A packaged app's command for the menu, with its icon read on the worker.
struct Packaged {
    id: usize,
    title: String,
    mnemonic: Option<char>,
    icon: Option<rf_win::thumbs::Bgra>,
    enabled: bool,
    sub: Vec<Packaged>,
    /// The package family it came from.
    family: String,
}

/// The packaged commands with their icons (on the shell STA).
fn packaged_commands(shown: Vec<rf_win::pkgverbs::Shown>) -> Vec<Packaged> {
    shown
        .into_iter()
        .map(|s| {
            // (the access key is the menu's own: "&Open in Terminal" is "Open in Terminal" with O, see ctxmenu::parse_label)
            let (title, _, mnemonic) = rf_win::ctxmenu::parse_label(&s.title);
            Packaged {
                id: s.id,
                title,
                mnemonic,
                icon: s.icon.as_ref().and_then(|spec| rf_win::pkgverbs::load_icon(spec, 32)),
                enabled: s.enabled,
                sub: packaged_commands(s.sub),
                family: s.family,
            }
        })
        .collect()
}

fn packaged_items(cmds: Vec<Packaged>) -> Vec<Item> {
    cmds.into_iter()
        .map(|c| {
            let picture = c.icon.as_ref().and_then(crate::image_cache::to_render_image).map(MenuIcon::Image).unwrap_or_else(|| icon(L::Package));
            if c.sub.is_empty() {
                let id = c.id;
                Item::action(c.title, picture, move |_, _| {
                    rf_win::sta::run_menu(move |_| {
                        if let Err(e) = rf_win::pkgverbs::invoke(id) {
                            log::warn!("packaged menu command: {e:#}");
                        }
                    })
                })
                .enabled(c.enabled)
                .mnemonic(c.mnemonic)
            } else {
                Item::sub(c.title, picture, packaged_items(c.sub)).mnemonic(c.mnemonic)
            }
        })
        .collect()
}

/// "Show more options" with the packaged apps' commands first, as Windows 11's own menu shows them (issue 107: "Edit with
/// Notepad++", NanaZip, Terminal, ...), then the classic menu's items. They are there also when the classic part failed.
///
/// A program may register the same command in both menus (NanaZip: "NanaZip" twice, one under the other). It is listed once: the new
/// menu's entry unless `prefer_classic` (the setting), then the classic one.
///
/// Settings › Menu decides which of the two are listed (`program_commands`) and leaves out the commands hidden one by one
/// (`hidden_commands`); the commands of both are noted for that list ([`seen_commands`]).
fn with_packaged(packaged: Vec<Packaged>, rest: Pending, prefs: &crate::settings::MenuPrefs, names: &[String]) -> Pending {
    use crate::settings::ProgramCommands;
    let prefer_classic = prefs.effective_prefer_classic();
    let ready = matches!(rest, Pending::Ready(_));
    let mut items = packaged_items(packaged);
    let mut classic: Vec<Item> = match &rest {
        Pending::Ready(r) => r.to_vec(),
        _ => Vec::new(),
    };
    note_seen(&items, CommandOrigin::NewMenu, names);
    note_seen(&classic, CommandOrigin::Classic, names);
    match prefs.effective_program_commands() {
        ProgramCommands::Both => {}
        ProgramCommands::NewMenu => classic.clear(),
        ProgramCommands::Classic => items.clear(),
    }
    items.retain(|it| !is_hidden_command(it, prefs, names));
    classic.retain(|it| !is_hidden_command(it, prefs, names));
    if items.is_empty() {
        // (what was not ready yet stays so: its rows come later)
        return if ready { Pending::Ready(Rc::new(tidy_separators(classic))) } else { rest };
    }
    if prefer_classic {
        inherit_twin_mnemonics(&mut classic, &items);
    } else {
        inherit_twin_mnemonics(&mut items, &classic);
    }
    let classic_titles: Vec<Option<String>> = classic.iter().map(item_title).collect();
    let (mut keep_new, mut keep_classic) = twins(&items.iter().map(item_title).collect::<Vec<_>>(), &classic_titles, prefer_classic);
    let children: Vec<Vec<Option<String>>> = items
        .iter()
        .map(|it| match it {
            Item::Sub { items: crate::fluent_menu::Sub::Items(list), .. } => list.iter().map(item_title).collect(),
            _ => Vec::new(),
        })
        .collect();
    group_twins(&children, &classic_titles, prefer_classic, &mut keep_new, &mut keep_classic);
    let mut k = keep_new.into_iter();
    items.retain(|_| k.next().unwrap_or(true));
    let mut k = keep_classic.into_iter();
    classic.retain(|_| k.next().unwrap_or(true));
    let classic = tidy_separators(classic);
    if !classic.is_empty() {
        if !items.is_empty() {
            items.push(Item::Separator);
        }
        items.extend(classic);
    }
    Pending::Ready(Rc::new(items))
}

/// Whether the entry `saved` in `hidden_commands` hides the command listed as `key`. An entry saved while a damaged name was
/// still shown as is ("�� emeditor ��", issue 5498) hides the command under its readable name too.
pub(crate) fn hides(saved: &str, key: &str) -> bool {
    let readable = rf_win::ctxmenu::readable_label(saved);
    saved == key || (readable != saved && plain_title(readable) == key)
}

/// Whether `it` is one of the commands hidden one by one in Settings › Menu (`hidden_commands`).
fn is_hidden_command(it: &Item, prefs: &crate::settings::MenuPrefs, names: &[String]) -> bool {
    item_title(it).is_some_and(|t| {
        let key = command_key(&t, names).0;
        // (or by its whole name: a folder called "library" is not what "Include in library" names, and it showed the command again)
        let whole = plain_title(&t);
        prefs.hidden_commands.iter().any(|h| hides(h, &key) || hides(h, &whole))
    })
}

/// The shell's rows of a sidebar entry's menu without the commands hidden one by one. WHY (Discord thread 1581357513176125450): a
/// folder pinned in the sidebar listed the commands hidden in Settings › Menu, which its menu in the file list leaves out.
pub(crate) fn without_hidden_commands(items: Vec<Item>, prefs: &crate::settings::MenuPrefs, names: &[String]) -> Vec<Item> {
    if prefs.hidden_commands.is_empty() {
        return items;
    }
    tidy_separators(items.into_iter().filter(|it| !is_hidden_command(it, prefs, names)).collect())
}

/// Explorer's access keys on our own rows (Discussion 721: "delete with D, new with W"), the letters of Windows' English menu, which
/// Chinese, Japanese and Korean Windows show in brackets too; a row that already has one (from Windows' own menu) keeps it.
pub(crate) fn own_access_keys(items: &mut [Item]) {
    let table: [(&str, char); 13] = [
        (t!("Aç"), 'o'),
        (t!("Yeni"), 'w'),
        (t!("Gönder"), 'n'),
        (t!("Kısayol oluştur"), 's'),
        (t!("Kısayol yapıştır"), 's'),
        (t!("Yenile"), 'e'),
        (t!("Sırala"), 'o'),
        (t!("Gruplandır"), 'p'),
        (t!("Sayfa düzeni"), 'v'),
        (t!("Yönetici olarak çalıştır"), 'a'),
        (t!("Tümünü seç"), 'a'),
        (t!("Özellikler"), 'r'),
        (t!("Yeni sekmede aç"), 'b'),
    ];
    let undo = t!("Geri al");
    for it in items.iter_mut() {
        if it.mnemonic_char().is_some() {
            continue;
        }
        let Some(title) = item_title(it) else { continue };
        let key = table.iter().find(|(t, _)| title == *t).map(|&(_, k)| k).or_else(|| title.starts_with(undo).then_some('u'));
        if let Some(k) = key {
            *it = it.clone().mnemonic(Some(k));
        }
    }
}

/// Keeps a dropped twin's access key when the surviving entry carries none (issue 659: packaged
/// Windows 11 verbs often omit `&` while the classic handler for the same app supplies one).
fn inherit_twin_mnemonics(kept: &mut [Item], dropped: &[Item]) {
    let plain = |s: &str| s.replace('&', "").trim().trim_end_matches("...").trim_end_matches('…').trim().to_lowercase();
    for it in kept.iter_mut() {
        if it.mnemonic_char().is_some() {
            continue;
        }
        let Some(title) = item_title(it).map(|t| plain(&t)).filter(|t| !t.is_empty()) else { continue };
        if let Some(ch) = dropped.iter().find_map(|d| {
            let dt = item_title(d).map(|t| plain(&t))?;
            (dt == title).then(|| d.mnemonic_char()).flatten()
        }) {
            *it = it.clone().mnemonic(Some(ch));
        }
    }
}

/// Which menu of Windows' a program's command comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CommandOrigin {
    NewMenu,
    Classic,
}

thread_local! {
    /// The programs' commands seen in menus since rustyfiles started, by plain name: their name as shown and the menu they came from.
    static SEEN: std::cell::RefCell<std::collections::BTreeMap<String, (String, CommandOrigin)>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

fn note_seen(items: &[Item], origin: CommandOrigin, names: &[String]) {
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        for it in items {
            if let Some(title) = item_title(it).filter(|t| !t.trim().is_empty()) {
                let (key, shown) = command_key(&title, names);
                seen.entry(key).or_insert((shown, origin));
            }
        }
    });
}

/// The names programs may write into their commands for these items: each one's file name and name without extension, and the
/// folder's name (for several items), the longest first.
fn variable_names(items: &[PathBuf], dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = items
        .iter()
        .flat_map(|p| [p.file_name(), p.file_stem()])
        .chain([dir.file_name()])
        .flatten()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| n.chars().count() >= 2)
        .collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names
}

/// A command as it is hidden and listed: its name with the items' `names` it carries taken out ("Compress to "Song.zip"" →
/// "Compress to "….zip""), also where the program cut one short with an ellipsis ("Extract to strata-engine-0.1.58-win..." →
/// "Extract to …"). (Its key, compared as `plain_title` compares; the name as listed.)
pub(crate) fn command_key(title: &str, names: &[String]) -> (String, String) {
    const MARK: char = '\u{1}';
    let mut t = title.replace('&', "");
    // (taking a name out only puts MARK in its place, so no ellipsis can appear that was not there)
    let ellipsis = t.contains("...") || t.contains('\u{2026}');
    for n in names {
        if n.len() <= t.len()
            && let Some(cut) = without_name(&t, n, MARK)
        {
            t = cut;
            continue;
        }
        if !ellipsis {
            continue;
        }
        // a start of the name, of 6 characters or more, cut short with an ellipsis
        let cuts: Vec<usize> = n.char_indices().skip(6).map(|(i, _)| i).collect();
        for &end in cuts.iter().rev() {
            let start = &n[..end];
            if let Some(cut) = ["...", "…"].iter().find_map(|e| without_name(&t, &format!("{start}{e}"), MARK)) {
                t = cut;
                break;
            }
        }
    }
    let shown = t.replace(MARK, "…");
    (plain_title(&shown), shown)
}

/// `title` with `mark` in place of `name`, `None` where it does not have it. A name inside a longer word is not the item's: on a
/// folder "version", "Restore previous versions" became "Restore previous …s", another command than the one hidden, and was back.
fn without_name(title: &str, name: &str, mark: char) -> Option<String> {
    // (only scripts that put spaces between words: a Chinese or Korean title writes its own letters right beside the name)
    let in_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() && c < '\u{0E00}');
    let (first, last) = (in_word(name.chars().next()), in_word(name.chars().next_back()));
    let (mut out, mut from) = (String::new(), 0);
    for (at, _) in title.match_indices(name) {
        let end = at + name.len();
        if (first && in_word(title[..at].chars().next_back())) || (last && in_word(title[end..].chars().next())) {
            continue;
        }
        out.push_str(&title[from..at]);
        out.push(mark);
        from = end;
    }
    (from > 0).then(|| out + &title[from..])
}

/// Match hidden commands in the classic Windows menu with the same keys as the Fluent menu (issue 2081).
pub(crate) fn native_hidden_filter(
    prefs: &crate::settings::MenuPrefs,
    items: &[PathBuf],
    dir: &std::path::Path,
) -> Option<Box<rf_win::ctxmenu::HiddenLabelFilter>> {
    if prefs.hidden_commands.is_empty() {
        return None;
    }
    let hidden: Vec<String> = prefs.hidden_commands.iter()
        .map(|key| native_menu_key(&plain_title(rf_win::ctxmenu::readable_label(key))))
        .collect();
    let names = variable_names(items, dir);
    Some(Box::new(move |raw| {
        let (title, _, _) = rf_win::ctxmenu::parse_label(raw);
        if title.is_empty() {
            return false;
        }
        // As in is_hidden_command, also try the whole caption: its words might happen to be
        // the selected file's name (e.g. "Include in library" for a folder called "library").
        hidden.contains(&native_menu_key(&command_key(&title, &names).0))
            || hidden.contains(&native_menu_key(&plain_title(&title)))
    }))
}

/// Shell and packaged implementations sometimes use different dash glyphs and spacing (including
/// the non-breaking spaces used by Windows). Match the same words, not substrings or a stale
/// punctuation variant of the saved key.
fn native_menu_key(key: &str) -> String {
    key.chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2014}' => '-',
            _ => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod native_hidden_filter_tests {
    use super::{command_key, native_hidden_filter, variable_names};
    use crate::settings::MenuPrefs;
    use std::path::{Path, PathBuf};

    #[test]
    fn classic_native_labels_use_existing_hidden_command_keys() {
        let dir = Path::new("C:/test-folder");
        let items = [PathBuf::from("C:/test-folder/new.zip")];
        let saved_names = variable_names(&[PathBuf::from("C:/test-folder/old.zip")], dir);
        let mut prefs = MenuPrefs::default();
        assert!(native_hidden_filter(&prefs, &items, dir).is_none());
        prefs.hidden_commands = vec![
            command_key("MediaInfo", &[]).0,
            command_key("TreeSize Free...", &[]).0,
            command_key("Compress to old.zip", &saved_names).0,
            "move to onedrive - personal".into(),
            "scan\u{202f}with defender".into(),
        ];
        let hide = native_hidden_filter(&prefs, &items, dir).unwrap();
        assert!(hide("&MediaInfo\tCtrl+M"));
        assert!(hide("TREESIZE FREE..."));
        assert!(hide("Compress to new.zip"));
        assert!(hide("Move to OneDrive \u{2013} Personal"));
        assert!(hide("Scan with Defender..."));
        assert!(!hide("Move to OneDrive \u{2013} Business"));
        assert!(!hide("MediaInfo details"));
        assert!(!hide("PowerShell 7"));
        assert!(!hide("7-Zip"));
        assert!(!hide(""));
    }

    #[test]
    fn classic_native_labels_keep_whole_caption_fallback_and_legacy_names() {
        let dir = Path::new("C:/test-folder");
        let items = [PathBuf::from("C:/test-folder/library")];
        let mut prefs = MenuPrefs::default();
        prefs.hidden_commands = vec!["include in library".into(), "�� emeditor ��".into(), "restore previous versions".into()];
        let hide = native_hidden_filter(&prefs, &items, dir).unwrap();
        assert!(hide("Include in &library"));
        assert!(hide("EmEditor"));
        assert!(hide("�� EmEditor ��"));
        assert!(hide("Restore previous versions"));
        assert!(!hide("Open library"));
        assert!(!hide("EmEditor settings"));
    }
}

/// The programs' commands seen in menus since rustyfiles started (Settings › Menu lists them to be hidden): (plain name, name as
/// shown, its menu), in plain name order.
pub(crate) fn seen_commands() -> Vec<(String, String, CommandOrigin)> {
    SEEN.with(|s| s.borrow().iter().map(|(k, (shown, o))| (k.clone(), shown.clone(), *o)).collect())
}

/// A row's name, `None` for a separator.
fn item_title(it: &Item) -> Option<String> {
    match it {
        Item::Action { label, .. } | Item::Sub { label, .. } => Some(label.to_string()),
        Item::Pair { right, .. } => Some(right.label.to_string()),
        Item::Separator => None,
    }
}

/// Which rows of the new menu's commands and of the classic menu's stay when both name the same command (compared without access
/// keys, case, and a trailing ellipsis): one of each pair goes, the classic one unless `prefer_classic`. Rows without a twin and
/// separators always stay.
fn twins(new: &[Option<String>], classic: &[Option<String>], prefer_classic: bool) -> (Vec<bool>, Vec<bool>) {
    // (also without an access key written after the title in brackets, as East Asian menus have it: "Bandizip(&B)", issue 902:
    // the classic Bandizip row was never taken for the packaged one's twin, and both were listed)
    let plain = |s: &String| plain_title(s);
    let n: Vec<Option<String>> = new.iter().map(|t| t.as_ref().map(plain).filter(|t| !t.is_empty())).collect();
    let c: Vec<Option<String>> = classic.iter().map(|t| t.as_ref().map(plain).filter(|t| !t.is_empty())).collect();
    let in_c = |t: &Option<String>| t.is_some() && c.contains(t);
    let in_n = |t: &Option<String>| t.is_some() && n.contains(t);
    (n.iter().map(|t| !(prefer_classic && in_c(t))).collect(), c.iter().map(|t| prefer_classic || !in_n(t)).collect())
}

/// [`twins`] for a submenu of the new menu whose commands the classic menu lists one by one (issue 902, Bandizip 7.47: "Bandizip" with
/// three commands in it, and the same three in the classic part). The classic rows that are twins of its commands go; with
/// `prefer_classic` the submenu goes instead, but only when the classic menu has every one of its commands. `children` holds each new
/// row's commands (empty for a row that is no submenu).
fn group_twins(children: &[Vec<Option<String>>], classic: &[Option<String>], prefer_classic: bool, keep_new: &mut [bool], keep_classic: &mut [bool]) {
    let c: Vec<Option<String>> = classic.iter().map(|t| t.as_deref().map(plain_title).filter(|t| !t.is_empty())).collect();
    for (i, kids) in children.iter().enumerate() {
        let kids: Vec<String> = kids.iter().flatten().map(|t| plain_title(t)).filter(|t| !t.is_empty()).collect();
        if kids.is_empty() || !keep_new.get(i).copied().unwrap_or(false) {
            continue;
        }
        let has = |k: &String| c.iter().any(|t| t.as_ref() == Some(k));
        if prefer_classic && kids.iter().all(has) {
            keep_new[i] = false;
            continue;
        }
        for (j, t) in c.iter().enumerate() {
            if t.as_ref().is_some_and(|t| kids.contains(t)) {
                keep_classic[j] = false;
            }
        }
    }
}

/// A title as [`twins`] compares it: without access keys, case, and a trailing ellipsis.
fn plain_title(s: &str) -> String {
    strip_bracket_key(&s.replace('&', "")).trim().trim_end_matches("...").trim_end_matches('…').trim().to_lowercase()
}

/// Whether "Pin to sidebar" is offered for `items`, and how: `Some(false)` for one folder, `Some(true)` for one `.lnk` shortcut (its
/// folder is read when the row is pressed: issue 1325, a desktop shortcut to a folder could not be pinned), else `None`. Pure.
fn pin_kind(items: &[PathBuf], single_dir: bool) -> Option<bool> {
    match items {
        [_] if single_dir => Some(false),
        [p] if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) => Some(true),
        _ => None,
    }
}

/// The path "Pin to sidebar" keeps for a selection in a shell folder: a single computer of the Network folder (`\\nas`), which opens as
/// a path. A device there (a router) is no folder and has no such path, so it gets no row (issue 4348). Pure.
fn computer_to_pin(items: &[rf_win::shellfolder::ShellChild]) -> Option<PathBuf> {
    let [item] = items else { return None };
    let path = PathBuf::from(&item.parsing);
    (item.is_folder && rf_win::network::server_root(&path).is_some()).then_some(path)
}

/// Whether the shell folder `parsing` is inside a phone or a camera, so that its items can be moved away. The phone's own page lists its
/// storages, which stay where they are, as do the computers on the Network page. A device's name begins with `\\?\`. Pure.
fn holds_device_files(parsing: &str) -> bool {
    parsing.split_once(r"\\?\").is_some_and(|(_, device)| device.trim_end_matches('\\').contains('\\'))
}

/// A title without a one-letter access key in brackets at its end ("Bandizip (B)" -> "Bandizip"), with the `&` already gone. Pure.
fn strip_bracket_key(title: &str) -> &str {
    let t = title.trim_end();
    let cut = |open: char, close: char| {
        let inner = t.strip_suffix(close)?;
        let at = inner.rfind(open)?;
        let key = &inner[at + open.len_utf8()..];
        (key.chars().count() == 1 && key.chars().all(|c| c.is_alphanumeric() || c.is_ascii_punctuation())).then(|| t[..at].trim_end())
    };
    cut('(', ')').or_else(|| cut('（', '）')).unwrap_or(t)
}

/// No separator first, last, or after another one (rows were taken out between them).
fn tidy_separators(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::with_capacity(items.len());
    for it in items {
        if matches!(it, Item::Separator) && out.last().is_none_or(|l| matches!(l, Item::Separator)) {
            continue;
        }
        out.push(it);
    }
    if matches!(out.last(), Some(Item::Separator)) {
        out.pop();
    }
    out
}

#[cfg(all(test, windows))]
mod bridge_tests {
    use super::{Location, bridge_file, bridge_folder};
    use std::path::PathBuf;

    #[test]
    fn bridge_background_only_offers_the_current_local_folder() {
        let local = |letter: char| letter == 'D';
        let folder = PathBuf::from(r"D:\照片 2026");
        assert_eq!(bridge_folder(&Location::Path(folder.clone()), local), Some(&folder));
        assert!(bridge_folder(&Location::Search { root: folder.clone(), query: "jpg".into() }, local).is_none());
        assert!(bridge_folder(&Location::Library { file: folder, name: "Photos".into() }, local).is_none());
        assert!(bridge_folder(&Location::Home, local).is_none());
        for path in [r"D:relative", r"Z:\mapped", r"\\host\share", "ftp://host/a", "sftp://host/b",
            r"D:\photos.ZIP", r"D:\photos.7z\inside", r"D:\photos.001\inside"] {
            assert!(bridge_folder(&Location::Path(path.into()), local).is_none(), "{path}");
        }
    }

    #[test]
    fn bridge_only_takes_one_file_on_disk() {
        let file = PathBuf::from(r"C:\Photos\测试 选中.avif");
        let one = std::slice::from_ref(&file);
        assert_eq!(bridge_file(one, false, false), Some(&file));
        assert!(bridge_file(one, true, false).is_none());
        assert!(bridge_file(one, false, true).is_none());
        assert!(bridge_file(&[], false, false).is_none());
        assert!(bridge_file(&[file.clone(), file], false, false).is_none());
        assert!(bridge_file(&[PathBuf::from("sftp://host/a.nef")], false, false).is_none());
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::can_open_terminal;
    use std::path::Path;

    #[test]
    fn a_terminal_only_where_one_can_start() {
        let root = std::env::temp_dir().join(format!("rf-can-terminal-{}", std::process::id()));
        let named_like_an_archive = root.join("folder.zip");
        std::fs::create_dir_all(&named_like_an_archive).unwrap();
        let archive = root.join("real.zip");
        std::fs::write(&archive, b"PK").unwrap();
        assert!(can_open_terminal(&root));
        assert!(can_open_terminal(&named_like_an_archive));
        assert!(can_open_terminal(Path::new(r"C:\")));
        assert!(can_open_terminal(Path::new(r"\\server\share")));
        assert!(!can_open_terminal(&archive), "an archive's top level");
        assert!(!can_open_terminal(&archive.join("inside")), "a folder inside it");
        assert!(!can_open_terminal(Path::new("ftp://example.com/pub")));
        assert!(!can_open_terminal(Path::new(r"\\server")), "a server's list of shares");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inalterm_gets_the_folder_theme_and_language() {
        let dir = Path::new(r"C:\Users\x\a folder");
        let args = super::inalterm_args(dir, "ru-RU", crate::settings::ThemePref::Black);
        let want: Vec<std::ffi::OsString> = ["--cwd", r"C:\Users\x\a folder", "--theme", "black", "--lang", "ru-RU"].iter().map(Into::into).collect();
        assert_eq!(args, want, "the folder stays one argument, spaces and all");
    }

    #[test]
    fn only_ctrl_shift_click_opens_the_terminal_as_administrator() {
        use gpui::Modifiers;
        let held = |control, shift, alt| Modifiers { control, shift, alt, ..Default::default() };
        assert_eq!(super::wants_admin_terminal(&held(true, true, false)), !cfg!(target_os = "linux"));
        assert_eq!(super::wants_admin_terminal(&held(true, true, true)), !cfg!(target_os = "linux"));
        assert!(!super::wants_admin_terminal(&held(false, false, false)));
        assert!(!super::wants_admin_terminal(&held(true, false, false)), "Ctrl alone");
        assert!(!super::wants_admin_terminal(&held(false, true, false)), "Shift alone");
        assert!(!super::wants_admin_terminal(&held(false, false, true)));
    }
}

#[cfg(test)]
mod program_commands_tests {
    use super::{Packaged, command_key, hides, item_title, plain_title, with_packaged, without_hidden_commands};
    use crate::fluent_menu::{Item, MenuIcon, Pending};
    use crate::settings::{MenuPrefs, ProgramCommands};
    use std::rc::Rc;

    fn titles(p: &Pending) -> Vec<String> {
        match p {
            Pending::Ready(v) => v.iter().map(|it| item_title(it).unwrap_or_else(|| "-".into())).collect(),
            _ => vec!["(not ready)".into()],
        }
    }

    #[test]
    fn a_command_hidden_under_its_damaged_name_stays_hidden() {
        // issue 5498: the menu listed "�� EmEditor... ��" and Settings saved that; the row now reads "EmEditor..."
        let saved = command_key("\u{FFFD}\u{FFFD} EmEditor... \u{FFFD}\u{FFFD}", &[]).0;
        let prefs = MenuPrefs { hidden_commands: vec![saved.clone()], ..Default::default() };
        let rows = vec![Item::action("EmEditor...", MenuIcon::None, |_, _| {}), Item::action("Hashes", MenuIcon::None, |_, _| {})];
        assert_eq!(titles(&Pending::Ready(Rc::new(without_hidden_commands(rows, &prefs, &[])))), ["Hashes"]);
        // Settings tells it is the same command, so a click on it shows it again
        assert!(hides(&saved, "emeditor"));
        assert!(!hides(&saved, "hashes"));
        // damage inside a name is part of it, as before
        assert!(!hides("em\u{FFFD}editor", "emeditor"));
    }

    #[test]
    fn the_menu_lists_the_programs_commands_settings_asks_for() {
        let new = || vec![Packaged { id: 0, title: "Bandizip".into(), mnemonic: None, icon: None, enabled: true, sub: Vec::new(), family: String::new() }];
        let classic = || Pending::Ready(Rc::new(vec![Item::action("&Hashes", MenuIcon::None, |_, _| {}), Item::action("Extract here...", MenuIcon::None, |_, _| {})]));
        let mut prefs = MenuPrefs::default();
        assert_eq!(titles(&with_packaged(new(), classic(), &prefs, &[])), ["Bandizip", "-", "&Hashes", "Extract here..."]);
        prefs.program_commands = ProgramCommands::NewMenu;
        assert_eq!(titles(&with_packaged(new(), classic(), &prefs, &[])), ["Bandizip"]);
        prefs.program_commands = ProgramCommands::Classic;
        assert_eq!(titles(&with_packaged(new(), classic(), &prefs, &[])), ["&Hashes", "Extract here..."]);
        // hidden one by one, whatever their access keys and ellipsis
        prefs.program_commands = ProgramCommands::Both;
        prefs.hidden_commands = vec![plain_title("Hashes"), plain_title("bandizip")];
        assert_eq!(titles(&with_packaged(new(), classic(), &prefs, &[])), ["Extract here..."]);
        assert_eq!(plain_title("E&xtract here…"), "extract here");
        // the sidebar's menu leaves them out too, and no separator is left hanging where one was
        let rows = vec![Item::action("&Hashes", MenuIcon::None, |_, _| {}), Item::Separator, Item::action("Extract here...", MenuIcon::None, |_, _| {})];
        assert_eq!(titles(&Pending::Ready(Rc::new(without_hidden_commands(rows, &prefs, &[])))), ["Extract here..."]);
    }

    #[test]
    fn a_command_is_the_same_whatever_file_it_names() {
        use super::{command_key, variable_names};
        use std::path::{Path, PathBuf};
        let song = variable_names(&[PathBuf::from(r"E:\Music\03. Dragon Valley.flac")], Path::new(r"E:\Music"));
        let other = variable_names(&[PathBuf::from(r"C:\x\notes.txt")], Path::new(r"C:\x"));
        assert_eq!(command_key("Comprimir a \"03. Dragon Valley.zip\"", &song), command_key("Comprimir a \"notes.zip\"", &other));
        assert_eq!(command_key("Comprimir a \"03. Dragon Valley.zip\"", &song).1, "Comprimir a \"….zip\"");
        // .zip and .7z stay two commands
        assert_ne!(command_key("Comprimir a \"notes.zip\"", &other).0, command_key("Comprimir a \"notes.7z\"", &other).0);
        // a name the program cut short
        let long = variable_names(&[PathBuf::from(r"E:\strata-engine-0.1.58-windows-x86_64.tar.gz")], Path::new(r"E:\"));
        assert_eq!(command_key("Extraer en strata-engine-0.1.58-win...\\", &long).1, "Extraer en …\\");
        // a command without the item's name is left as it is
        assert_eq!(command_key("&Hashes", &song), ("hashes".to_string(), "Hashes".to_string()));
    }

    #[test]
    fn a_hidden_command_stays_hidden_whatever_the_folder_is_called() {
        use super::{command_key, variable_names};
        use std::path::{Path, PathBuf};
        let folder = |name: &str| variable_names(&[Path::new("C:/Demo").join(name)], Path::new("C:/Demo"));
        let left = |title: &str, saved: &str, name: &str| {
            let prefs = MenuPrefs { hidden_commands: vec![saved.to_string()], ..Default::default() };
            let row = vec![Item::action(title.to_string(), MenuIcon::None, |_, _| {})];
            titles(&Pending::Ready(Rc::new(without_hidden_commands(row, &prefs, &folder(name))))).len()
        };
        // the name is a piece of a word of the command
        assert_eq!(left("Restore previous &versions", "restore previous versions", "version"), 0);
        assert_eq!(command_key("Restore previous versions", &folder("version")).1, "Restore previous versions");
        // the name is a whole word of it
        assert_eq!(left("Include in library", "include in library", "library"), 0);
        // a command that does name its item, hidden on one item, stays hidden on the others
        let saved = command_key("Compress to \"version.zip\"", &folder("version")).0;
        assert_eq!(left("Compress to \"version.zip\"", &saved, "version"), 0);
        assert_eq!(left("Compress to \"reports.zip\"", &saved, "reports"), 0);
        assert_eq!(left("Compress to \"reports.7z\"", &saved, "reports"), 1);
        // a language that writes no space beside the name
        let song = variable_names(&[PathBuf::from("C:/Demo/song.txt")], Path::new("C:/Demo"));
        assert_eq!(command_key("压缩到song.zip", &song).1, "压缩到….zip");
    }
}

#[cfg(test)]
mod twin_tests {
    use super::twins;

    fn t(names: &[&str]) -> Vec<Option<String>> {
        names.iter().map(|n| (!n.is_empty()).then(|| n.to_string())).collect()
    }

    #[test]
    fn a_command_in_both_menus_is_listed_once() {
        let new = t(&["NanaZip", "Edit with Notepad++"]);
        let classic = t(&["&NanaZip", "", "Git Sync...", "TortoiseGit"]);
        // by default the new menu's entry stays, as in Windows' own first menu
        assert_eq!(twins(&new, &classic, false), (vec![true, true], vec![false, true, true, true]));
        // the setting keeps the classic one
        assert_eq!(twins(&new, &classic, true), (vec![false, true], vec![true, true, true, true]));
        // names that only look alike are two commands
        assert_eq!(twins(&t(&["Open"]), &t(&["Open with Code"]), false), (vec![true], vec![true]));
        // an ellipsis and the case are not a difference; separators never count as twins
        assert_eq!(twins(&t(&["Share…", ""]), &t(&["share...", ""]), false), (vec![true, true], vec![false, true]));
        // issue 902: an East Asian menu writes the access key after the title
        assert_eq!(twins(&t(&["Bandizip"]), &t(&["Bandizip(&B)"]), false), (vec![true], vec![false]));
        assert_eq!(twins(&t(&["Bandizip"]), &t(&["Bandizip (&B)"]), false), (vec![true], vec![false]));
        assert_eq!(twins(&t(&["Tool"]), &t(&["Tool(&`)"]), false), (vec![true], vec![false]));
        // (a real word in brackets is no access key)
        assert_eq!(twins(&t(&["Open"]), &t(&["Open (new)"]), false), (vec![true], vec![true]));
    }

    /// Issue 902 again (Bandizip 7.47): the new menu groups its commands under one "Bandizip" submenu while the classic menu lists the
    /// same commands one by one; they were both shown. The submenu stays and its commands leave the classic part, or with the setting
    /// the classic rows stay and the submenu goes (only when every one of its commands is there).
    #[test]
    fn a_submenu_whose_commands_the_classic_menu_lists_is_shown_once() {
        use super::group_twins;
        let classic = t(&["Extract Here(&E)", "Extract to \"a\\\"(&X)", "Open with Bandizip(&O)", "", "TortoiseGit"]);
        let children = vec![Vec::new(), t(&["Extract Here", "Extract to \"a\\\"", "Open with Bandizip"])];
        let (mut keep_new, mut keep_classic) = (vec![true, true], vec![true; 5]);
        group_twins(&children, &classic, false, &mut keep_new, &mut keep_classic);
        assert_eq!((keep_new, keep_classic), (vec![true, true], vec![false, false, false, true, true]));
        let (mut keep_new, mut keep_classic) = (vec![true, true], vec![true; 5]);
        group_twins(&children, &classic, true, &mut keep_new, &mut keep_classic);
        assert_eq!((keep_new, keep_classic), (vec![true, false], vec![true; 5]));
        // a submenu with a command the classic menu lacks stays with the setting too; only its twins leave the classic part
        let children = vec![t(&["Extract Here", "Compress"])];
        let (mut keep_new, mut keep_classic) = (vec![true], vec![true; 5]);
        group_twins(&children, &classic, true, &mut keep_new, &mut keep_classic);
        assert_eq!((keep_new, keep_classic), (vec![true], vec![false, true, true, true, true]));
    }
}

/// An entry of the SendTo folder with its icon (read on the shell's worker thread).
type SendTarget = (rf_win::sendto::Target, Option<rf_win::thumbs::Bgra>);

/// The SendTo folder's entries with their icons, kept from one right click to the next: reading them took about 100 ms on every
/// click. Read again when the folder's modification time changes (an entry added, removed or renamed). Call on a thread with
/// COM initialised (the names come from the shell); this one initialises it itself, so any background thread may call it.
fn send_to_targets() -> Vec<SendTarget> {
    rf_win::shell::ensure_com();
    type Cache = Option<(std::time::SystemTime, Vec<SendTarget>)>;
    static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(None);
    let stamp = rf_win::sendto::folder().and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(stamp), Some((kept, targets))) = (stamp, cache.as_ref())
        && stamp == *kept
    {
        return targets.clone();
    }
    let targets: Vec<SendTarget> = rf_win::sendto::targets()
        .into_iter()
        .map(|t| {
            let icon = rf_win::thumbs::get_image(&t.path, 32, rf_win::thumbs::Kind::Icon).ok();
            (t, icon)
        })
        .collect();
    *cache = stamp.map(|s| (s, targets.clone()));
    targets
}

/// The menu has "Send to" for these items: the setting is on and they are files of one folder on disk (not members of an archive, not
/// on an FTP server: a drop needs the shell's own items of real files).
fn send_to_fits(items: &[PathBuf], cx: &App) -> bool {
    let Some(parent) = items.first().and_then(|p| p.parent()) else { return false };
    cx.global::<crate::settings::Settings>().menu.send_to
        && !rf_win::ftp::is_remote(parent)
        && items.iter().all(|p| p.parent() == Some(parent) && !(crate::archive_view::split(p).is_some() && !p.exists()))
}

/// The drives of "Send to" with the icon each row draws: Windows' own from `images` (the Explorer look) when it is there, else ours.
fn drive_icons(drives: Vec<(PathBuf, String, L)>, images: Option<&Entity<crate::image_cache::ImageCache>>, cx: &mut App) -> Vec<(PathBuf, String, MenuIcon)> {
    drives
        .into_iter()
        .map(|(root, name, l)| {
            let own = images.and_then(|im| im.update(cx, |c, cx| c.shell_icon_ui(&root.to_string_lossy(), 16, cx)));
            (root, name, own.map_or_else(|| icon(l), MenuIcon::Image))
        })
        .collect()
}

/// The "Send to" submenu: the SendTo folder's entries, then the removable and network drives, as Explorer's menu has them. A click
/// drops the items on the entry (a copy or a link, never a move), on the shell's worker thread.
fn send_to_items(targets: Vec<SendTarget>, drives: Vec<(PathBuf, String, MenuIcon)>, items: Vec<PathBuf>) -> Pending {
    let send = |target: PathBuf, items: Vec<PathBuf>| {
        move |_: &mut Window, _: &mut App| {
            let (target, items) = (target.clone(), items.clone());
            rf_win::sta::run(move |owner| {
                if let Err(e) = rf_win::sendto::send(owner, &target, &items) {
                    log::warn!("send to {}: {e:#}", target.display());
                }
            });
        }
    };
    let mut out: Vec<Item> = targets
        .into_iter()
        .map(|(t, picture)| {
            let picture = picture.as_ref().and_then(crate::image_cache::to_render_image).map(MenuIcon::Image).unwrap_or_else(|| icon(L::Send));
            Item::action(t.name, picture, send(t.path, items.clone()))
        })
        .collect();
    if !drives.is_empty() {
        if !out.is_empty() {
            out.push(Item::Separator);
        }
        out.extend(drives.into_iter().map(|(root, name, picture)| Item::action(name, picture, send(root, items.clone()))));
    }
    if out.is_empty() {
        out.push(Item::action(t!("Boş"), icon(L::Send), |_, _| {}).enabled(false));
    }
    Pending::Ready(Rc::new(out))
}

/// "Open with", with the user's own programs for the file's type first (in their order), then what Windows offers. Without a list
/// for the type the submenu is Windows' alone. The programs are there also when the shell's part failed.
///
/// The handlers come from `rf_win::openwith` (issue 2115, 2756): Windows' own association
/// handlers, asked on a background thread, so this submenu no longer waits for the menu's shell
/// work. The shell's classic "Open with" (the `openas` submenu) is not used any more: it was a
/// submenu the shell fills when it opens, at the end of that work, which is what left it on
/// "Loading…" (issue 2115).
/// `others` (Linux): the programs of "Choose another app", which is then their submenu.
fn open_with_pending(me: &Me, own: Vec<OwnProgram>, ext: Option<String>, apps: Vec<rf_win::openwith::App>, others: Vec<rf_win::openwith::App>, items: Vec<PathBuf>, cx: &mut App) -> Pending {
    let mut rows: Vec<Item> = own
        .into_iter()
        .map(|(program, picture)| {
            let picture = picture.as_ref().and_then(crate::image_cache::to_render_image).map(MenuIcon::Image).unwrap_or_else(|| icon(L::AppWindow));
            let label = rf_core::openrules::program_label(&program);
            Item::action(label, picture, act(me, move |v, window, cx| v.open_selection_in(program.clone(), window, cx)))
        })
        .collect();
    match &ext {
        Some(ext) => {
            if !apps.is_empty() && !rows.is_empty() {
                rows.push(Item::Separator);
            }
            for app in &apps {
                rows.push(open_with_row(app, ext.clone(), items.clone(), cx));
            }
        }
        None => {}
    }
    if let (false, Some(ext)) = (others.is_empty(), ext.as_ref()) {
        let rows_of_others: Vec<Item> = others.iter().map(|app| open_with_row(app, ext.clone(), items.clone(), cx)).collect();
        rows.push(Item::sub(t!("Başka bir uygulama seç"), icon(L::LayoutGrid), rows_of_others));
    } else {
        rows.push(Item::action(t!("Başka bir uygulama seç"), icon(L::LayoutGrid), act(me, |v, _, cx| v.open_with(cx))));
    }
    Pending::Ready(Rc::new(rows))
}

/// One program's row of "Open with": it opens `items` with that program.
fn open_with_row(app: &rf_win::openwith::App, ext: String, items: Vec<PathBuf>, cx: &mut App) -> Item {
    // (opened by the handler's identity, never by its name: two programs can share one, issue 3725)
    let id = app.id.clone();
    let picture = app.icon.as_ref().map(|i| fluent_menu::shell_menu_icon(i, cx)).unwrap_or_else(|| icon(L::AppWindow));
    Item::action(app.name.clone(), picture, move |_, cx| {
        let (ext, id, items) = (ext.clone(), id.clone(), items.clone());
        // an item inside an archive is extracted first (issue 2995)
        crate::archive_view::with_real_items(cx, items, move |real| {
            rf_win::sta::run(move |_| {
                match rf_win::openwith::invoke(&ext, &id, &real) {
                    Ok(()) => real.iter().for_each(|f| rf_win::openrules::note_opened(f)),
                    Err(e) => log::warn!("open with {id:?}: {e:#}"),
                }
            });
            Ok(())
        });
    })
}

/// Turns the shell menu into our three lazy lists: "Show more options" (what is left after
/// hiding our own commands), "Open with" and "New".
/// Whether `it` is the shell's own "Send to" submenu: its entries are the SendTo folder's, `ours` (the menu's own "Send to" lists
/// them already; issue 273: it was there twice). Told by the entries, as the submenu has no verb and its name is Windows' language.
fn is_shells_send_to(it: &ShellItem, ours: &[String]) -> bool {
    if ours.is_empty() || it.children.is_empty() || !it.verb.is_empty() {
        return false;
    }
    let plain = |s: &str| s.replace('&', "").trim().to_lowercase();
    let names: Vec<String> = ours.iter().map(|n| plain(n)).collect();
    let hits = it.children.iter().filter(|c| !c.separator && names.contains(&plain(&c.label))).count();
    hits >= 2.min(names.len()) && hits * 2 >= names.len().min(it.children.iter().filter(|c| !c.separator).count())
}

#[cfg(test)]
mod send_to_tests {
    use super::{ShellItem, is_shells_send_to};

    fn item(label: &str, verb: &str, children: Vec<ShellItem>) -> ShellItem {
        ShellItem { id: 0, label: label.into(), hint: None, mnemonic: None, verb: verb.into(), icon: None, enabled: true, checked: false, separator: false, children, deferred: None }
    }

    #[test]
    fn the_shells_send_to_is_told_by_its_entries_whatever_its_language() {
        let ours = vec!["Mail recipient".to_string(), "Desktop (create shortcut)".to_string(), "Documents".to_string()];
        let kids = |names: &[&str]| names.iter().map(|n| item(n, "", vec![])).collect::<Vec<_>>();
        let send_to = item("Wy&ślij do", "", kids(&["&Mail recipient", "Desktop (create shortcut)", "Documents", "USB (E:)"]));
        assert!(is_shells_send_to(&send_to, &ours));
        let other = item("Bandizip", "", kids(&["Extract here", "Documents"]));
        assert!(!is_shells_send_to(&other, &ours), "one name in common is not enough");
        assert!(!is_shells_send_to(&send_to, &[]), "no menu of our own: the shell's stays");
        let verb = item("Something", "openas", kids(&["Mail recipient", "Documents"]));
        assert!(!is_shells_send_to(&verb, &ours));
    }
}

fn split_shell_items(me: &Me, session: u64, shell: Vec<ShellItem>, background: bool, send_to_names: &[String], cx: &mut App) -> (Pending, Pending, Pending) {
    let is_hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
    let has_child_verb = |it: &ShellItem, verb: &str| it.children.iter().any(|c| c.verb.eq_ignore_ascii_case(verb));

    let mut more_src = Vec::new();
    let mut new: Option<Vec<ShellItem>> = None;
    for it in shell {
        // The shell's "Open with" (the `openas` rows): ours now, read from `rf_win::openwith`
        // on its own thread (issue 2115, 2756). Drop it here so it is not listed twice; the
        // returned `open_with` pending is unused by the caller.
        if it.verb.eq_ignore_ascii_case("openas") || (!it.children.is_empty() && has_child_verb(&it, "openas")) {
            continue;
        }
        if !it.children.is_empty() && has_child_verb(&it, "NewFolder") {
            new = Some(it.children.clone());
            continue;
        }
        if is_hidden(&it) || is_shells_send_to(&it, send_to_names) {
            continue;
        }
        more_src.push(it);
    }
    let more = to_items(me, session, &tidy(more_src), cx);

    let open_with = Pending::Failed;
    let new = match new.filter(|_| background) {
        Some(v) => {
            // ours for Folder and Text (inline rename), the shell for every other template; Folder and Shortcut first, then the
            // kinds of file by name (`new_menu_order`)
            let mut rest: Vec<ShellItem> = v
                .into_iter()
                .filter(|c| !c.separator && !c.verb.eq_ignore_ascii_case("NewFolder") && !c.verb.eq_ignore_ascii_case(".txt"))
                .collect();
            let link = rest.iter().position(|c| c.verb.eq_ignore_ascii_case("NewLink")).map(|i| rest.remove(i));
            let mut items = vec![own_new_folder(me), own_new_many(me)];
            if let Some(link) = link {
                items.extend(to_items(me, session, std::slice::from_ref(&link), cx));
            }
            items.push(Item::Separator);
            let labels: Vec<&str> = rest.iter().map(|c| c.label.as_str()).collect();
            let order = new_menu_order(&labels, t!("Metin belgesi"));
            let mut shell: Vec<Option<Item>> = to_items(me, session, &rest, cx).into_iter().map(Some).collect();
            for o in order {
                match o {
                    Some(i) => items.extend(shell.get_mut(i).and_then(Option::take)),
                    None => items.push(own_new_text(me)),
                }
            }
            Pending::Ready(Rc::new(items))
        }
        None => Pending::Failed,
    };
    (Pending::Ready(Rc::new(more)), open_with, new)
}

/// No leading/trailing/double separators.
fn tidy(items: Vec<ShellItem>) -> Vec<ShellItem> {
    let mut out: Vec<ShellItem> = Vec::with_capacity(items.len());
    for it in items {
        if it.separator && out.last().is_none_or(|l| l.separator) {
            continue;
        }
        out.push(it);
    }
    while out.last().is_some_and(|l| l.separator) {
        out.pop();
    }
    out
}

/// The item's own names, which programs write into their commands, as the file list's menu takes them out (`variable_names`).
/// The extension all these files have, in small letters; empty when they differ or have none. For
/// [`fluent_menu::MenuView::expect_rows`].
pub(crate) fn file_type_of(items: &[PathBuf]) -> String {
    let ext = |p: &PathBuf| p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Some(first) = items.first().map(ext) else { return String::new() };
    if items.iter().all(|p| ext(p) == first) { first } else { String::new() }
}

pub(crate) fn names_of_target(target: &ShellTarget) -> Vec<String> {
    match target {
        ShellTarget::One(p) | ShellTarget::Background(p) | ShellTarget::Desktop(p) => variable_names(std::slice::from_ref(p), p.parent().unwrap_or(p)),
        ShellTarget::Items(list) => variable_names(list, list.first().and_then(|p| p.parent()).unwrap_or(std::path::Path::new(""))),
    }
}

/// Fills the "more" submenu of an open menu with the shell's items for `target` (sidebar,
/// drives…); `me` receives "Rename" if the shell asks for it. `own_scan`: the menu has our "Scan with RustyTree" row.
pub fn load_shell_more(menu: WeakEntity<fluent_menu::MenuView>, target: ShellTarget, own_scan: bool, me: Me, cx: &mut App) {
    let inline = !cx.global::<crate::settings::Settings>().menu.shell_submenu;
    // When shell extensions are listed inline, hold "more" back before `present_menu` runs (the popup waits up to
    // `SHELL_WAIT` whenever a "more" row is present), so a slow shell never flashes "Show more options" first.
    if inline && let Some(m) = menu.upgrade() {
        m.update(cx, |m, _| m.hold_back("more"));
    }
    let _ = menu.update(cx, |m, _| m.expect_rows("sidebar", String::new()));
    let names = names_of_target(&target);
    let (tx, rx) = oneshot::channel();
    rf_win::sta::run_menu(move |owner| {
        let _ = tx.send(rf_win::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
    });
    cx.spawn(async move |cx| {
        let r = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
        let _ = cx.update(|cx| {
            let pending = match r {
                Ok((session, shell)) => {
                    let is_hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
                    let keep: Vec<ShellItem> = shell.into_iter().filter(|it| !is_hidden(it) && !(own_scan && is_rustytree_entry(it))).collect();
                    let items = to_items(&me, session, &tidy(keep), cx);
                    Pending::Ready(Rc::new(without_hidden_commands(items, &cx.global::<crate::settings::Settings>().menu, &names)))
                }
                Err(e) => {
                    log::warn!("shell menu: {e}");
                    Pending::Failed
                }
            };
            let has_items = matches!(&pending, Pending::Ready(v) if !v.is_empty());
            if let Some(m) = menu.upgrade() {
                m.update(cx, |m, cx| {
                    m.set_pending("more", pending, cx);
                    // Settings: shell extensions listed in the menu itself, not in a submenu
                    if inline && has_items {
                        m.inline_pending("more", cx);
                    }
                });
            }
        });
    })
    .detach();
}

fn to_items(me: &Me, session: u64, items: &[ShellItem], cx: &mut App) -> Vec<Item> {
    items
        .iter()
        .map(|it| {
            if it.separator {
                return Item::Separator;
            }
            let icon = it.icon.as_ref().map(|i| fluent_menu::shell_menu_icon(i, cx)).unwrap_or(MenuIcon::None);
            // a submenu the worker fills a moment later ("Cast to device"): "Loading…" if it is opened before
            if let Some(&key) = it.deferred.and_then(|k| DEFERRED_KEYS.get(k as usize)) {
                return Item::Sub { hint: None, mnemonic: it.mnemonic, label: it.label.clone().into(), icon, items: Sub::Pending { key, fallback: None }, click: None };
            }
            if !it.children.is_empty() {
                return Item::Sub { hint: None, mnemonic: it.mnemonic, label: it.label.clone().into(), icon, items: Sub::Items(Rc::new(to_items(me, session, &tidy(it.children.clone()), cx))), click: None };
            }
            let (id, me) = (it.id, me.clone());
            let mut item = Item::action(it.label.clone(), icon, move |_, cx| invoke_shell(&me, session, id, cx)).enabled(it.enabled).checked(it.checked).mnemonic(it.mnemonic);
            if let Some(h) = &it.hint {
                item = item.hint(h.clone());
            }
            item
        })
        .collect()
}

fn invoke_shell(me: &Me, session: u64, id: u32, cx: &mut App) {
    let (tx, rx) = oneshot::channel();
    let dir = me.upgrade().and_then(|v| v.read(cx).current_dir());
    rf_win::sta::run_menu(move |owner| {
        let r = rf_win::ctxmenu::invoke(owner, session, id, cursor());
        if let Err(e) = &r {
            log::warn!("shell command: {e:#}");
        }
        // (a command of Windows' own changes the folder behind our back: as in `show_native_menu`)
        let touched = matches!(r, Ok(MenuOutcome::Invoked(_) | MenuOutcome::NewFile(_))).then(|| dir.map(|d| crate::status_center::within(&[d]))).flatten();
        let _ = tx.send((r.ok(), touched));
    });
    let me = me.clone();
    cx.spawn(async move |cx| {
        let (outcome, touched) = match rx.await {
            Ok((o, t)) => (Ok(o), t),
            Err(e) => (Err(e), None),
        };
        if let Some(t) = &touched {
            cx.update(|cx| crate::workspace::reread_touched(t, cx));
        }
        let _ = me.update(cx, |v, cx| {
            let shell_folder = matches!(v.location(), Location::Shell { .. });
            match outcome {
                // a phone's folder has no inline rename here
                Ok(Some(MenuOutcome::Rename)) if !shell_folder => {
                    v.request_rename();
                    cx.notify();
                }
                // what the shell did on a device (a deletion, a new folder) isn't watched: list again
                Ok(Some(MenuOutcome::Invoked(_) | MenuOutcome::Rename)) if shell_folder => v.refresh(cx),
                Ok(Some(MenuOutcome::OpenLocation(target))) => v.show_location(&target, cx),
                // New > Word document and the other kinds Windows makes: selected, and its rename box as for a text file (issue 7966).
                // Not when the menu was another folder's, or this view went elsewhere meanwhile.
                Ok(Some(MenuOutcome::NewFile(path))) if path.parent().is_some_and(|d| v.current_dir().is_some_and(|c| c == d)) => {
                    let open_rename = crate::settings::starts_rename_after_create(cx.global::<crate::settings::Settings>());
                    v.expect_new_item(path.file_name().map(|n| n.to_string_lossy().into_owned()), open_rename, cx);
                }
                _ => {}
            }
        });
    })
    .detach();
}

#[cfg(windows)]
pub(crate) fn shift_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    WITH_OPTIONS.with(|w| w.get()) || unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

thread_local! {
    /// Set while [`with_options`] runs a row: the row takes it as Shift held.
    static WITH_OPTIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a menu row as a Shift+click does: a convert row opens its settings dialog instead of converting at once. The convert ring
/// uses it for a slice that was held (`convert_ring::HOLD_MS`).
pub(crate) fn with_options<R>(f: impl FnOnce() -> R) -> R {
    WITH_OPTIONS.with(|w| w.set(true));
    let r = f();
    WITH_OPTIONS.with(|w| w.set(false));
    r
}

#[cfg(not(windows))]
pub(crate) fn shift_down() -> bool {
    WITH_OPTIONS.with(|w| w.get())
}

impl FolderView {
    /// Linux: the rows that open the network place `uri` elsewhere than here; it is connected first.
    #[cfg(target_os = "linux")]
    fn network_place_rows(&self, uri: String, me: &WeakEntity<FolderView>, cx: &App) -> Vec<Item> {
        let mut rows = Vec::new();
        let mp = cx.global::<crate::settings::Settings>().menu.clone();
        let open = |event: fn(Location) -> FolderEvent| {
            let uri = uri.clone();
            act(me, move |_, _, cx| cx.emit(FolderEvent::ConnectNetwork(uri.clone(), Some(event))))
        };
        if mp.open_in_new_tab {
            rows.push(Item::action(t!("Yeni sekmede aç"), icon(L::SquarePlus), open(FolderEvent::OpenInNewTab)).hint(crate::keymap_editor::menu_keys("Shift+Enter", cx)));
        }
        if mp.open_in_background_tab {
            rows.push(Item::action(t!("Yeni sekmede arka planda aç"), icon(L::SquarePlus), open(FolderEvent::OpenInBackgroundTab)));
        }
        if mp.open_in_new_window {
            rows.push(Item::action(t!("Yeni pencerede aç"), icon(L::AppWindow), open(FolderEvent::OpenInNewWindow)));
        }
        if self.dual {
            rows.push(Item::action(t!("Diğer panelde aç"), icon(L::Columns2), open(FolderEvent::OpenInOtherPane)));
        }
        rows
    }

    /// Right-click in a shell folder (a phone, Libraries…): our menu, filled with the shell's
    /// own commands for the selection or the folder (found by parsing names, as they have no
    /// path). Shift gives the classic menu instead, like elsewhere.
    fn show_shell_fluent_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Location::Shell { parsing, .. } = self.location().clone() else { return };
        let mut sel: Vec<u32> = self.selected.iter().copied().collect();
        sel.sort_unstable();
        let items: Vec<PathBuf> = if background { Vec::new() } else { sel.iter().filter_map(|&i| self.shell_items.get(i as usize)).map(|c| PathBuf::from(&c.parsing)).collect() };
        let background = items.is_empty();
        let me = cx.entity().downgrade();
        let mut menu = Menu::default();
        if !background {
            // (Windows gives this menu no Cut of its own, though File Explorer shows one: issue 7836)
            if holds_device_files(&parsing) {
                menu.quick.push(Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), true, act(&me, |v, w, cx| v.copy_to_clipboard(Transfer::Move, w, cx))).keys("Ctrl+X"));
            }
            menu.quick.push(Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, act(&me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))).keys("Ctrl+C"));
            // a computer of the Linux Network view: the rows a folder has for opening elsewhere (no shell adds them there)
            #[cfg(target_os = "linux")]
            if let Some(uri) = self.selected_network_place() {
                menu.items.extend(self.network_place_rows(uri, &me, cx));
            }
            // (Windows' own "Pin to quick access" pins into File Explorer, not into our sidebar: issue 4348)
            if cx.global::<crate::settings::Settings>().menu.pin && let Some(computer) = computer_to_pin(&self.selection_shell()) {
                menu.items.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(&me, move |v, _, cx| v.pin(computer.clone(), cx))));
            }
            menu.items.push(Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None });
        } else {
            // view, sort and group on the folder background, as in a disk folder (issue 1084: a phone's folder had no way to sort)
            let mp = cx.global::<crate::settings::Settings>().menu.clone();
            menu.items.push(Item::sub(t!("Sayfa düzeni"), icon(L::LayoutGrid), layout_items(&me, self.view_mode, self.grid_style, cx)));
            let mut sort_menu = sort_items(&me, self.sort, self.sort_offers(cx), self.property_sort_items(&me, cx));
            if self.can_pin_folder_layout(cx) {
                sort_menu.push(Item::Separator);
                sort_menu.push(
                    Item::action(t!("Bu klasörün düzenini koru"), icon(L::Pin), act(&me, |v, _, cx| v.toggle_pin_folder_layout(cx)))
                        .checked(self.is_folder_layout_pinned(cx)),
                );
            }
            menu.items.push(Item::sub(t!("Sırala"), icon(L::ArrowUpDown), sort_menu));
            let mut group_menu = group_items(&me, self.group, self.items_have_paths());
            group_menu.extend(self.property_group_items(&me, cx));
            if self.can_pin_folder_layout(cx) {
                group_menu.push(Item::Separator);
                group_menu.push(
                    Item::action(t!("Bu klasörün düzenini koru"), icon(L::Pin), act(&me, |v, _, cx| v.toggle_pin_folder_layout(cx)))
                        .checked(self.is_folder_layout_pinned(cx)),
                );
            }
            menu.items.push(Item::sub(t!("Gruplandır"), icon(L::ListTree), group_menu));
            if mp.refresh {
                menu.items.push(Item::action(t!("Yenile"), icon(L::RotateCw), act(&me, |v, _, cx| v.refresh(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+R", cx)));
            }
            if mp.select {
                menu.items.push(Item::sub(t!("Seç"), icon(L::SquareCheck), select_items(&me, !self.selected.is_empty(), self.is_compared(), cx)));
            }
            if mp.show_hidden {
                menu.items.push(
                    Item::action(t!("Gizli öğeleri göster"), icon(L::Eye), act(&me, |v, _, cx| v.toggle_hidden(cx)))
                        .checked(self.filter.show_hidden)
                        .hint(crate::keymap_editor::menu_keys("Ctrl+H", cx)),
                );
            }
            menu.items.push(Item::Separator);
            menu.items.push(Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None });
            own_access_keys(&mut menu.items);
        }
        // on the background "more" is held back until non-empty shell verbs arrive, so virtual folders with no background menu never
        // flash "Show more options" or leave a failed placeholder at the end (issues 368, 1084)
        let menu_view = if background {
            fluent_menu::show_context_holding(menu, window.mouse_position(), "more", window, cx)
        } else {
            fluent_menu::show_context(menu, window.mouse_position(), window, cx)
        };
        menu_view.update(cx, |m, _| m.expect_rows(if background { "device background" } else { "device items" }, String::new()));
        let target = match items.as_slice() {
            [] => ShellTarget::Background(PathBuf::from(&parsing)),
            [one] => ShellTarget::One(one.clone()),
            _ => ShellTarget::Items(items),
        };
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run_menu(move |owner| {
            let _ = tx.send(rf_win::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
        });
        let menu_weak = menu_view.downgrade();
        cx.spawn(async move |_, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
            let _ = cx.update(|cx| {
                let more = match result {
                    Ok((session, shell)) => Pending::Ready(Rc::new(to_items(&me, session, &tidy(shell), cx))),
                    Err(e) => {
                        log::info!("shell folder menu: {e}");
                        Pending::Failed
                    }
                };
                if let Some(m) = menu_weak.upgrade() {
                    m.update(cx, |m, cx| {
                        m.set_pending("more", more, cx);
                        m.inline_pending("more", cx);
                    });
                }
            });
        })
        .detach();
    }
}

/// "Set as desktop background" for the picture `p`: a file window's row and the desktop's own.
pub(crate) fn background_item(p: PathBuf) -> Item {
    Item::action(t!("Masaüstü arka planı yap"), MenuIcon::Lucide(L::Monitor), move |_, _| {
        let p = p.clone();
        std::thread::spawn(move || {
            // A picture inside an archive has no file of its own: Windows was given the path inside the archive, could not
            // read it and left a plain colour (the background turned purple and pink). It is
            // extracted first, into the app's own folder (not the temp folder, which is cleaned after two days: the
            // background must still be there next week).
            let Some(real) = wallpaper_file(&p) else {
                log::warn!("wallpaper: the picture could not be extracted from its archive");
                return;
            };
            if let Err(e) = rf_win::fileactions::set_wallpaper(&real) {
                log::warn!("wallpaper: {e:#}");
            }
        });
    })
}

/// The file to make the desktop background of `p`: `p` itself, or for a picture inside an archive a copy of it in the app's
/// `wallpapers` folder (one file per name, replaced when the same name is chosen again). Blocks (extraction): a worker thread.
fn wallpaper_file(p: &std::path::Path) -> Option<std::path::PathBuf> {
    if p.exists() || crate::archive_view::split(p).is_none() {
        return Some(p.to_path_buf());
    }
    let extracted = crate::archive_view::real_copy(p)?;
    let dir = crate::settings::app_dir()?.join("wallpapers");
    std::fs::create_dir_all(&dir).ok()?;
    let to = dir.join(p.file_name()?);
    std::fs::copy(&extracted, &to).ok()?;
    Some(to)
}

#[cfg(test)]
mod new_menu_tests {
    /// The New menu's kinds of file go by their names, ours among the shell's (issue 369).
    #[test]
    fn the_new_menu_lists_kinds_of_file_by_name() {
        use super::new_menu_order;
        // as the shell gives them: by extension
        let shell = ["Bit eşlem resmi", "CorelDRAW 2026 Graphic", "Google Docs", "Sıkıştırılmış Klasör", "akıllı not"];
        let order = new_menu_order(&shell, "Metin belgesi");
        let names: Vec<&str> = order.iter().map(|o| o.map_or("Metin belgesi", |i| shell[i])).collect();
        assert_eq!(names, ["akıllı not", "Bit eşlem resmi", "CorelDRAW 2026 Graphic", "Google Docs", "Metin belgesi", "Sıkıştırılmış Klasör"]);
        assert_eq!(new_menu_order(&[], "Text document"), [None], "no templates: ours alone");
    }
}

/// The More menu's commands, by the keys the toolbar knows them by (`MORE_EXIT` is the menu's own Exit).
pub const MORE_KEYS: [&str; 9] = ["undo", "redo", "selectall", "selectnone", "invertsel", "selectsame", "props", "settings", MORE_EXIT];
/// The key of the More menu's Exit: listed in `toolbar_hidden` when it is turned off (issue 443).
pub const MORE_EXIT: &str = "more-exit";
/// A command left out of the More menu by the user is listed in `toolbar_hidden` under this prefix ("more:undo"); Exit keeps its own
/// key, `MORE_EXIT`.
pub const MORE_HIDE_PREFIX: &str = "more:";

/// Whether the More menu leaves the command `key` out: a command that stands on the toolbar as a button of its own is not asked for
/// there a second time (issue 402), as Explorer's "See more" has only what its bar has no room for (the bar hidden: all of them);
/// Exit, when it is turned off (issue 443).
pub fn more_left_out(st: &crate::settings::Settings, key: &str) -> bool {
    // hidden from the menu by name (issue 406: a command switched off on the bar fell into More, and some wanted it gone)
    if st.toolbar_hidden.iter().any(|h| h.strip_prefix(MORE_HIDE_PREFIX) == Some(key)) {
        return true;
    }
    match key {
        MORE_EXIT => st.toolbar_hidden.iter().any(|h| h == key),
        // (on the bar unless hidden, in either look)
        "props" => st.show_toolbar && !st.toolbar_hidden.iter().any(|h| h == key),
        // (Settings as a button stands in the address row, which every page has)
        _ => st.show_toolbar && st.toolbar_extra.iter().any(|h| h == key),
    }
}

/// The More menu would have nothing in it: its button is not drawn (issue 443).
/// Whether two labels fit side by side in one row of the menu, as the two halves of an `Item::Pair`: each half has about half the
/// menu's text width beside its icon. Counted in characters (the menu's font is not measured here); a wide character (CJK) counts
/// as two. Pure.
pub(crate) fn pair_fits(left: &str, right: &str) -> bool {
    let width = |s: &str| s.chars().map(|c| if (c as u32) >= 0x1100 && !c.is_ascii() && c.len_utf8() >= 3 { 2 } else { 1 }).sum::<usize>();
    width(left) <= 11 && width(right) <= 11
}

#[cfg(test)]
pub fn more_is_empty(st: &crate::settings::Settings) -> bool {
    MORE_KEYS.iter().all(|k| more_left_out(st, k))
}

/// Whether nothing the More menu holds right now can be used: then the toolbar leaves its button out as well (issue 406: with Select
/// all and Invert selection on the bar, the menu held only a greyed "Select none"). Only Undo, Redo and Select none are ever unavailable.
pub fn more_all_disabled(st: &crate::settings::Settings, can_undo: bool, can_redo: bool, any_selected: bool) -> bool {
    MORE_KEYS.iter().filter(|k| !more_left_out(st, k)).all(|&k| match k {
        "undo" => !can_undo,
        "redo" => !can_redo,
        "selectnone" | "selectsame" => !any_selected,
        _ => false,
    })
}

#[cfg(test)]
mod more_tests {
    use super::{MORE_EXIT, more_is_empty, more_left_out};

    #[test]
    fn the_more_button_goes_when_all_it_holds_is_unavailable() {
        let mut s = crate::settings::Settings::default();
        assert!(!super::more_all_disabled(&s, false, false, false), "Settings and the rest are always there");
        // everything but Undo, Redo and Select none elsewhere
        // (Properties stands on the bar by default; Exit is turned off; the others are put on the bar)
        for k in ["selectall", "invertsel", "settings"] {
            s.toolbar_extra.push(k.into());
        }
        s.toolbar_hidden.push(MORE_EXIT.into());
        assert!(super::more_all_disabled(&s, false, false, false), "nothing to undo or redo, nothing selected");
        assert!(!super::more_all_disabled(&s, true, false, false), "something to undo");
        assert!(!super::more_all_disabled(&s, false, false, true), "something to deselect");
    }

    #[test]
    fn the_more_menu_is_empty_only_when_everything_is_elsewhere() {
        let mut s = crate::settings::Settings::default();
        assert!(!more_is_empty(&s));
        assert!(!more_left_out(&s, MORE_EXIT), "Exit is there unless turned off");
        s.toolbar_hidden.push(MORE_EXIT.into());
        assert!(more_left_out(&s, MORE_EXIT));
        for k in ["undo", "redo", "selectall", "selectnone", "invertsel", "selectsame", "settings"] {
            s.toolbar_extra.push(k.into());
        }
        s.toolbar_hidden.retain(|h| h != "props");
        assert!(more_is_empty(&s), "every command on the bar and Exit off");
        s.show_toolbar = false;
        assert!(!more_is_empty(&s), "with the bar hidden the menu has them all");
    }

    /// A command hidden from the More menu by name stays out of it whether or not it is on the bar (issue 406).
    #[test]
    fn a_command_hidden_from_more_is_left_out_even_off_the_bar() {
        let mut s = crate::settings::Settings::default();
        assert!(!more_left_out(&s, "selectnone"), "off the bar: in More, as before");
        s.toolbar_hidden.push(format!("{}selectnone", super::MORE_HIDE_PREFIX));
        assert!(more_left_out(&s, "selectnone"));
        assert!(!more_left_out(&s, "selectall"), "only the one named");
        s.show_toolbar = false;
        assert!(more_left_out(&s, "selectnone"), "with the bar hidden too");
    }

    #[test]
    fn packaged_twins_inherit_classic_mnemonic_when_missing() {
        use super::{Item, MenuIcon, inherit_twin_mnemonics};
        let mut packaged = vec![
            Item::action("Edit with Notepad++", MenuIcon::None, |_, _| {}),
            Item::sub("NanaZip", MenuIcon::None, vec![]).mnemonic(Some('n')),
        ];
        let classic = vec![
            Item::action("Edit with Notepad++", MenuIcon::None, |_, _| {}).mnemonic(Some('e')),
            Item::sub("NanaZip", MenuIcon::None, vec![]).mnemonic(Some('z')),
        ];
        inherit_twin_mnemonics(&mut packaged, &classic);
        assert_eq!(packaged[0].mnemonic_char(), Some('e'));
        assert_eq!(packaged[1].mnemonic_char(), Some('n'), "existing mnemonic is kept");
    }
}

#[cfg(test)]
mod access_key_tests {
    use super::own_access_keys;
    use crate::fluent_menu::{Item, MenuIcon};

    #[test]
    fn our_rows_get_explorers_letters_and_windows_ones_stay() {
        let mut items = vec![
            Item::action(crate::t!("Aç"), MenuIcon::None, |_, _| {}),
            Item::sub(crate::t!("Yeni"), MenuIcon::None, vec![]),
            Item::action(format!("{}: Silme", crate::t!("Geri al")), MenuIcon::None, |_, _| {}),
            Item::action(crate::t!("Özellikler"), MenuIcon::None, |_, _| {}).mnemonic(Some('x')),
            Item::action("Edit with Notepad++", MenuIcon::None, |_, _| {}),
        ];
        own_access_keys(&mut items);
        let keys: Vec<Option<char>> = items.iter().map(|i| i.mnemonic_char()).collect();
        assert_eq!(keys, [Some('o'), Some('w'), Some('u'), Some('x'), None]);
    }
}

#[cfg(test)]
mod pair_tests {
    /// Issue 1145: two halves of one row only while both names are short enough.
    #[test]
    fn rotate_left_and_right_share_a_row_only_when_their_names_are_short() {
        assert!(super::pair_fits("Sola döndür", "Sağa döndür"), "Turkish fits");
        assert!(super::pair_fits("向左旋转", "向右旋转"), "Chinese fits");
        assert!(!super::pair_fits("Obróć w lewo", "Obróć w prawo"), "Polish goes on two rows");
        assert!(!super::pair_fits("Rotate left", "Rotate right"), "a 12-character name too");
        assert!(!super::pair_fits("左に回転させる操作です", "右"), "wide characters count double");
    }
}

#[cfg(test)]
mod pin_tests {
    use super::pin_kind;
    use std::path::PathBuf;

    /// Issue 1325: a shortcut on the desktop to a folder could not be pinned to the sidebar (the row was only there for folders). A
    /// single `.lnk` gets the row too; its folder is read when it is pressed (off the UI thread).
    #[test]
    fn a_folder_or_a_single_shortcut_can_be_pinned() {
        let p = |s: &str| vec![PathBuf::from(s)];
        assert_eq!(pin_kind(&p(r"C:\Users\me\Music"), true), Some(false));
        assert_eq!(pin_kind(&p(r"C:\Users\me\Desktop\Projects.lnk"), false), Some(true));
        assert_eq!(pin_kind(&p(r"C:\Users\me\Desktop\Projects.LNK"), false), Some(true));
        assert_eq!(pin_kind(&p(r"C:\Users\me\Desktop\notes.txt"), false), None);
        assert_eq!(pin_kind(&[PathBuf::from("a.lnk"), PathBuf::from("b.lnk")], false), None);
    }

    /// Issue 4348: a computer in the Network folder had no "Pin to sidebar". One computer gets it; a router, a share and several
    /// computers do not.
    #[cfg(windows)]
    #[test]
    fn a_single_network_computer_can_be_pinned() {
        use super::computer_to_pin;
        use rf_win::shellfolder::ShellChild;
        let item = |parsing: &str, is_folder: bool| ShellChild {
            name: String::new(),
            parsing: parsing.into(),
            is_folder,
            fs_path: None,
            size: None,
            modified_ms: None,
            created_ms: None,
        };
        let pc = item(r"\\tsclient", true);
        let router = item(r"::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}\Provider\Microsoft.Networking.SSDP//uuid:0", false);
        assert_eq!(computer_to_pin(std::slice::from_ref(&pc)), Some(PathBuf::from(r"\\tsclient")));
        assert_eq!(computer_to_pin(&[router]), None);
        assert_eq!(computer_to_pin(&[item(r"\\nas", false)]), None, "not a folder");
        assert_eq!(computer_to_pin(&[item(r"\\nas\media", true)]), None, "a share is not a computer");
        assert_eq!(computer_to_pin(&[pc.clone(), pc]), None);
        assert_eq!(computer_to_pin(&[]), None);
    }

    #[test]
    fn files_on_a_phone_can_be_cut_but_not_its_storages_or_computers() {
        use super::holds_device_files;
        const PHONE: &str = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#vid_04e8&pid_6860#r58n#{6ac27878-a6fa-4155-ba85-f98f491d4f33}";
        assert!(holds_device_files(&format!(r"{PHONE}\SID-{{10001,,1}}")), "The folders in the phone's storage");
        assert!(holds_device_files(&format!(r"{PHONE}\SID-{{10001,,1}}\{{0009}}\{{003B}}")), "The photos in DCIM");
        assert!(!holds_device_files(PHONE), "The phone's storages");
        assert!(!holds_device_files(&format!(r"{PHONE}\")), "The same page, with a separator at the end");
        assert!(!holds_device_files("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), "The phone itself, on This PC");
        assert!(!holds_device_files("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"), "The computers on the Network page");
        assert!(!holds_device_files(r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0"), "The pages of the Control Panel");
    }
}

#[cfg(test)]
mod move_to_tests {
    use super::{MOVE_TO_MAX, move_targets};
    use std::path::PathBuf;

    #[test]
    fn folders_in_name_order_without_the_selected_ones() {
        let shown = ["photos 10", "Archive", "photos 2", "Work", "beta"];
        let selected = [PathBuf::from(r"C:\x\work"), PathBuf::from(r"C:\x\notes.txt")];
        // "work" is selected (in other letter case: Windows' names ignore it), and numbers sort by their value
        assert_eq!(move_targets(shown.into_iter(), &selected), ["Archive", "beta", "photos 2", "photos 10"]);
    }

    #[test]
    fn no_folders_no_rows() {
        assert!(move_targets(std::iter::empty(), &[PathBuf::from(r"C:\x\a.txt")]).is_empty());
    }

    #[test]
    fn a_huge_folder_lists_its_first_folders_by_name() {
        let names: Vec<String> = (0..MOVE_TO_MAX + 50).rev().map(|i| format!("dir {i}")).collect();
        let got = move_targets(names.iter().map(String::as_str), &[]);
        assert_eq!(got.len(), MOVE_TO_MAX);
        assert_eq!(got.first().map(String::as_str), Some("dir 0"));
        assert_eq!(got.last(), Some(&format!("dir {}", MOVE_TO_MAX - 1)));
    }
}

#[cfg(test)]
mod shell_group_menu_tests {
    #[test]
    fn rustytree_gets_a_row_for_folders_it_can_read() {
        let wanted = |on, installed, dir: &str| super::rustytree_row_wanted(on, installed, std::path::Path::new(dir));
        assert!(wanted(true, true, r"C:\Demo\my folder"));
        assert!(wanted(true, true, "D:\\"));
        assert!(!wanted(false, true, r"C:\Demo"), "switched off in Settings");
        assert!(!wanted(true, false, r"C:\Demo"), "not installed");
        assert!(!wanted(true, true, "ftp://host/folder"));
        assert!(!wanted(true, true, "sftp://host/folder"));
    }

    #[test]
    fn rustytrees_own_entry_is_told_by_its_key_not_by_its_text() {
        let item = |label: &str, verb: &str| super::ShellItem { id: 0, label: label.into(), hint: None, mnemonic: None, verb: verb.into(), icon: None, enabled: true, checked: false, separator: false, children: vec![], deferred: None };
        assert!(super::is_rustytree_entry(&item("Przeskanuj w RustyTree", "RustyTree")));
        assert!(!super::is_rustytree_entry(&item("Scan with RustyTree", "")));
        assert!(!super::is_rustytree_entry(&item("Scan with RustyTree", "another")));
    }

    #[test]
    fn inalterm_gets_a_row_of_its_own_only_when_it_is_not_the_terminal() {
        // (when it is the terminal chosen, the terminal row already is inalterm's: a second one doubled it, the user 2026-12-23)
        assert!(super::inalterm_row_wanted(true, false));
        assert!(!super::inalterm_row_wanted(true, true));
        assert!(!super::inalterm_row_wanted(false, false));
    }

    #[test]
    fn several_items_at_a_root_get_a_real_archive_name() {
        // issue 5380: the root has no folder name, so the stem must not be the root itself
        let items = [std::path::PathBuf::from("/1"), std::path::PathBuf::from("/2.txt")];
        let (dir, stem) = super::archive_stem(&items).unwrap();
        assert_eq!(dir, std::path::PathBuf::from("/"));
        assert!(!stem.is_empty() && !stem.contains(['\\', '/', ':']), "{stem}");
        let items = [std::path::PathBuf::from("/x/1"), std::path::PathBuf::from("/x/2.txt")];
        assert_eq!(super::archive_stem(&items).unwrap().1, "x");
    }

    use super::group_keys;
    use crate::folder_view::GroupBy;

    /// Issue 1084: shell items without a file-system path leave out Tag and Folder grouping unless already active.
    #[test]
    fn group_menu_hides_path_only_keys_without_paths() {
        let shell = group_keys(GroupBy::None, false);
        assert!(shell.contains(&GroupBy::Modified));
        assert!(shell.contains(&GroupBy::Created));
        assert!(!shell.contains(&GroupBy::Tag));
        assert!(!shell.contains(&GroupBy::Folder));

        let local = group_keys(GroupBy::None, true);
        assert!(local.contains(&GroupBy::Tag));
        assert!(local.contains(&GroupBy::Folder));

        // an active grouping stays visible so its check mark shows and the user can switch off it
        assert!(group_keys(GroupBy::Tag, false).contains(&GroupBy::Tag));
        assert!(!group_keys(GroupBy::Tag, false).contains(&GroupBy::Folder));
        assert!(group_keys(GroupBy::Folder, false).contains(&GroupBy::Folder));
    }
}
