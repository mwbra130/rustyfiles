//! The desktop's two menus, built from the app's own Fluent menu (`fluent_menu`) with the shell's items loaded into "Show more
//! options" and "New" in the background, as the file list's menus do (`ctx_menu.rs`).
//!
//! The file list's helper that turns the shell's menu into our items is private to `ctx_menu.rs` and tied to the file list's view
//! (it hands "Rename" back to it). The few lines here do the same job for this view over the same `rf_win::ctxmenu` calls; the list
//! of verbs that are hidden because we show them ourselves is the file list's.

use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::oneshot;
use rf_ui::IconName as L;
use gpui::*;
use rf_core::desktop::grid::IconSize;
use rf_core::desktop::items::{ItemId, Origin};
use rf_core::desktop::store::SortName;
use rf_win::ctxmenu::{ExtraItem, MenuOutcome, ShellItem, ShellTarget};
use rf_win::fileops::Transfer;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::menupoint::Via;
use super::menu_plan::{BgCmd, BgCtx, ItemCmd, ItemCtx, Row, SORT_ORDER, ViewCmd, background_menu, item_menu, item_quick, more_prefix, size_hint, sort_choice, sort_hint, view_menu};
use super::view::DesktopView;
use crate::fluent_menu::{self, Item, Menu, MenuIcon, MenuView, Pending, Quick, Sub};
use crate::t;

type Me = WeakEntity<DesktopView>;

/// Shell verbs shown as our own commands (or that make no sense here), hidden from "Show more options": `ctx_menu.rs`'s list.
const HIDDEN_VERBS: &[&str] = &[
    "open",
    // (ours: "Dosya konumunu aç", so the shell's copy would be a second row of the same name)
    "opencontaining",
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
    "{9f156763-7844-4dc4-b2b1-901f640f5155}",
];

fn act(me: &Me, f: impl Fn(&mut DesktopView, &mut Window, &mut Context<DesktopView>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let me = me.clone();
    move |w, cx| {
        let _ = me.update(cx, |v, cx| f(v, w, cx));
    }
}

fn icon(l: L) -> MenuIcon {
    MenuIcon::Lucide(l)
}

/// The menu entry of an item command.
fn item_of(me: &Me, cmd: ItemCmd, paths: &[PathBuf], cx: &App) -> Item {
    match cmd {
        ItemCmd::Open => Item::action(t!("Aç"), icon(L::SquareArrowOutUpRight), act(me, |v, w, cx| v.open_selection(w, cx))).hint(crate::keymap_editor::menu_keys("Enter", cx)),
        ItemCmd::OpenLocation => Item::action(t!("Dosya konumunu aç"), icon(L::FolderOpen), act(me, |v, _, _| v.open_file_location())),
        ItemCmd::OpenWith => Item::action(t!("Birlikte aç…"), icon(L::AppWindow), act(me, |v, _, cx| v.open_with_selection(cx))),
        ItemCmd::PinToDock => Item::action(t!("Dock'a sabitle"), icon(L::Pin), act(me, |v, _, cx| v.pin_selection_to_dock(cx))),
        ItemCmd::CreateShortcut => Item::action(t!("Kısayol oluştur"), icon(L::Link), act(me, |v, _, cx| v.create_shortcuts(cx))),
        ItemCmd::EmptyBin => Item::action(t!("Geri Dönüşüm Kutusu'nu boşalt"), icon(L::Trash), act(me, |v, w, cx| v.empty_bin(w, cx))),
        ItemCmd::CopyPath => Item::action(t!("Öğe yolunu kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_paths_as_text(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+Shift+C", cx)),
        // the same Compress row a file window has (issue 2094): a click makes the format chosen in Settings and
        // hovering shows the archive dialog and the other formats
        ItemCmd::Compress => {
            let quick = cx.global::<crate::settings::Settings>().quick_compress;
            let quick_items = paths.to_vec();
            let sub_items = crate::ctx_menu::compress_menu(paths);
            match crate::ctx_menu::quick_compress_format(quick) {
                Some(f) => Item::sub_click(t!("Sıkıştır"), icon(L::Archive), sub_items, move |_, cx| crate::ctx_menu::quick_compress(cx, quick_items.clone(), f)),
                None => Item::sub(t!("Sıkıştır"), icon(L::Archive), sub_items),
            }
        }
        ItemCmd::Properties => Item::action(t!("Özellikler"), icon(L::Wrench), act(me, |v, _, cx| v.properties(cx))).hint(crate::keymap_editor::menu_keys("Alt+Enter", cx)),
    }
}

fn cursor() -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

fn shift_held() -> bool {
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
        GetKeyState(VK_SHIFT.0 as i32) < 0
    }
}

fn should_use_classic(always_classic: bool, shift_classic: bool, shift_held: bool) -> bool {
    always_classic || (shift_held && shift_classic)
}

const DESKTOP_MENU_REFRESH: u32 = 1;
const DESKTOP_MENU_DISPLAY: u32 = 2;
const DESKTOP_MENU_PERSONALIZE: u32 = 3;
const DESKTOP_MENU_OPEN_IN_RF: u32 = 4;

impl DesktopView {
    fn item_shell_target(&self, ids: &[ItemId], user_only: bool, single: bool) -> Option<ShellTarget> {
        let first = ids.first().and_then(|i| self.item(i)).cloned();
        // (a scratch desktop's Recycle Bin is the real one: Windows' own menu for it, with its Empty command, is not offered there)
        match first.filter(|_| !self.read_only()) {
            Some(it) if it.is_virtual() && self.is_scratch() => None,
            Some(it) if it.is_virtual() => single.then(|| ShellTarget::One(PathBuf::from(it.id.as_str()))),
            Some(it) if user_only || ids.iter().all(|i| self.item(i).is_some_and(|x| x.origin == it.origin)) => {
                let paths = self.paths_of(ids);
                match paths.len() {
                    0 => None,
                    1 => Some(ShellTarget::One(paths[0].clone())),
                    _ => Some(ShellTarget::Items(paths)),
                }
            }
            _ => None,
        }
    }

    /// The menu of the selected items, at the pointer. WHICH commands it holds is `menu_plan::item_menu`'s (tested); this draws them.
    pub(super) fn show_item_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            return;
        }
        let me = cx.entity().downgrade();
        let user_only = ids.iter().all(|i| self.item(i).is_some_and(|it| it.origin == Origin::User));
        let single = ids.len() == 1;
        let shift = shift_held();
        let menu_set = &cx.global::<crate::settings::Settings>().menu;
        if should_use_classic(menu_set.always_classic, menu_set.shift_classic, shift) {
            if let Some(target) = self.item_shell_target(&ids, user_only, single) {
                let pt = cursor();
                let (tx, rx) = oneshot::channel();
                rf_win::sta::run_menu(move |owner| {
                    let r = match &target {
                        ShellTarget::One(p) => rf_win::ctxmenu::show_for_one(owner, p, pt, shift, &[]),
                        ShellTarget::Items(paths) => rf_win::ctxmenu::show_for_items(owner, paths, pt, shift, &[]),
                        ShellTarget::Background(dir) => rf_win::ctxmenu::show_for_background(owner, dir, pt, shift, &[]),
                    };
                    if let Err(e) = &r {
                        log::warn!("desktop native item menu: {e:#}");
                    }
                    let _ = tx.send(r.ok());
                });
                cx.spawn(async move |_, cx| {
                    let outcome = rx.await;
                    let _ = me.update(cx, |v, cx| match outcome {
                        Ok(Some(MenuOutcome::Rename)) => v.rename_from_menu(cx),
                        Ok(Some(MenuOutcome::Invoked(_))) => v.refresh(cx),
                        Ok(Some(MenuOutcome::OpenLocation(target))) => {
                            crate::dock::actions::run_rustyfiles(crate::dock::actions::show_in_folder_args(&target));
                        }
                        _ => {}
                    });
                })
                .detach();
                return;
            }
        }
        let kinds = self.kinds_of(&ids);
        let bin_full = ids.iter().any(|i| self.item(i).is_some_and(|it| it.recycle_full == Some(true)));
        let dock_pin = single
            && super::open::hands_over()
            && self.item(&ids[0]).is_some_and(|it| {
                it.is_virtual()
                    || it.is_dir
                    || std::path::Path::new(&it.name)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("exe"))
            });
        let ctx = ItemCtx { read_only: self.read_only(), bin_full, bin_locked: self.is_scratch(), compress: cx.global::<crate::settings::Settings>().menu.compress, dock_pin };
        let items: Vec<Item> = item_menu(&kinds, ctx)
            .into_iter()
            .map(|row| match row {
                Row::Sep => Item::Separator,
                Row::More => Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None },
                Row::Cmd(cmd, enabled) => item_of(&me, cmd, &self.paths_of(&ids), cx).enabled(enabled),
            })
            .collect();
        let q = item_quick(&kinds, ctx);
        let quick = vec![
            Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), q.cut, act(&me, |v, _, cx| v.copy_selection(Transfer::Move, cx))),
            Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), q.copy, act(&me, |v, _, cx| v.copy_selection(Transfer::Copy, cx))),
            Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), q.rename, act(&me, |v, w, cx| v.begin_rename(w, cx))),
            Quick::new(L::Trash, t!("Sil  (Del)"), q.delete, act(&me, |v, w, cx| v.delete_selection(false, w, cx))),
        ];
        let view = fluent_menu::show_on_glass(Menu { quick, items }, window.mouse_position(), window, cx);

        // the shell's own commands for the selection: one origin only (they must share a parent folder)
        match self.item_shell_target(&ids, user_only, single) {
            Some(t) => self.load_shell(view.downgrade(), t, false, Vec::new(), cx),
            None => {
                let none = self.shell_items_off();
                view.update(cx, |m, cx| m.set_pending("more", none, cx));
            }
        }
    }

    /// What "Show more options" holds when the shell's own commands are not offered: one line that says why (not "could not be loaded",
    /// which would read as a fault).
    fn shell_items_off(&self) -> Pending {
        let why = if self.read_only() { t!("Salt okunur önizlemede kapalı") } else { t!("Bu öğeler için kullanılamıyor") };
        Pending::Ready(Rc::new(vec![Item::action(why, MenuIcon::None, |_, _| {}).enabled(false)]))
    }

    /// The menu of the empty desktop, at the pointer. WHICH commands it holds, and in which groups, is `menu_plan::background_menu`'s
    /// (tested; it follows Windows 11's own menu); this draws them.
    pub(super) fn show_background_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let read_only = self.read_only();
        let shift = shift_held();
        let menu_set = &cx.global::<crate::settings::Settings>().menu;
        if should_use_classic(menu_set.always_classic, menu_set.shift_classic, shift) && !read_only {
            if let Some(dir) = self.backend.as_ref().and_then(|b| b.target_dir()) {
                let pt = cursor();
                let extra = vec![
                    ExtraItem { id: DESKTOP_MENU_REFRESH, label: t!("Yenile\tCtrl+R").into(), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_DISPLAY, label: t!("Görüntü ayarları").into(), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_PERSONALIZE, label: t!("Kişiselleştir").into(), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_OPEN_IN_RF, label: t!("rustyfiles'ta aç").into(), enabled: true },
                ];
                let (tx, rx) = oneshot::channel();
                rf_win::sta::run_menu(move |owner| {
                    let r = rf_win::ctxmenu::show_for_background(owner, &dir, pt, shift, &extra);
                    if let Err(e) = &r {
                        log::warn!("desktop native background menu: {e:#}");
                    }
                    let _ = tx.send(r.ok());
                });
                cx.spawn(async move |_, cx| {
                    let outcome = rx.await;
                    let _ = me.update(cx, |v, cx| match outcome {
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_REFRESH))) => v.refresh(cx),
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_DISPLAY))) => v.open_settings_page("ms-settings:display"),
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_PERSONALIZE))) => v.open_settings_page("ms-settings:personalization"),
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_OPEN_IN_RF))) => v.open_desktop_folder(cx),
                        Ok(Some(MenuOutcome::Invoked(_))) => v.refresh(cx),
                        _ => {}
                    });
                })
                .detach();
                return;
            }
        }
        let (size, sort, align, auto) = {
            let st = self.store.get();
            (st.icon_size_step(), st.sort, st.align_to_grid, st.auto_arrange)
        };
        let (undo, redo) = crate::undo::next_labels();
        let ctx = BgCtx {
            read_only,
            // (files with paths, or another program's files with none: a remote desktop session's, which `paste` takes too; issue 4141)
            clipboard_files: rf_win::clipboard::has_files() || rf_win::vfiles::clipboard_has(),
            undo: undo.map(str::to_string),
            redo: redo.map(str::to_string),
            has_folder: self.backend.as_ref().and_then(|b| b.target_dir()).is_some(),
            icons_forced_hidden: super::choices::hidden_by_settings(),
            slideshow: self.slideshow_running(),
            hide_refresh: !cx.global::<crate::settings::Settings>().menu.refresh,
            hide_terminal: !cx.global::<crate::settings::Settings>().menu.terminal,
        };
        let p = crate::theme::Palette::for_window(window);
        // the chosen one of a group is marked with a dot in front (a check mark is for switches)
        let dot = |on: bool| if on { MenuIcon::Dot(p.text) } else { MenuIcon::None };
        let shown = !super::choices::menu_hidden();

        let view_items: Vec<Item> = view_menu(&ctx)
            .into_iter()
            .map(|row| match row {
                Row::Sep | Row::More => Item::Separator,
                Row::Cmd(cmd, enabled) => match cmd {
                    ViewCmd::Size(s) => Item::action(size_label(s), dot(size == s), act(&me, move |v, _, cx| v.set_icon_size(s, cx))).hint(size_hint(s)),
                    ViewCmd::AutoArrange => Item::action(t!("Simgeleri otomatik düzenle"), MenuIcon::None, act(&me, move |v, _, cx| v.set_auto_arrange_mode(!auto, cx))).checked(auto),
                    ViewCmd::AlignToGrid => Item::action(t!("Simgeleri kılavuz çizgisine hizala"), MenuIcon::None, act(&me, move |v, _, cx| v.set_align(!align, cx))).checked(align),
                    ViewCmd::ShowIcons => Item::action(t!("Masaüstü öğelerini göster"), MenuIcon::None, act(&me, move |v, _, cx| v.set_show_icons(!shown, cx))).checked(shown && enabled),
                }
                .enabled(enabled),
            })
            .collect();
        let sort_items: Vec<Item> = SORT_ORDER
            .iter()
            .map(|&k| {
                let item = Item::action(
                    sort_label(k),
                    dot(sort.key == k),
                    act(&me, move |v, _, cx| {
                        let now = v.store.get().sort;
                        let (key, descending) = sort_choice(now.key, now.descending, k);
                        v.sort_by(key, descending, cx)
                    }),
                );
                // (the chosen row says which way it runs: choosing it again turns the order round)
                match sort_hint(sort.key, sort.descending, k) {
                    Some(h) => item.hint(h),
                    None => item,
                }
            })
            .collect();

        let items: Vec<Item> = background_menu(&ctx)
            .into_iter()
            .map(|row| match row {
                Row::Sep => Item::Separator,
                Row::More => Item::Sub { hint: None, mnemonic: None, label: t!("Daha fazla seçenek göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None },
                Row::Cmd(cmd, enabled) => match cmd {
                    BgCmd::View => Item::sub(crate::i18n::tx("Görünüm", "View"), icon(L::LayoutGrid), view_items.clone()),
                    BgCmd::SortBy => Item::sub(t!("Sıralama ölçütü"), icon(L::ArrowUpDown), sort_items.clone()),
                    BgCmd::Refresh => Item::action(t!("Yenile"), icon(L::RotateCw), act(&me, |v, _, cx| v.refresh(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+R", cx)),
                    // the read-only preview creates nothing: "New" is there but off, and the shell's own commands (which can write to the
                    // Desktop: archive, send to, templates) are not offered at all
                    BgCmd::New if read_only => Item::action(t!("Yeni"), icon(L::CirclePlus), |_, _| {}).enabled(false),
                    BgCmd::New => Item::Sub { hint: None, mnemonic: None, label: t!("Yeni").into(), icon: icon(L::CirclePlus), items: Sub::Pending { key: "new", fallback: Some(Rc::new(own_new_items(&me))) }, click: None },
                    BgCmd::Paste => Item::action(t!("Yapıştır"), icon(L::ClipboardPaste), act(&me, |v, w, cx| v.paste(Via::Menu, w, cx))).hint(crate::keymap_editor::menu_keys("Ctrl+V", cx)),
                    BgCmd::PasteShortcut => Item::action(t!("Kısayol yapıştır"), icon(L::Link), act(&me, |v, _, cx| v.paste_shortcuts(cx))),
                    BgCmd::Undo(what) => Item::action(format!("{}: {what}", t!("Geri al")), icon(L::Undo2), act(&me, |_, _, cx| crate::undo::undo(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+Z", cx)),
                    BgCmd::Redo(what) => Item::action(format!("{}: {what}", t!("Yinele")), icon(L::Redo2), act(&me, |_, _, cx| crate::undo::redo(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+Y", cx)),
                    // (named for the terminal chosen, with "as administrator" beside it, as in the file list)
                    BgCmd::OpenTerminal => Item::action(crate::ctx_menu::terminal_labels().0, icon(L::SquareTerminal), act(&me, |v, _, _| v.open_terminal_here()))
                        .side(L::ShieldCheck, crate::ctx_menu::terminal_labels().1, true, act(&me, |v, _, _| v.open_terminal_admin_here())),
                    BgCmd::DisplaySettings => Item::action(t!("Görüntü ayarları"), icon(L::Monitor), act(&me, |v, _, _| v.open_settings_page("ms-settings:display"))),
                    BgCmd::NextBackground => Item::action(t!("Sonraki masaüstü arka planı"), icon(L::SkipForward), act(&me, |v, _, _| v.next_background())),
                    BgCmd::Personalize => Item::action(t!("Kişiselleştir"), icon(L::Palette), act(&me, |v, _, _| v.open_settings_page("ms-settings:personalization"))),
                    // (not at the top level: see `more_prefix`)
                    BgCmd::OpenInRustyfiles => own_more_item(&me, BgCmd::OpenInRustyfiles),
                }
                .enabled(enabled),
            })
            .collect();
        // Windows 11's desktop menu has no paste button above it: the menu is only its rows
        let view = fluent_menu::show_on_glass(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
        let own = more_prefix(&ctx);
        match self.backend.as_ref().and_then(|b| b.target_dir()).filter(|_| !read_only) {
            Some(dir) => self.load_shell(view.downgrade(), ShellTarget::Background(dir), true, own, cx),
            None => {
                let none = with_own(own.iter().map(|c| own_more_item(&me, c.clone())).collect(), self.shell_items_off());
                view.update(cx, |m, cx| m.set_pending("more", none, cx));
            }
        }
    }

    /// Fills "Show more options" (and, for the background, the shell's templates under "New") when the shell has answered.
    fn load_shell(&mut self, menu: WeakEntity<MenuView>, target: ShellTarget, background: bool, own: Vec<BgCmd>, cx: &mut Context<Self>) {
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run_menu(move |owner| {
            let _ = tx.send(rf_win::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
        });
        let me = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
            cx.update(|cx| {
                let (more, new) = match result {
                    Ok((session, shell)) => split_shell_items(&me, session, shell, background, cx),
                    Err(e) => {
                        log::warn!("desktop shell menu: {e}");
                        (Pending::Failed, Pending::Failed)
                    }
                };
                // (ours first, whatever the shell answered: they are there even when it did not)
                let more = with_own(own.iter().map(|c| own_more_item(&me, c.clone())).collect(), more);
                let inline = !cx.global::<crate::settings::Settings>().menu.shell_submenu;
                if let Some(m) = menu.upgrade() {
                    m.update(cx, |m, cx| {
                        m.set_pending("more", more, cx);
                        if background {
                            m.set_pending("new", new, cx);
                        }
                        if inline {
                            m.inline_pending("more", cx);
                        }
                    });
                }
            });
        })
        .detach();
    }
}

/// The wording of the three sizes, as Windows 11's menu has it.
fn size_label(s: IconSize) -> &'static str {
    match s {
        IconSize::Large => t!("Büyük simgeler"),
        IconSize::Medium => t!("Orta boyutlu simgeler"),
        IconSize::Small => t!("Küçük simgeler"),
    }
}

/// The wording of the sort keys.
fn sort_label(k: SortName) -> &'static str {
    match k {
        SortName::Name => t!("Ad"),
        SortName::Size => t!("Boyut"),
        SortName::Type => t!("Öğe türü"),
        SortName::Modified => t!("Değiştirme tarihi"),
    }
}

/// A command of ours that lives inside "more options" (not at the top level of the empty desktop's menu).
fn own_more_item(me: &Me, cmd: BgCmd) -> Item {
    match cmd {
        BgCmd::OpenInRustyfiles => Item::action(t!("rustyfiles'ta aç"), icon(L::FolderOpen), act(me, |v, _, cx| v.open_desktop_folder(cx))),
        // (only the command above is ever put there: `menu_plan::more_prefix`)
        _ => Item::action("", MenuIcon::None, |_, _| {}).enabled(false),
    }
}

/// Our own entries first in "more options", then the shell's (a separator between when both exist). When the shell's list could not
/// be loaded ours are still there, with one line that says so.
fn with_own(own: Vec<Item>, shell: Pending) -> Pending {
    if own.is_empty() {
        return shell;
    }
    let mut items = own;
    match shell {
        Pending::Ready(list) => {
            if !list.is_empty() {
                items.push(Item::Separator);
                items.extend(list.iter().cloned());
            }
        }
        Pending::Failed => {
            items.push(Item::Separator);
            items.push(Item::action(t!("Seçenekler yüklenemedi"), MenuIcon::None, |_, _| {}).enabled(false));
        }
    }
    Pending::Ready(Rc::new(items))
}

fn own_new_items(me: &Me) -> Vec<Item> {
    vec![
        Item::action(t!("Klasör"), MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true)), act(me, |v, _, cx| v.new_item(true, Via::Menu, cx))).hint("Ctrl+Shift+N"),
        Item::action(t!("Metin belgesi"), icon(L::FileText), act(me, |v, _, cx| v.new_item(false, Via::Menu, cx))),
    ]
}

/// The shell's menu as our two lazy lists: what is left after hiding our own commands, and the "New" templates.
fn split_shell_items(me: &Me, session: u64, shell: Vec<ShellItem>, background: bool, cx: &mut App) -> (Pending, Pending) {
    let hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
    let has_child_verb = |it: &ShellItem, verb: &str| it.children.iter().any(|c| c.verb.eq_ignore_ascii_case(verb));
    let mut more = Vec::new();
    let mut new: Option<Vec<ShellItem>> = None;
    for it in shell {
        if !it.children.is_empty() && has_child_verb(&it, "NewFolder") {
            new = Some(it.children.clone());
            continue;
        }
        // "Open with" has its own place in the file list's menu; here the shell's version stays inside "more options"
        if hidden(&it) {
            continue;
        }
        more.push(it);
    }
    let more = Pending::Ready(Rc::new(to_items(me, session, &tidy(more), cx)));
    let new = match new.filter(|_| background) {
        Some(v) => {
            // ours for Folder and Text (their rename box opens), the shell for every other template
            let rest: Vec<ShellItem> = v.into_iter().filter(|c| !c.verb.eq_ignore_ascii_case("NewFolder") && !c.verb.eq_ignore_ascii_case(".txt")).collect();
            let mut items = own_new_items(me);
            let rest = to_items(me, session, &tidy(rest), cx);
            if !rest.is_empty() {
                items.push(Item::Separator);
                items.extend(rest);
            }
            Pending::Ready(Rc::new(items))
        }
        None => Pending::Failed,
    };
    (more, new)
}

/// No leading, trailing or doubled separators.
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

fn to_items(me: &Me, session: u64, items: &[ShellItem], cx: &mut App) -> Vec<Item> {
    items
        .iter()
        .map(|it| {
            if it.separator {
                return Item::Separator;
            }
            let icon = it.icon.as_ref().map(|i| fluent_menu::shell_menu_icon(i, cx)).unwrap_or(MenuIcon::None);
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
    rf_win::sta::run_menu(move |owner| {
        let r = rf_win::ctxmenu::invoke(owner, session, id, cursor());
        if let Err(e) = &r {
            log::warn!("desktop shell command: {e:#}");
        }
        let _ = tx.send(r.ok());
    });
    let me = me.clone();
    cx.spawn(async move |cx| {
        let outcome = rx.await;
        let _ = me.update(cx, |v, cx| match outcome {
            Ok(Some(MenuOutcome::Rename)) => v.rename_from_menu(cx),
            // what the shell did (a deletion, a new item) is seen by the folder watcher; a list again does no harm
            Ok(Some(MenuOutcome::Invoked(_))) => v.refresh(cx),
            // a shortcut's "Open file location": its target in a rustyfiles window, selected (Windows' own opened File Explorer first)
            Ok(Some(MenuOutcome::OpenLocation(target))) => {
                crate::dock::actions::run_rustyfiles(crate::dock::actions::show_in_folder_args(&target));
            }
            _ => {}
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::should_use_classic;

    #[test]
    fn classic_menu_setting_matrix() {
        assert!(!should_use_classic(false, false, false));
        assert!(!should_use_classic(false, false, true));
        assert!(!should_use_classic(false, true, false));
        assert!(should_use_classic(false, true, true));
        assert!(should_use_classic(true, false, false));
        assert!(should_use_classic(true, false, true));
        assert!(should_use_classic(true, true, false));
        assert!(should_use_classic(true, true, true));
    }
}
