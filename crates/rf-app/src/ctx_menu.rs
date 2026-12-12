//! The file-list context menu (Files style): quick action buttons, our own commands, and the
//! shell's items loaded in the background into "Open with", "New" and "Show more options".
//! Shift+right-click still opens the classic Explorer menu.

use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::oneshot;
use gpui_kit::assets::IconName as L;
use gpui_kit::*;
use rf_core::{Location, SortDir, SortKey};
use rf_win::ctxmenu::{MenuOutcome, ShellItem, ShellTarget};
use rf_win::fileops::Transfer;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::fluent_menu::{self, Item, Menu, MenuIcon, Pending, Quick, Sub};
use crate::folder_view::{FolderEvent, FolderView, GroupBy, ViewMode};
use crate::t;

/// Shell verbs we show as our own commands (or that make no sense here), hidden from
/// "Show more options" — the same idea as Files' filter list.
const HIDDEN_VERBS: &[&str] = &[
    "open",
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
    "windows.modernshare",
    "windows.share",
    "openas",
    "newfolder",
    // Windows Terminal's "Open in Terminal" (we have our own)
    "{9f156763-7844-4dc4-b2b1-901f640f5155}",
];

type Me = WeakEntity<FolderView>;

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

/// What the shell's worker gives for a menu: the classic menu (session, items), the user's own programs for "Open with", the SendTo
/// folder's entries, Windows 11's packaged commands.
type MenuFirst = (Result<(u64, Vec<ShellItem>), String>, Vec<OwnProgram>, Vec<SendTarget>, Vec<Packaged>);
/// The submenus the worker left for later, filled right after: (`ShellItem::deferred`, items).
type MenuLater = Result<Vec<(u8, Vec<ShellItem>)>, String>;

/// A menu being built (or built) on the shell's worker: its first part, and the submenus left for later.
pub(crate) struct MenuJob {
    first: oneshot::Receiver<MenuFirst>,
    later: oneshot::Receiver<MenuLater>,
}

/// A menu prepared while the pointer rested on these items (Settings › "Prepare the menu ahead").
pub(crate) struct PreparedMenu {
    key: Vec<PathBuf>,
    at: std::time::Instant,
    job: MenuJob,
}

/// Builds a menu's shell parts on the shell's worker: the classic menu (its self-filling submenus left for a second step that
/// follows at once), "Open with"'s own programs, "Send to", Windows 11's packaged commands.
fn start_menu_job(target: ShellTarget, own: Vec<String>, send_to: bool, pkg_items: Vec<PathBuf>, background: bool) -> MenuJob {
    let (tx, first) = oneshot::channel();
    // The submenus the shell fills only when they open ("Open with", "Cast to device") are left out of the first answer and filled
    // right after it: filling "Open with" took 70–210 ms, and nothing of Windows' showed until it was done.
    let (tx_later, later) = oneshot::channel();
    rf_win::sta::run(move |owner| {
        let packaged = packaged_commands(rf_win::pkgverbs::for_items(&pkg_items, background));
        let own: Vec<OwnProgram> = own
            .into_iter()
            .map(|program| {
                let icon = rf_win::thumbs::get_image(std::path::Path::new(&program), 32, rf_win::thumbs::Kind::Icon).ok();
                (program, icon)
            })
            .collect();
        let targets: Vec<SendTarget> = if send_to { send_to_targets() } else { Vec::new() };
        // (the empty area's menu fills "New" at once: its submenu is how "New" is told)
        let built = if background { rf_win::ctxmenu::build(owner, &target, false) } else { rf_win::ctxmenu::build_deferring(owner, &target) };
        let built = built.map_err(|e| format!("{e:#}"));
        let later = built.as_ref().ok().filter(|(_, items)| items.iter().any(|i| i.deferred.is_some())).map(|(s, _)| *s);
        let _ = tx.send((built, own, targets, packaged));
        let _ = tx_later.send(match later {
            Some(session) => rf_win::ctxmenu::fill_deferred(session).map_err(|e| format!("{e:#}")),
            None => Ok(Vec::new()),
        });
    });
    MenuJob { first, later }
}

fn cursor() -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

impl FolderView {
    /// Opens our context menu for the selection (or the folder background) at the mouse.
    pub fn show_context_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.location(), rf_core::history::Location::Shell { .. }) {
            if shift_down() {
                self.show_shell_folder_menu(background, cx);
            } else {
                self.show_shell_fluent_menu(background, window, cx);
            }
            return;
        }
        let shift = unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
            GetKeyState(VK_SHIFT.0 as i32) < 0
        };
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
        let menu = if background { self.background_menu(&me, &dir, cx) } else { self.items_menu(&me, &dir, &items, cx) };
        // "Show more options": held back where it came back empty the last time for the same kind of item, so that it does not show
        // for a moment and go (issue 368); it is added when something comes after all. (Not with the shell's items in the menu
        // itself: there is no row to hold back.) It is taken out before the menu's window is made: taken out after, the window
        // opened with its height and then shrank.
        let more_key = more_kind(background, &items);
        let inline_more = !cx.global::<crate::settings::Settings>().menu.shell_submenu;
        let menu_view = if !inline_more && more_was_empty(&more_key) {
            fluent_menu::show_context_holding(menu, window.mouse_position(), "more", window, cx)
        } else {
            fluent_menu::show_context(menu, window.mouse_position(), window, cx)
        };

        // Shell items in the background: QueryContextMenu can take a second with slow extensions.
        let target = if background { ShellTarget::Background(dir.clone()) } else { ShellTarget::Items(items.clone()) };
        // The user's own programs for the first selected file's type (Settings > File types): the first rows of "Open with". Their
        // icons are read on the worker, with the shell's items: never on the UI thread.
        let own: Vec<String> = if background { Vec::new() } else { items.first().map(|f| rf_win::openrules::programs_for(f)).unwrap_or_default() };
        // "Send to" (issue 117): its entries and their icons are read on the worker too, only when the menu has the row
        let send_to = !background && send_to_fits(&items, cx);
        let drives = if send_to { self.send_to_drives(cx) } else { Vec::new() };
        let send_items = items.clone();
        // the selection's and the folder's names, which programs write into their commands ("Compress to "Song.zip""): taken out
        // where commands are hidden one by one, so a command is the same one whatever it is given
        let names = variable_names(&items, &dir);
        // the packaged apps' commands of Windows 11's new menu (issue 107), read on the worker with their icons
        let pkg_items = if background { vec![dir.clone()] } else { items.clone() };
        // a menu prepared while the pointer rested on these same items is used as it is (Settings › "Prepare the menu ahead"); any
        // other prepared one is dropped
        let job = match self.prepared_menu.take() {
            Some(p) if !background && p.key == items && p.at.elapsed() < PREPARED_FOR => p.job,
            _ => start_menu_job(target, own, send_to, pkg_items, background),
        };
        let MenuJob { first: rx, later: rx_later } = job;
        let menu_weak = menu_view.downgrade();
        cx.spawn(async move |_, cx| {
            let (result, own, targets, packaged) = rx.await.unwrap_or_else(|_| (Err("cancelled".into()), Vec::new(), Vec::new(), Vec::new()));
            let session = result.as_ref().ok().map(|(s, _)| *s);
            let (open_with_later, own_later) = cx.update(|cx| {
                // "Open with" left for later: its row waits for it, and the user's own programs with it
                let mut open_with_later = None;
                let (more, open_with, new) = match result {
                    Ok((session, mut shell)) => {
                        if let Some(ix) = shell.iter().position(|it| it.deferred.is_some() && it.verb.eq_ignore_ascii_case("openas")) {
                            open_with_later = shell.remove(ix).deferred;
                        }
                        let ours: Vec<String> = if send_to { targets.iter().map(|(t, _)| t.name.clone()).collect() } else { Vec::new() };
                        split_shell_items(&me, session, shell, background, &ours, cx)
                    }
                    Err(e) => {
                        log::warn!("shell menu: {e}");
                        (Pending::Failed, Pending::Failed, Pending::Failed)
                    }
                };
                let (open_with, own_later) = if open_with_later.is_some() { (None, own) } else { (Some(with_own_programs(&me, own, open_with)), Vec::new()) };
                let more = with_packaged(packaged, more, &cx.global::<crate::settings::Settings>().menu, &names);
                if let Pending::Ready(v) = &more {
                    remember_more(more_key.clone(), v.is_empty());
                }
                let inline = !cx.global::<crate::settings::Settings>().menu.shell_submenu;
                if let Some(m) = menu_weak.upgrade() {
                    m.update(cx, |m, cx| {
                        m.set_pending("more", more, cx);
                        if let Some(open_with) = open_with {
                            m.set_pending("openwith", open_with, cx);
                        }
                        m.set_pending("new", new, cx);
                        if send_to {
                            m.set_pending("sendto", send_to_items(targets, drives, send_items), cx);
                        }
                        // Settings: shell extensions listed in the menu itself, not in a submenu
                        if inline {
                            m.inline_pending("more", cx);
                        }
                    });
                }
                (open_with_later, own_later)
            });
            // the submenus left for later, filled by the worker right after the rest
            let filled = rx_later.await.unwrap_or_else(|_| Err("cancelled".into()));
            let Some(session) = session else { return };
            let _ = cx.update(|cx| {
                let Some(m) = menu_weak.upgrade() else { return };
                let mut own_later = Some(own_later);
                match filled {
                    Ok(subs) => {
                        for (k, children) in subs {
                            let items = if Some(k) == open_with_later {
                                Pending::Ready(Rc::new(open_with_items(&me, session, children, cx)))
                            } else {
                                Pending::Ready(Rc::new(to_items(&me, session, &tidy(children), cx)))
                            };
                            if Some(k) == open_with_later {
                                let open_with = with_own_programs(&me, own_later.take().unwrap_or_default(), items);
                                m.update(cx, |m, cx| m.set_pending("openwith", open_with, cx));
                            } else if let Some(&key) = DEFERRED_KEYS.get(k as usize) {
                                m.update(cx, |m, cx| m.set_pending(key, items, cx));
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("shell menu, submenus left for later: {e}");
                        if open_with_later.is_some() {
                            let open_with = with_own_programs(&me, own_later.take().unwrap_or_default(), Pending::Failed);
                            m.update(cx, |m, cx| m.set_pending("openwith", open_with, cx));
                        }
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
        if self.prepared_menu.as_ref().is_some_and(|p| p.key == items && p.at.elapsed() < PREPARED_FOR) {
            return;
        }
        let own = items.first().map(|f| rf_win::openrules::programs_for(f)).unwrap_or_default();
        let send_to = send_to_fits(&items, cx);
        let job = start_menu_job(ShellTarget::Items(items.clone()), own, send_to, items.clone(), false);
        self.prepared_menu = Some(PreparedMenu { key: items, at: std::time::Instant::now(), job });
    }

    fn quick_clipboard(&self, me: &Me, with_items: bool) -> Vec<Quick> {
        let paste_ok = rf_win::clipboard::can_paste();
        if !with_items {
            return vec![
                Quick::new(L::ClipboardPaste, t!("Yapıştır  (Ctrl+V)"), paste_ok, act(me, |v, w, cx| v.paste(w, cx))).key('p'),
                Quick::new(L::Wrench, t!("Özellikler  (Alt+Enter)"), true, act(me, |v, _, cx| v.folder_properties(cx))).key('r'),
            ];
        }
        vec![
            Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), true, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Move, w, cx))).key('t'),
            Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))).key('c'),
            Quick::new(
                L::ClipboardPaste,
                t!("Yapıştır  (Ctrl+V)"),
                paste_ok,
                act(me, |v, w, cx| if v.selected_is_single_dir() { v.paste_into_selected(w, cx) } else { v.paste(w, cx) }),
            )
            .key('p'),
            Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), true, act(me, |v, w, cx| v.rename_selection(w, cx))).key('m'),
            Quick::new(L::Share2, t!("Paylaş"), true, act(me, |v, w, cx| v.share(w, cx))),
            Quick::new(L::Trash, t!("Sil  (Del)"), true, act(me, |v, w, cx| v.delete_selected(false, w, cx))).key('d'),
            Quick::new(L::Wrench, t!("Özellikler  (Alt+Enter)"), true, act(me, |v, _, cx| v.properties(cx))).key('r'),
        ]
    }

    fn items_menu(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf], cx: &mut Context<Self>) -> Menu {
        let single_dir = items.len() == 1 && self.selected_is_single_dir();
        // one archive that opens like a folder: it can open in a new tab or window too (Discord, 2026-11-20)
        let single_archive = items.len() == 1
            && !single_dir
            && cx.global::<crate::settings::Settings>().browse_archives
            && items[0].exists()
            && crate::archive_view::is_browsable(&items[0]);
        let has_files = !self.selected_is_single_dir() || items.len() > 1;
        let target_dir = if single_dir { items[0].clone() } else { dir.to_path_buf() };
        let prefs = cx.global::<crate::settings::Settings>();
        let (mp, show_flatten, explorer_theme) = (prefs.menu.clone(), prefs.show_flatten, prefs.windows_file_explorer_theme);
        // Members of an archive (ZIP, 7z, RAR... opened like a folder) have no file of their own: the rows that need one are left out
        // (a shortcut, running as administrator, compressing, tags, the Shelf, the terminal...), and the few that make sense take an
        // extracted copy first (the desktop background, installing a font). Copying out, dragging out, renaming and deleting inside work.
        let in_archive = items.iter().any(|p| crate::archive_view::split(p).is_some() && !p.exists());
        let mut v: Vec<Item> = Vec::new();

        let open_icon = if explorer_theme {
            items
                .first()
                .and_then(|path| {
                    let parsing = path.to_string_lossy();
                    self.images.update(cx, |images, cx| images.shell_icon_ui(&parsing, 16, cx))
                })
                .map(MenuIcon::Image)
                // Settings › "Windows' icons while pictures load": while that one is on its way, the icon its row shows (one per type,
                // most often at hand already), or none; never ours
                .or_else(|| {
                    let first_is_dir = single_dir || items.first().is_some_and(|p| p.is_dir());
                    if !crate::settings::windows_placeholder_icons_for(first_is_dir) {
                        return None;
                    }
                    Some(items.first().and_then(|p| self.row_icon_of(p, cx)).map(MenuIcon::Image).unwrap_or(MenuIcon::None))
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
            v.push(Item::action(t!("Aç"), open_icon, act(me, |v, _, cx| v.open_selected(cx))).hint(crate::keymap_editor::menu_keys("Enter", cx)));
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
                    _ => v.push(Item::action(t!("Yeni sekmede aç"), icon(L::SquarePlus), run)),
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
        if has_files {
            let icon = icon(L::LayoutGrid);
            v.push(Item::Sub { hint: None,
                mnemonic: None,
                label: t!("Şununla aç").into(),
                icon,
                items: Sub::Pending { key: "openwith", fallback: None },
                click: None,
            });
        }
        if explorer_theme && rf_win::clipboard::can_paste() {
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
        if self.is_search() && items.len() == 1 {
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
            v.push(Item::action(t!("Kalıcı olarak sil"), icon(L::TrashOff), act(me, |v, w, cx| v.delete_selected(true, w, cx))).hint(crate::keymap_editor::menu_keys("Shift+Del", cx)));
        }
        if full && mp.create_shortcut && !in_archive {
            let link_items = items.to_vec();
            v.push(Item::action(t!("Kısayol oluştur"), icon(L::Link), move |_, _| create_shortcuts(link_items.clone())));
        }
        if full && !self.is_search() && !in_archive {
            let sel = items.to_vec();
            v.push(Item::action(t!("Seçimle klasör oluştur"), icon(L::FolderInput), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx))));
        }
        if full && single_dir && crate::archive_view::split(&target_dir).is_none() && !rf_win::ftp::is_remote(&target_dir) {
            let d = target_dir.clone();
            v.push(Item::action(t!("Disk kullanımını göster"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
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
        // a folder of the user's own in the sidebar's Drives section (issue 408)
        if full && single_dir && crate::archive_view::split(&target_dir).is_none() && target_dir.parent().is_some() {
            let d = target_dir.clone();
            let listed = cx.global::<crate::settings::Settings>().drive_places.contains(&d);
            let label = if listed { t!("Sürücüler bölümünden kaldır") } else { t!("Sürücüler bölümüne ekle") };
            v.push(Item::action(label, icon(L::HardDrive), move |_, cx| crate::places::toggle_drive_place(d.clone(), cx)));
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
                v.push(Item::action(t!("Masaüstü arka planı yap"), icon(L::Monitor), move |_, _| {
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
                }));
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
            } else if rf_win::fileactions::is_runnable(&p) && !in_archive {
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
                crate::status_center::start_with(cx, title, move |_| {
                    for f in &fonts {
                        // (a font inside an archive is installed from a copy extracted first)
                        let real = if f.exists() { Some(f.clone()) } else { crate::archive_view::real_copy(f) };
                        let real = real.ok_or_else(|| anyhow::anyhow!("{}", t!("Arşivden çıkarılamadı")))?;
                        rf_win::fileactions::install_font_for_user(&real)?;
                    }
                    Ok(true)
                }, None);
                let _ = w;
            }));
        }
        // Print, for files Windows has a print command for (issue 1125; a switch in Settings, off by default). Looked up for a short
        // selection only: each file's type is asked.
        if mp.print && !in_archive && !items.is_empty() && items.len() <= 32 && items.iter().all(|p| p.is_file() && rf_win::fileactions::has_verb(p, "print")) {
            let files = items.to_vec();
            v.push(Item::action(t!("Yazdır"), icon(L::Printer), move |_, _| {
                let files = files.clone();
                rf_win::sta::run(move |owner| {
                    if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::Items(files), "print", cursor()) {
                        log::warn!("print: {e:#}");
                    }
                });
            }));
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
        if mp.convert && !in_archive && let Some(rows) = convert_rows(items) {
            v.push(Item::sub(t!("Dönüştür"), icon(L::Replace), rows));
        }
        // a .torrent file, with HyperDownload installed: downloaded next to it
        if items.len() == 1
            && items[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
            && items[0].is_file()
            && crate::addons::installed(crate::hyperdownload::ID).is_some()
        {
            let file = items[0].clone();
            v.push(Item::action(t!("HyperDownload ile indir"), icon(L::Download), move |_, cx| {
                let dir = file.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                crate::hyperdownload::download_torrent(file.clone(), dir, cx)
            }));
        }
        let extract_from = v.len();
        if mp.compress && !items.is_empty() && items.iter().all(|p| rf_archive::is_supported(p)) {
            use crate::status_center::ExtractTo;
            let list = items.to_vec();
            let sub_items = extract_menu(items);
            // a click on "Çıkar" itself extracts at once, as a click on "Sıkıştır" compresses (Settings › Files and folders)
            use crate::settings::QuickExtract as X;
            let quick = match cx.global::<crate::settings::Settings>().quick_extract {
                X::Menu => None,
                X::Named => Some(ExtractTo::Named),
                X::Smart => Some(ExtractTo::Smart),
                X::Here => Some(ExtractTo::Here),
            };
            v.push(match quick {
                Some(to) => {
                    let list = list.clone();
                    Item::sub_click(t!("Çıkar"), icon(L::FolderOutput), sub_items, move |_, cx| crate::status_center::extract_to(cx, list.clone(), to.clone()))
                }
                None => Item::sub(t!("Çıkar"), icon(L::FolderOutput), sub_items),
            });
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
            if crate::ferry::has_clipboard_peer(cx) {
                v.push(Item::sub(t!("Send clipboard with Ferry"), icon(L::ClipboardCopy), crate::ferry::clipboard_menu_items(cx)));
            }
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
            // "as administrator" is the row's side button, not a row of its own
            let da = d.clone();
            v.push(
                Item::action(t!("Terminalde aç"), icon(L::SquareTerminal), move |_, _| open_terminal(d.clone()))
                    .hint(crate::keymap_editor::menu_keys("Ctrl+Shift+`", cx))
                    .side(L::ShieldCheck, t!("Terminalde yönetici olarak aç"), true, move |_, _| open_terminal_admin(da.clone())),
            );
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
        if explorer_theme {
            quick.retain(|q| !matches!(q.icon, L::ClipboardPaste | L::Wrench));
        }
        if in_archive {
            // (Windows' share sheet needs real files)
            quick.retain(|q| q.icon != L::Share2);
        }
        own_access_keys(&mut v);
        Menu { quick, items: v }
    }

    /// The rows of "Klasöre taşı": a new folder for the selection (made, filled and then named in the list, as "Seçimle klasör
    /// oluştur" does), then the folders the list shows here. From the loaded listing, so opening the menu reads nothing from the
    /// disk; the move itself goes through the Status Center (progress, the same-name question, Undo).
    fn move_to_items(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf]) -> Vec<Item> {
        let sel = items.to_vec();
        let mut v = vec![Item::action(t!("Yeni klasör"), icon(L::FolderPlus), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx)))];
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
        v.push(Item::sub(t!("Sayfa düzeni"), icon(L::LayoutGrid), layout_items(me, mode, self.grid_style, cx)));
        v.push(Item::sub(t!("Sırala"), icon(L::ArrowUpDown), sort_items(me, sort, self.sort_offers(cx), self.property_sort_items(me, cx))));
        let mut group_menu = group_items(me, group, self.items_have_paths());
        group_menu.extend(self.property_group_items(me, cx));
        v.push(Item::sub(t!("Gruplandır"), icon(L::ListTree), group_menu));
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
        let fallback = Rc::new(own_new_items(me));
        v.push(Item::Sub { hint: None, mnemonic: None, label: t!("Yeni").into(), icon: icon(L::CirclePlus), items: Sub::Pending { key: "new", fallback: Some(fallback) }, click: None });
        // (the archive's top level is the archive FILE, which exists: only a real folder is not inside one, issue 447)
        let in_archive = crate::archive_view::split(dir).is_some() && !dir.is_dir();
        if !in_archive {
            v.push(Item::action(t!("Kısayol yapıştır"), icon(L::ClipboardPaste), act(me, |v, w, cx| v.paste_shortcuts(w, cx))).enabled(rf_win::clipboard::has_files()));
        }
        // HyperDownload installed: a link downloaded into this folder (it was only in the command palette)
        if !in_archive && !rf_win::ftp::is_remote(dir) && crate::addons::installed(crate::hyperdownload::ID).is_some() {
            v.push(Item::action(t!("Bağlantıdan indir…"), icon(L::Download), act(me, |v, w, cx| v.download_from_link(w, cx))));
        }
        let d = dir.to_path_buf();
        v.push(Item::action(t!("Kenar çubuğuna sabitle"), icon(L::Pin), act(me, move |v, _, cx| v.pin(d.clone(), cx))));
        v.push(Item::action(t!("Yolu kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_path(cx))));
        if !self.is_search() && !crate::archive_view::is_browsable_path(dir) && !rf_win::ftp::is_remote(dir) {
            let d = dir.to_path_buf();
            v.push(Item::action(t!("Disk kullanımını göster"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
        let show_hidden = self.filter.show_hidden;
        if mp.show_hidden {
            v.push(Item::action(t!("Gizli öğeleri göster"), icon(L::Eye), act(me, |v, _, cx| v.toggle_hidden(cx))).checked(show_hidden).hint(crate::keymap_editor::menu_keys("Ctrl+H", cx)));
        }
        v.push(Item::Separator);
        if can_open_terminal(dir) {
            let d = dir.to_path_buf();
            // "as administrator" is the row's side button, not a row of its own
            let da = d.clone();
            v.push(
                Item::action(t!("Terminalde aç"), icon(L::SquareTerminal), move |_, _| open_terminal(d.clone()))
                    .hint(crate::keymap_editor::menu_keys("Ctrl+Shift+`", cx))
                    .side(L::ShieldCheck, t!("Terminalde yönetici olarak aç"), true, move |_, _| open_terminal_admin(da.clone())),
            );
        }
        // the folder organizer: only where the folder has rules
        if !self.is_search() && crate::organizer::has_rules_for(dir, cx) {
            let d = dir.to_path_buf();
            v.push(Item::action(t!("Klasörü düzenle"), icon(L::WandSparkles), move |w, cx| crate::organizer::organize_folder(d.clone(), w, cx)));
        }
        // Git (Files: initialize / clone from the folder background)
        if !self.is_search() && !crate::archive_view::is_browsable_path(dir) && mp.git_menu {
            let mut git_items = Vec::new();
            if self.git.is_none() {
                let (m, d) = (me.clone(), dir.to_path_buf());
                git_items.push(Item::action(t!("Git deposu başlat"), icon(L::GitBranchPlus), move |_, cx| crate::git_ui::init_repo(m.clone(), d.clone(), cx)));
            }
            let (m, d) = (me.clone(), dir.to_path_buf());
            git_items.push(Item::action(t!("Depoyu klonla…"), icon(L::GitFork), move |w, cx| crate::git_ui::clone_dialog(m.clone(), d.clone(), w, cx)));
            v.push(Item::sub("Git", icon(L::GitBranch), git_items));
        }
        v.push(Item::Separator);
        v.push(Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None });
        own_access_keys(&mut v);
        Menu { quick: self.quick_clipboard(me, false), items: v }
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
            let mut s = v.sort;
            s.key = k;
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
    /// menu has them).
    More,
    /// Layout + view toggles; the flags are workspace state shown as check marks.
    View { dual: bool, shelf: bool },
    /// The optional Compress button: the "Sıkıştır" submenu for the selection (discussion 677).
    Compress,
    /// The optional Extract button: the "Çıkar" submenu for the selected archives (discussion 677).
    Extract,
}

impl FolderView {
    pub fn show_bar_menu(&mut self, which: BarMenu, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let explorer_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let new_menu = matches!(&which, BarMenu::New);
        let sort_menu = matches!(&which, BarMenu::Sort);
        let layout_menu = matches!(&which, BarMenu::View { .. });
        let original_icons = explorer_theme && (new_menu || sort_menu || layout_menu);
        let context_style = matches!(&which, BarMenu::More) || original_icons;
        let items = match which {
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
                rf_win::sta::run(move |owner| {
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
                let sel = self.selection_paths();
                if sel.is_empty() || !sel.iter().all(|p| rf_archive::is_supported(p)) {
                    return;
                }
                extract_menu(&sel)
            }
            BarMenu::More => {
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
                crate::fluent_menu::without_stray_separators(keyed.into_iter().filter(|(k, _)| k.is_empty() || !left_out(k)).map(|(_, it)| it).collect())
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
                }
                v
            }
            BarMenu::View { dual, shelf } if std::env::var_os("RF_INWINDOW_MENU").is_none() => {
                // Files' layout flyout (tiles, size slider, switches)
                // opened after this update: its first frame reads this view
                window.defer(cx, move |window, cx| crate::layout_panel::open(me, dual, shelf, pos, window, cx));
                return;
            }
            BarMenu::View { dual, shelf } => {
                let mut v = layout_items(&me, self.view_mode, self.grid_style, cx);
                v.push(Item::Separator);
                v.push(
                    Item::action(t!("Gizli öğeleri göster"), icon(L::Eye), act(&me, |v, _, cx| v.toggle_hidden(cx)))
                        .checked(self.filter.show_hidden)
                        .hint(crate::keymap_editor::menu_keys("Ctrl+H", cx)),
                );
                v.push(
                    Item::action(t!("Çift panel"), icon(L::Columns2), |w, cx| w.dispatch_action(Box::new(crate::actions::ToggleDualPane), cx))
                        .checked(dual)
                        .hint("Ctrl+Shift+D"),
                );
                if dual {
                    v.push(
                        Item::action(t!("Panelleri karşılaştır"), icon(L::GitCompareArrows), |w, cx| w.dispatch_action(Box::new(crate::actions::ComparePanes), cx))
                            .checked(self.is_compared())
                            .hint("Shift+F2"),
                    );
                }
                v.push(Item::action(t!("Raf"), icon(L::Inbox), |w, cx| w.dispatch_action(Box::new(crate::actions::ToggleShelf), cx)).checked(shelf));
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
    vec![own_new_folder(me), own_new_text(me)]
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
        Item::action(t!("Aynı türdekileri seç"), icon(L::Files), act(me, |v, _, cx| v.select_same_type(cx))).enabled(has_selection),
    ];
    if compared {
        v.push(Item::action(t!("Farklı olanları seç"), icon(L::ListChecks), act(me, |v, _, cx| v.select_compare_differences(cx))));
    }
    v
}

fn tag_items(me: &Me, items: &[PathBuf], cx: &App) -> Vec<Item> {
    let store = &cx.global::<crate::tags::Tags>().0;
    store
        .defs
        .iter()
        .map(|d| {
            let all = items.iter().all(|p| store.has(p, d.id));
            let (paths, id) = (items.to_vec(), d.id);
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
    } else {
        rf_core::history::display_name(&dir)
    };
    Some((dir, stem))
}

/// The "Dönüştür" submenu's rows for `items`, or None when the converter has nothing for them. One kind of file at a time, in this
/// order: pictures (and one PDF of them), archives, text and documents, PDF pages, tables, audio, video. The right-click menu and
/// the convert ring (`convert_ring`) both take their rows from here.
pub(crate) fn convert_rows(items: &[PathBuf]) -> Option<Vec<Item>> {
    let targets = convert_targets(items);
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
    let text_targets = text_convert_targets(items);
    let doc_targets = crate::convert_documents::doc_targets(items);
    if !text_targets.is_empty() || !doc_targets.is_empty() {
        let mut rows = if text_targets.is_empty() { Vec::new() } else { text_convert_menu(items, &text_targets) };
        // (what the text rows already offer is not offered twice)
        let rest: Vec<rf_convert::DocFormat> =
            doc_targets.into_iter().filter(|f| text_targets.is_empty() || matches!(f, rf_convert::DocFormat::Pdf | rf_convert::DocFormat::Docx)).collect();
        rows.extend(document_menu(items, &rest));
        return Some(rows);
    }
    if crate::convert_documents::all_pdf(items) {
        return Some(pdf_pages_menu(items));
    }
    // tables and data: CSV, XLSX, ODS, JSON... into one another, or into an HTML or a Markdown table
    let table_targets = table_convert_targets(items);
    if !table_targets.is_empty() {
        return Some(table_convert_menu(items, &table_targets));
    }
    // audio files: into one another (MP3, AAC, FLAC, WAV)
    let audio_targets = audio_convert_targets(items);
    if !audio_targets.is_empty() {
        return Some(audio_convert_menu(items, &audio_targets));
    }
    // videos: into MP4, the sound alone, a GIF or a picture of one frame (Windows' Media Foundation, in a helper process)
    let video_targets = crate::convert_video::targets(items);
    (!video_targets.is_empty()).then(|| crate::convert_video::menu(items, &video_targets))
}

/// The picture formats the selection `items` can be converted to; empty when one of them is no picture the converter takes.
/// Told by the names alone (no disk is asked while the menu is built): a folder named like a picture fails in the work, by name.
fn convert_targets(items: &[PathBuf]) -> Vec<rf_convert::PictureFormat> {
    let exts: Vec<String> = items.iter().map(|p| rf_convert::ext_of(p)).collect();
    rf_convert::picture_targets(exts.iter().map(String::as_str))
}

/// The archive formats a selection of archives can be turned into: zip, 7z and tar.zst, less the one every item already is. Empty
/// when an item is no archive rustyfiles reads (told by the name, as for pictures).
fn archive_convert_targets(items: &[PathBuf]) -> Vec<rf_archive::Format> {
    use rf_archive::Format;
    if items.is_empty() || !items.iter().all(|p| crate::archive_view::is_browsable(p)) {
        return Vec::new();
    }
    let is = |p: &PathBuf, f: Format| p.to_string_lossy().to_lowercase().ends_with(&format!(".{}", f.extension()));
    [Format::Zip, Format::SevenZ, Format::TarZst].into_iter().filter(|&f| !items.iter().all(|p| is(p, f))).collect()
}

/// The text formats the selection `items` can be turned into (`rf_convert::text_targets`); empty when one of them is no text file
/// of those formats.
fn text_convert_targets(items: &[PathBuf]) -> Vec<rf_convert::TextFormat> {
    let exts: Vec<String> = items.iter().map(|p| rf_convert::ext_of(p)).collect();
    rf_convert::text_targets(exts.iter().map(String::as_str))
}

/// The audio formats the selection `items` can be converted to (`rf_convert::audio_targets`); empty when one of them is no audio
/// file the converter reads.
fn audio_convert_targets(items: &[PathBuf]) -> Vec<rf_convert::AudioFormat> {
    let exts: Vec<String> = items.iter().map(|p| rf_convert::ext_of(p)).collect();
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
        assert_eq!(audio_convert_targets(&[p("a.WAV"), p("b.wav")]), [AudioFormat::Mp3, AudioFormat::Flac, AudioFormat::M4a]);
        assert_eq!(audio_convert_targets(&[p("a.opus")]), AudioFormat::ALL);
        assert!(audio_convert_targets(&[p("a.mp3"), p("b.png")]).is_empty());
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
fn table_convert_targets(items: &[PathBuf]) -> Vec<rf_convert::TableFormat> {
    let exts: Vec<String> = items.iter().map(|p| rf_convert::ext_of(p)).collect();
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

/// The "Dönüştür" submenu: one row a target format. A click converts every selected picture, next to its original, as the
/// options last chosen say; a click with Shift held asks for the options first (quality, size). The last row says so.
fn convert_menu(items: &[PathBuf], targets: &[rf_convert::PictureFormat]) -> Vec<Item> {
    let mut rows: Vec<Item> = targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            Item::action(format.label(), icon(L::FileImage), move |window, cx| {
                if shift_down() {
                    convert_options_dialog(items.clone(), format, window, cx);
                } else {
                    let options = crate::convert_defaults::rows(cx, &format!("picture:{}", format.label()), 4)
                        .map(|v| convert_options(v[0], v[1], v[2], v[3]))
                        .unwrap_or_default();
                    crate::status_center::convert_pictures(cx, items.clone(), format, options);
                }
            })
        })
        .collect();
    rows.push(Item::Separator);
    rows.push(Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false));
    rows
}

/// The qualities and the longest sides the options dialog offers.
const CONVERT_QUALITIES: [u8; 6] = [60, 75, 85, 90, 95, 100];
const CONVERT_SIDES: [u32; 5] = [4000, 2560, 1920, 1280, 800];

/// What the options dialog's two rows stand for: the quality at `quality` (the usual 90 when out of range) and the longest side at
/// `side` (0: the picture's own size).
fn convert_options(quality: usize, side: usize, metadata: usize, frames: usize) -> rf_convert::PictureOptions {
    use rf_convert::Metadata;
    rf_convert::PictureOptions {
        quality: CONVERT_QUALITIES.get(quality).copied().unwrap_or(90),
        max_side: side.checked_sub(1).and_then(|i| CONVERT_SIDES.get(i)).copied(),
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
    use super::{archive_convert_targets, convert_options};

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

    #[test]
    fn the_options_rows_stand_for_a_quality_and_a_longest_side() {
        let plain = convert_options(3, 0, 0, 0);
        assert_eq!((plain.quality, plain.max_side), (90, None), "the rows as the dialog opens: what a plain click does");
        assert_eq!(plain, rf_convert::PictureOptions::default());
        let small = convert_options(0, 3, 0, 0);
        assert_eq!((small.quality, small.max_side), (60, Some(1920)));
        assert_eq!(convert_options(5, 5, 0, 0).max_side, Some(800));
        // (a row out of range: the usual quality, the picture's own size, no notes)
        let odd = convert_options(99, 99, 99, 0);
        assert_eq!((odd.quality, odd.max_side, odd.metadata), (90, None, rf_convert::Metadata::Remove));
        // the notes and the frames
        assert_eq!(convert_options(3, 0, 1, 0).metadata, rf_convert::Metadata::KeepWithoutLocation);
        assert_eq!(convert_options(3, 0, 2, 1).metadata, rf_convert::Metadata::Keep);
        assert!(convert_options(3, 0, 0, 1).first_frame_only && !convert_options(3, 0, 0, 0).first_frame_only);
    }
}

/// Shift+click on a target of "Dönüştür": the quality (for a format that has one) and the longest side, then the conversion.
fn convert_options_dialog(items: Vec<PathBuf>, format: rf_convert::PictureFormat, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let quality = std::rc::Rc::new(std::cell::Cell::new(3usize));
    let side = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let metadata = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let frames = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let key = format!("picture:{}", format.label());
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&quality, &side, &metadata, &frames]);
    let mut choices = Vec::new();
    if format.lossy() {
        // (WebP: the last quality, 100, is the lossless file)
        let label = if format == rf_convert::PictureFormat::Webp { t!("Kalite (WebP'de 100: kayıpsız)") } else { t!("Kalite") };
        choices.push(Choice { label: label.into(), options: CONVERT_QUALITIES.iter().map(|q| SharedString::from(q.to_string())).collect(), selected: quality.clone() });
    }
    choices.push(Choice {
        label: t!("En uzun kenar").into(),
        options: std::iter::once(SharedString::from(t!("Asıl boyut"))).chain(CONVERT_SIDES.iter().map(|s| SharedString::from(format!("{s} px")))).collect(),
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
        crate::status_center::convert_pictures(cx, items.clone(), format, convert_options(quality.get(), side.get(), metadata.get(), frames.get()));
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

/// The "Sıkıştır" submenu for `items`: the archive dialog, then ZIP, 7z and (with WinRAR) RAR at once. Also the toolbar's Compress
/// button's menu (discussion 677).
fn compress_menu(items: &[PathBuf]) -> Vec<Item> {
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
        format!("{} {}\\", t!("Klasöre çıkar:"), items.first().map(|i| crate::ops::archive_stem(i)).unwrap_or_default())
    };
    let pick = list.clone();
    vec![
        act(t!("Buraya çıkar").to_string(), L::FolderDown, ExtractTo::Here),
        act(t!("Akıllı çıkar").to_string(), L::Zap, ExtractTo::Smart),
        act(named, L::FolderInput, ExtractTo::Named),
        Item::action(t!("Şuraya çıkar…"), icon(L::FolderSearch), move |_, cx| crate::status_center::extract_pick(cx, pick.clone())),
    ]
}

/// What a click on "Sıkıştır" makes: `None` when it only opens the submenu (or RAR is chosen and WinRAR is gone).
fn quick_compress_format(q: crate::settings::QuickCompress) -> Option<Option<rf_archive::Format>> {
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

fn quick_compress(cx: &mut App, items: Vec<PathBuf>, format: Option<rf_archive::Format>) {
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

/// Files' "Create archive" dialog: name, format and compression level.
fn create_archive_dialog(items: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let Some((dir, stem)) = archive_stem(&items) else { return };
    let count = items.len();
    let format = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let level = std::rc::Rc::new(std::cell::Cell::new(2usize));
    let protect = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let split = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let dict = std::rc::Rc::new(std::cell::Cell::new(0usize));
    // (None = RAR, WinRAR's format: offered only when its Rar.exe is installed)
    let mut formats = vec![
        ("ZIP", Some(rf_archive::Format::Zip)),
        ("7z", Some(rf_archive::Format::SevenZ)),
        ("tar.zst", Some(rf_archive::Format::TarZst)),
        ("tar.gz", Some(rf_archive::Format::TarGz)),
        ("tar", Some(rf_archive::Format::Tar)),
    ];
    if crate::archive_view::winrar().is_some() {
        formats.push(("RAR", None));
    }
    let choices = vec![
        Choice { label: t!("Biçim").into(), options: formats.iter().map(|(n, _)| SharedString::from(*n)).collect(), selected: format.clone() },
        Choice {
            label: t!("Sıkıştırma düzeyi").into(),
            options: vec![t!("Yok").into(), t!("Hızlı").into(), t!("Normal").into(), t!("En yüksek").into()],
            selected: level.clone(),
        },
        // ZIP: AES-256; 7z: AES-256 with encrypted names
        Choice { label: t!("Parola").into(), options: vec![t!("Yok").into(), t!("Parola koy…").into()], selected: protect.clone() },
        // (parts as 7-Zip names them: name.zip.001, .002, ...)
        Choice {
            label: t!("Parçalara böl").into(),
            options: std::iter::once(SharedString::from(t!("Yok"))).chain(SPLIT_SIZES.iter().map(|(n, _)| SharedString::from(*n))).collect(),
            selected: split.clone(),
        },
        Choice {
            label: t!("Sözlük boyutu (7z)").into(),
            options: std::iter::once(SharedString::from(t!("Otomatik"))).chain(DICT_SIZES.iter().map(|(n, _)| SharedString::from(*n))).collect(),
            selected: dict.clone(),
        },
    ];
    let create = Button::new(t!("Oluştur"), Kind::Primary, move |name, window, cx| {
        let name = name.unwrap_or_default();
        let name = name.trim();
        if name.is_empty() {
            return Err(t!("Bir ad girin").into());
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            return Err(t!("Ad şu karakterleri içeremez: \\ / : * ? \" < > |").into());
        }
        let lvl = [0, 1, 5, 9][level.get().min(3)];
        let fmt = formats.get(format.get()).and_then(|f| f.1);
        let volume_size = split.get().checked_sub(1).and_then(|i| SPLIT_SIZES.get(i)).map(|s| s.1);
        let dict_size = dict.get().checked_sub(1).and_then(|i| DICT_SIZES.get(i)).map(|s| s.1);
        let Some(fmt) = fmt else {
            if volume_size.is_some() {
                return Err(t!("RAR parçalara bölünemiyor; ZIP ya da 7z seçin").into());
            }
            let dest = dir.join(format!("{name}.rar"));
            let items = items.clone();
            if protect.get() == 1 {
                let finish: Finish = Rc::new(move |cx, pw| crate::status_center::compress_rar(cx, items.clone(), dest.clone(), lvl, Some(pw)));
                let d = dir.join(format!("{name}.rar"));
                window.defer(cx, move |window, cx| archive_password(d, finish, None, window, cx));
            } else {
                crate::status_center::compress_rar(cx, items, dest, lvl, None);
            }
            return Ok(());
        };
        let dest = dir.join(format!("{name}.{}", fmt.extension()));
        let opts = rf_archive::CompressOptions { password: None, dict_size, volume_size };
        if protect.get() == 1 {
            if !fmt.encrypts() {
                return Err(t!("tar biçimleri parola desteklemez; ZIP ya da 7z seçin").into());
            }
            // asked after this dialog closes (one dialog at a time)
            let items = items.clone();
            let d = dest.clone();
            let finish: Finish = Rc::new(move |cx, pw| {
                let opts = rf_archive::CompressOptions { password: Some(pw), ..opts.clone() };
                crate::status_center::compress_opts(cx, items.clone(), dest.clone(), fmt, lvl, opts)
            });
            window.defer(cx, move |window, cx| archive_password(d, finish, None, window, cx));
            return Ok(());
        }
        crate::status_center::compress_opts(cx, items.clone(), dest, fmt, lvl, opts);
        Ok(())
    });
    crate::prompt::show_with(
        t!("Arşiv oluştur"),
        Some(format!("{} — {}", crate::i18n::items(count),t!("uzantı biçime göre eklenir"))),
        Some((stem, t!("Arşiv adı").to_string())),
        choices,
        vec![create, Button::cancel()],
        window,
        cx,
    );
}

/// "Split into parts" sizes: e-mail attachments, a CD, FAT32's file limit (4 GB less 1 MB).
const SPLIT_SIZES: &[(&str, u64)] = &[("25 MB", 25 << 20), ("100 MB", 100 << 20), ("700 MB", 700 << 20), ("1 GB", 1 << 30), ("4 GB", (4 << 30) - (1 << 20))];
const DICT_SIZES: &[(&str, u64)] = &[("1 MB", 1 << 20), ("16 MB", 16 << 20), ("64 MB", 64 << 20), ("256 MB", 256 << 20)];

type Finish = Rc<dyn Fn(&mut App, String)>;

/// "Create archive" with a password: typed twice (`first` = the first entry), then `finish`.
fn archive_password(dest: PathBuf, finish: Finish, first: Option<String>, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let again = first.is_some();
    let title = if again { t!("Parolayı tekrar girin") } else { t!("Arşiv parolası") };
    let msg = format!("{} — {}", rf_core::history::display_name(&dest), t!("Parolayı unutursanız arşiv açılamaz."));
    let label = if again { t!("Oluştur") } else { t!("Devam") };
    crate::prompt::show_secret(
        title,
        Some(msg),
        t!("Parola").to_string(),
        vec![
            Button::new(label, Kind::Primary, move |text, window, cx| {
                let pw = text.unwrap_or_default();
                if pw.is_empty() {
                    return Err(t!("Parola boş olamaz").into());
                }
                match &first {
                    None => {
                        let (d, f) = (dest.clone(), finish.clone());
                        window.defer(cx, move |window, cx| archive_password(d, f, Some(pw), window, cx));
                    }
                    Some(p) if *p == pw => finish(cx, pw),
                    Some(_) => return Err(t!("Parolalar eşleşmiyor").into()),
                }
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Whether a terminal can start in `dir`: not on an FTP site, not on a server's list of shares (`\\server`), and not in an archive
/// opened like a folder (its top level is the archive file itself). A folder that is only named like an archive is a plain folder.
/// The menus leave their terminal rows out where this is false, and the two launchers below ask it again, so that the toolbar
/// button, the shortcut and the command palette do nothing there. It asks the disk only for a name that looks like an archive's.
pub(crate) fn can_open_terminal(dir: &std::path::Path) -> bool {
    !rf_win::ftp::is_remote(dir) && rf_win::network::server_root(dir).is_none() && crate::archive_view::split(dir).is_none()
}

pub(crate) fn open_terminal(d: PathBuf) {
    std::thread::spawn(move || {
        if can_open_terminal(&d) {
            let _ = rf_win::shell::open_terminal(&d);
        }
    });
}

/// "Open in Terminal as administrator" (Windows asks for permission). Off the UI thread, as [`open_terminal`].
pub(crate) fn open_terminal_admin(d: PathBuf) {
    std::thread::spawn(move || {
        if can_open_terminal(&d)
            && let Err(e) = rf_win::shell::open_terminal_admin(&d)
        {
            log::warn!("terminal (admin): {e:#}");
        }
    });
}

/// The kind of thing a menu is for, as far as "Show more options" goes: the folder's background, or an item by its extension (the
/// shell's commands for an item depend on its type; a folder and a file without one are one kind here, as the disk is not asked on
/// the interface's thread). Pure.
fn more_kind(background: bool, items: &[PathBuf]) -> String {
    if background {
        return "<background>".into();
    }
    match items {
        [one] => one.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "<none>".into()),
        _ => "<several>".into(),
    }
}

static MORE_EMPTY: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, bool>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// Whether "Show more options" came back empty the last time for this kind of item.
fn more_was_empty(kind: &str) -> bool {
    MORE_EMPTY.lock().get(kind).copied().unwrap_or(false)
}

fn remember_more(kind: String, empty: bool) {
    MORE_EMPTY.lock().insert(kind, empty);
}

/// "<name> - Kısayol.lnk" next to each item (unique name), like Explorer's "Create shortcut".
fn create_shortcuts(items: Vec<PathBuf>) {
    std::thread::spawn(move || {
        rf_win::shell::ensure_com();
        let mut made = Vec::new();
        for target in items {
            let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { continue };
            let base = format!("{} - {}", name.to_string_lossy(), t!("Kısayol"));
            let mut link = parent.join(format!("{base}.lnk"));
            let mut n = 2;
            while link.exists() {
                link = parent.join(format!("{base} ({n}).lnk"));
                n += 1;
            }
            match rf_win::shortcut::create(&link, &target) {
                Ok(()) => made.push(link),
                Err(e) => log::warn!("shortcut: {e:#}"),
            }
        }
        // (Ctrl+Z takes them away, and does not undo the operation before them: see `paste_shortcuts`)
        if !made.is_empty() {
            crate::undo::push(crate::undo::UndoOp::CreatedAll { paths: made });
        }
    });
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
                    rf_win::sta::run(move |_| {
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
    let prefer_classic = prefs.prefer_classic_commands;
    let ready = matches!(rest, Pending::Ready(_));
    let mut items = packaged_items(packaged);
    let mut classic: Vec<Item> = match &rest {
        Pending::Ready(r) => r.to_vec(),
        _ => Vec::new(),
    };
    note_seen(&items, CommandOrigin::NewMenu, names);
    note_seen(&classic, CommandOrigin::Classic, names);
    match prefs.program_commands {
        ProgramCommands::Both => {}
        ProgramCommands::NewMenu => classic.clear(),
        ProgramCommands::Classic => items.clear(),
    }
    let hidden = |it: &Item| item_title(it).is_some_and(|t| prefs.hidden_commands.contains(&command_key(&t, names).0));
    items.retain(|it| !hidden(it));
    classic.retain(|it| !hidden(it));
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
    names.dedup();
    names
}

/// A command as it is hidden and listed: its name with the items' `names` it carries taken out ("Compress to "Song.zip"" →
/// "Compress to "….zip""), also where the program cut one short with an ellipsis ("Extract to strata-engine-0.1.58-win..." →
/// "Extract to …"). (Its key, compared as `plain_title` compares; the name as listed.)
pub(crate) fn command_key(title: &str, names: &[String]) -> (String, String) {
    const MARK: char = '\u{1}';
    let mut t = title.replace('&', "");
    for n in names {
        if t.contains(n.as_str()) {
            t = t.replace(n.as_str(), &MARK.to_string());
            continue;
        }
        // a start of the name, of 6 characters or more, cut short with an ellipsis
        let cuts: Vec<usize> = n.char_indices().map(|(i, _)| i).filter(|&i| n[..i].chars().count() >= 6).collect();
        for &end in cuts.iter().rev() {
            let start = &n[..end];
            if let Some(found) = ["...", "…"].iter().map(|e| format!("{start}{e}")).find(|cut| t.contains(cut.as_str())) {
                t = t.replace(&found, &MARK.to_string());
                break;
            }
        }
    }
    let shown = t.replace(MARK, "…");
    (plain_title(&shown), shown)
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

/// A title without a one-letter access key in brackets at its end ("Bandizip (B)" -> "Bandizip"), with the `&` already gone. Pure.
fn strip_bracket_key(title: &str) -> &str {
    let t = title.trim_end();
    let cut = |open: char, close: char| {
        let inner = t.strip_suffix(close)?;
        let at = inner.rfind(open)?;
        let key = &inner[at + open.len_utf8()..];
        (key.chars().count() == 1 && key.chars().all(|c| c.is_alphanumeric())).then(|| t[..at].trim_end())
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
}

#[cfg(test)]
mod program_commands_tests {
    use super::{Packaged, item_title, plain_title, with_packaged};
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
    fn the_menu_lists_the_programs_commands_settings_asks_for() {
        let new = || vec![Packaged { id: 0, title: "Bandizip".into(), mnemonic: None, icon: None, enabled: true, sub: Vec::new() }];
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
/// click. Read again when the folder's modification time changes (an entry added, removed or renamed). Call on the shell's worker
/// thread.
fn send_to_targets() -> Vec<SendTarget> {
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

/// The "Send to" submenu: the SendTo folder's entries, then the removable and network drives, as Explorer's menu has them. A click
/// drops the items on the entry (a copy or a link, never a move), on the shell's worker thread.
fn send_to_items(targets: Vec<SendTarget>, drives: Vec<(PathBuf, String, L)>, items: Vec<PathBuf>) -> Pending {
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
        out.extend(drives.into_iter().map(|(root, name, l)| Item::action(name, icon(l), send(root, items.clone()))));
    }
    if out.is_empty() {
        out.push(Item::action(t!("Boş"), icon(L::Send), |_, _| {}).enabled(false));
    }
    Pending::Ready(Rc::new(out))
}

/// "Open with", with the user's own programs for the file's type first (in their order), then what Windows offers. Without a list
/// for the type the submenu is Windows' alone. The programs are there also when the shell's part failed.
fn with_own_programs(me: &Me, own: Vec<OwnProgram>, rest: Pending) -> Pending {
    if own.is_empty() {
        return rest;
    }
    let mut items: Vec<Item> = own
        .into_iter()
        .map(|(program, picture)| {
            let picture = picture.as_ref().and_then(crate::image_cache::to_render_image).map(MenuIcon::Image).unwrap_or_else(|| icon(L::AppWindow));
            let label = rf_core::openrules::program_label(&program);
            Item::action(label, picture, act(me, move |v, window, cx| v.open_selection_in(program.clone(), window, cx)))
        })
        .collect();
    if let Pending::Ready(more) = &rest
        && !more.is_empty()
    {
        items.push(Item::Separator);
        items.extend(more.iter().cloned());
    }
    Pending::Ready(Rc::new(items))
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
        ShellItem { id: 0, label: label.into(), hint: None, mnemonic: None, verb: verb.into(), icon: None, enabled: true, separator: false, children, deferred: None }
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

/// The rows of "Open with": the shell's, but "Choose another app" (the `openas` verb) is ours, the chooser shown directly as a double
/// click on a type nothing opens shows it: the verb goes through the type's registry keys, which a security suite (360 Total Security)
/// rewrites, and its window then came up blank (issue 1147).
fn open_with_items(me: &Me, session: u64, children: Vec<ShellItem>, cx: &mut App) -> Vec<Item> {
    let v = tidy(children);
    let at = v.iter().position(|c| c.verb.eq_ignore_ascii_case("openas"));
    let Some(at) = at else { return to_items(me, session, &v, cx) };
    let label = v[at].label.clone();
    let rest: Vec<ShellItem> = v.into_iter().enumerate().filter(|(i, _)| *i != at).map(|(_, c)| c).collect();
    let mut items = to_items(me, session, &rest, cx);
    items.insert(at.min(items.len()), Item::action(label, icon(L::LayoutGrid), act(me, |v, _, _| v.open_with())));
    items
}

fn split_shell_items(me: &Me, session: u64, shell: Vec<ShellItem>, background: bool, send_to_names: &[String], cx: &mut App) -> (Pending, Pending, Pending) {
    let is_hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
    let has_child_verb = |it: &ShellItem, verb: &str| it.children.iter().any(|c| c.verb.eq_ignore_ascii_case(verb));

    let mut more_src = Vec::new();
    let mut open_with: Option<Vec<ShellItem>> = None;
    let mut new: Option<Vec<ShellItem>> = None;
    for it in shell {
        if !it.children.is_empty() && has_child_verb(&it, "openas") {
            open_with = Some(it.children.clone());
            continue;
        }
        if !it.children.is_empty() && has_child_verb(&it, "NewFolder") {
            new = Some(it.children.clone());
            continue;
        }
        if it.verb.eq_ignore_ascii_case("openas") && open_with.is_none() {
            // a single "Open with…" entry: say what it does
            open_with = Some(vec![ShellItem { label: t!("Başka bir uygulama seç").into(), ..it.clone() }]);
        }
        if is_hidden(&it) || is_shells_send_to(&it, send_to_names) {
            continue;
        }
        more_src.push(it);
    }
    let more = to_items(me, session, &tidy(more_src), cx);

    let open_with = match open_with {
        Some(v) => Pending::Ready(Rc::new(open_with_items(me, session, v, cx))),
        None => Pending::Ready(Rc::new(vec![Item::action(t!("Başka bir uygulama seç"), icon(L::LayoutGrid), act(me, |v, _, _| v.open_with()))])),
    };
    let new = match new.filter(|_| background) {
        Some(v) => {
            // ours for Folder and Text (inline rename), the shell for every other template; Folder and Shortcut first, then the
            // kinds of file by name (`new_menu_order`)
            let mut rest: Vec<ShellItem> = v
                .into_iter()
                .filter(|c| !c.separator && !c.verb.eq_ignore_ascii_case("NewFolder") && !c.verb.eq_ignore_ascii_case(".txt"))
                .collect();
            let link = rest.iter().position(|c| c.verb.eq_ignore_ascii_case("NewLink")).map(|i| rest.remove(i));
            let mut items = vec![own_new_folder(me)];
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

/// Fills the "more" submenu of an open menu with the shell's items for `target` (sidebar,
/// drives…); `me` receives "Rename" if the shell asks for it.
pub fn load_shell_more(menu: WeakEntity<fluent_menu::MenuView>, target: ShellTarget, me: Me, cx: &mut App) {
    let (tx, rx) = oneshot::channel();
    rf_win::sta::run(move |owner| {
        let _ = tx.send(rf_win::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
    });
    cx.spawn(async move |cx| {
        let r = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
        let _ = cx.update(|cx| {
            let pending = match r {
                Ok((session, shell)) => {
                    let is_hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
                    let keep: Vec<ShellItem> = shell.into_iter().filter(|it| !is_hidden(it)).collect();
                    Pending::Ready(Rc::new(to_items(&me, session, &tidy(keep), cx)))
                }
                Err(e) => {
                    log::warn!("shell menu: {e}");
                    Pending::Failed
                }
            };
            if let Some(m) = menu.upgrade() {
                m.update(cx, |m, cx| m.set_pending("more", pending, cx));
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
            let mut item = Item::action(it.label.clone(), icon, move |_, cx| invoke_shell(&me, session, id, cx)).enabled(it.enabled).mnemonic(it.mnemonic);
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
    rf_win::sta::run(move |owner| {
        let r = rf_win::ctxmenu::invoke(owner, session, id, cursor());
        if let Err(e) = &r {
            log::warn!("shell command: {e:#}");
        }
        // (a command of Windows' own changes the folder behind our back: as in `show_native_menu`)
        let touched = matches!(r, Ok(MenuOutcome::Invoked(_))).then(|| dir.map(|d| crate::status_center::within(&[d]))).flatten();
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
                _ => {}
            }
        });
    })
    .detach();
}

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

impl FolderView {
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
            menu.quick.push(Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, act(&me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))));
            menu.items.push(Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None });
        } else {
            // view, sort and group on the folder background, as in a disk folder (issue 1084: a phone's folder had no way to sort)
            let mp = cx.global::<crate::settings::Settings>().menu.clone();
            menu.items.push(Item::sub(t!("Sayfa düzeni"), icon(L::LayoutGrid), layout_items(&me, self.view_mode, self.grid_style, cx)));
            menu.items.push(Item::sub(t!("Sırala"), icon(L::ArrowUpDown), sort_items(&me, self.sort, self.sort_offers(cx), self.property_sort_items(&me, cx))));
            let mut group_menu = group_items(&me, self.group, self.items_have_paths());
            group_menu.extend(self.property_group_items(&me, cx));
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
        let target = match items.as_slice() {
            [] => ShellTarget::Background(PathBuf::from(&parsing)),
            [one] => ShellTarget::One(one.clone()),
            _ => ShellTarget::Items(items),
        };
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run(move |owner| {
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
