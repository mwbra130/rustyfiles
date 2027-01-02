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
use rf_core::desktop::grid::{IconSize, Room};
use rf_core::desktop::items::{ItemId, Origin};
use rf_core::desktop::store::SortName;
use rf_win::ctxmenu::{ExtraItem, ExtraSub, MenuOutcome, ShellItem, ShellTarget, SubMark, SubRow};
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
    // (the Recycle Bin's: "Geri Dönüşüm Kutusu'nu boşalt" is ours, and stood in the menu twice)
    "empty",
    // (the empty desktop's own rows of ours, "Görüntü ayarları" and "Kişiselleştir")
    "display",
    "personalize",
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
        ItemCmd::PinToStart => Item::action(t!("Başlat'a sabitle"), icon(L::Pin), act(me, |v, _, cx| v.pin_selection_to_start(cx))),
        ItemCmd::PinToDock => Item::action(t!("Dock'a sabitle"), icon(L::Pin), act(me, |v, _, cx| v.pin_selection_to_dock(cx))),
        ItemCmd::CreateShortcut => Item::action(t!("Kısayol oluştur"), icon(L::Link), act(me, |v, _, cx| v.create_shortcuts(cx))),
        ItemCmd::EmptyBin => Item::action(t!("Geri Dönüşüm Kutusu'nu boşalt"), icon(L::Trash), act(me, |v, w, cx| v.empty_bin(w, cx))),
        ItemCmd::CopyPath => Item::action(t!("Öğe yolunu kopyala"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_paths_as_text(cx))).hint(crate::keymap_editor::menu_keys("Ctrl+Shift+C", cx)),
        // the same Compress row a file window has (issue 2094): a click makes the format chosen in Settings and
        // hovering shows the archive dialog and the other formats
        ItemCmd::Compress => {
            let quick = cx.global::<crate::settings::Settings>().quick_compress;
            let paths: crate::ctx_menu::SharedPaths = paths.into();
            let quick_items = paths.clone();
            let sub_items = crate::ctx_menu::compress_menu(&paths);
            match crate::ctx_menu::quick_compress_format(quick) {
                Some(f) => Item::sub_click(t!("Sıkıştır"), icon(L::Archive), sub_items, move |_, cx| crate::ctx_menu::quick_compress(cx, quick_items.clone(), f)),
                None => Item::sub(t!("Sıkıştır"), icon(L::Archive), sub_items),
            }
        }
        ItemCmd::Extract => crate::ctx_menu::extract_item(&paths.into(), cx),
        ItemCmd::SetBackground => crate::ctx_menu::background_item(paths.first().cloned().unwrap_or_default()),
        // the same Ferry submenu a file window has (issue 8104)
        ItemCmd::Ferry => Item::sub(t!("Ferry ile gönder"), icon(L::Send), crate::ferry::menu_items(&paths.into(), cx)),
        ItemCmd::Properties => Item::action(t!("Özellikler"), icon(L::Wrench), act(me, |v, _, cx| v.properties(cx))).hint(crate::keymap_editor::menu_keys("Alt+Enter", cx)),
    }
}

/// "Run as administrator" as the side button of Open, as a file window's menu has it. WHY: on the desktop, where most program
/// shortcuts are, it was only under "Show more options" (a Discord report, 2027-01-01).
fn run_as_admin_beside(open: Item, program: PathBuf) -> Item {
    open.side(L::ShieldCheck, t!("Yönetici olarak çalıştır"), true, move |_, _| {
        let p = program.clone();
        rf_win::sta::run(move |owner| {
            if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &ShellTarget::One(p), "runas", cursor()) {
                log::warn!("desktop runas: {e:#}");
            }
        });
    })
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
const DESKTOP_MENU_PASTE: u32 = 5;
/// The classic item menu's Ferry row (issue 8104) and the rows of the second menu it opens.
const DESKTOP_MENU_FERRY: u32 = 6;
const DESKTOP_MENU_FERRY_BASE: u32 = 10_000;
/// The rows of the classic menu's View and Sort by: this plus the row's place in `classic_subs`' list.
const DESKTOP_MENU_LAYOUT: u32 = 100;

/// What a row of the classic menu's View or Sort by does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum LayoutCmd {
    Size(IconSize),
    Room(Room),
    AutoArrange(bool),
    Align(bool),
    ShowIcons(bool),
    Sort(SortName),
}

/// How the desktop is laid out now: what the marks in View and Sort by stand on.
struct LayoutNow {
    size: IconSize,
    room: Room,
    sort: SortName,
    descending: bool,
    align: bool,
    auto: bool,
    shown: bool,
}

/// "View" and "Sort by" for Windows' own menu, the same rows and marks as in ours, and what each row does (its id is
/// `DESKTOP_MENU_LAYOUT` and its place in the list). WHY: on Windows' desktop those two are Explorer's, so with "Always the classic
/// Windows menu" on, rustyfiles' desktop had no way to change the icon size or the order (a Discord report, 2026-12-26).
fn classic_subs(ctx: &BgCtx, now: &LayoutNow) -> (Vec<ExtraSub>, Vec<LayoutCmd>) {
    let mut does = Vec::new();
    let mut row = |label: String, cmd: LayoutCmd, enabled: bool, mark: SubMark| {
        does.push(cmd);
        SubRow::Item { id: DESKTOP_MENU_LAYOUT + does.len() as u32 - 1, label, enabled, mark }
    };
    let dot = |on: bool| if on { SubMark::Dot } else { SubMark::None };
    let check = |on: bool| if on { SubMark::Check } else { SubMark::None };
    let mut view = Vec::new();
    for r in view_menu(ctx) {
        view.push(match r {
            Row::Sep | Row::More => SubRow::Separator,
            Row::Cmd(cmd, enabled) => match cmd {
                ViewCmd::Size(s) => row(format!("{}\t{}", size_label(s), size_hint(s)), LayoutCmd::Size(s), enabled, dot(now.size == s)),
                ViewCmd::Spacing => SubRow::Sub(ExtraSub {
                    label: t!("Simge aralığı").into(),
                    rows: Room::ALL.iter().map(|&r| row(room_label(r).into(), LayoutCmd::Room(r), enabled, dot(now.room == r))).collect(),
                }),
                ViewCmd::AutoArrange => row(t!("Simgeleri otomatik düzenle").into(), LayoutCmd::AutoArrange(!now.auto), enabled, check(now.auto)),
                ViewCmd::AlignToGrid => row(t!("Simgeleri kılavuz çizgisine hizala").into(), LayoutCmd::Align(!now.align), enabled, check(now.align)),
                ViewCmd::ShowIcons => row(t!("Masaüstü öğelerini göster").into(), LayoutCmd::ShowIcons(!now.shown), enabled, check(now.shown && enabled)),
            },
        });
    }
    let mut subs = vec![ExtraSub { label: crate::i18n::tx("Görünüm", "View").into(), rows: view }];
    if !ctx.hide_sort {
        let rows = SORT_ORDER
            .iter()
            .map(|&k| {
                let way = sort_hint(now.sort, now.descending, k).map(|h| format!("\t{h}")).unwrap_or_default();
                row(format!("{}{way}", sort_label(k)), LayoutCmd::Sort(k), true, dot(now.sort == k))
            })
            .collect();
        subs.push(ExtraSub { label: t!("Sıralama ölçütü").into(), rows });
    }
    (subs, does)
}

impl DesktopView {
    fn run_layout(&mut self, cmd: LayoutCmd, cx: &mut Context<Self>) {
        match cmd {
            LayoutCmd::Size(s) => self.set_icon_size(s, cx),
            LayoutCmd::Room(r) => self.set_room(r, cx),
            LayoutCmd::AutoArrange(on) => self.set_auto_arrange_mode(on, cx),
            LayoutCmd::Align(on) => self.set_align(on, cx),
            LayoutCmd::ShowIcons(on) => self.set_show_icons(on, cx),
            LayoutCmd::Sort(k) => self.choose_sort(k, cx),
        }
    }

    fn choose_sort(&mut self, k: SortName, cx: &mut Context<Self>) {
        let now = self.store.get().sort;
        let (key, descending) = sort_choice(now.key, now.descending, k);
        self.sort_by(key, descending, cx)
    }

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
                    _ => Some(ShellTarget::Items(paths.into())),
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
        // (issue 8104: the classic menu gets the Ferry row too; a system icon has no file to send)
        let ferry_paths: Vec<PathBuf> = if crate::ferry::running(cx) && ids.iter().all(|i| self.item(i).is_some_and(|it| !it.is_virtual())) { self.paths_of(&ids) } else { Vec::new() };
        if should_use_classic(menu_set.always_classic, menu_set.shift_classic, shift) {
            if let Some(target) = self.item_shell_target(&ids, user_only, single) {
                let pt = cursor();
                let hidden = match &target {
                    ShellTarget::One(p) => crate::ctx_menu::native_hidden_filter(menu_set, std::slice::from_ref(p), p.parent().unwrap_or(p)),
                    ShellTarget::Items(paths) => crate::ctx_menu::native_hidden_filter(menu_set, paths, paths.first().and_then(|p| p.parent()).unwrap_or(std::path::Path::new(""))),
                    ShellTarget::Background(dir) | ShellTarget::Desktop(dir) => crate::ctx_menu::native_hidden_filter(menu_set, &[], dir),
                };
                let extra: Vec<ExtraItem> = if ferry_paths.is_empty() { Vec::new() } else { vec![ExtraItem { id: DESKTOP_MENU_FERRY, label: t!("Ferry ile gönder").into(), enabled: true }] };
                let (tx, rx) = oneshot::channel();
                rf_win::sta::run_menu(move |owner| {
                    let r = match &target {
                        ShellTarget::One(p) => rf_win::ctxmenu::show_for_one(owner, p, pt, shift, &extra, hidden.as_deref()),
                        ShellTarget::Items(paths) => rf_win::ctxmenu::show_for_items(owner, paths, pt, shift, &extra, hidden.as_deref()),
                        ShellTarget::Background(dir) => rf_win::ctxmenu::show_for_background(owner, dir, pt, shift, &[], hidden.as_deref()),
                        ShellTarget::Desktop(dir) => rf_win::ctxmenu::show_for_desktop(owner, dir, pt, shift, &[], &[], hidden.as_deref()),
                    };
                    if let Err(e) = &r {
                        log::warn!("desktop native item menu: {e:#}");
                    }
                    let _ = tx.send(r.ok());
                });
                cx.spawn(async move |_, cx| {
                    let outcome = rx.await;
                    let _ = me.update(cx, |v, cx| match outcome {
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_FERRY))) => v.ferry_menu(ferry_paths.clone(), cx),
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
                        .is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("url"))
            });
        let set = cx.global::<crate::settings::Settings>();
        let start_pin = super::open::hands_over()
            && crate::dock::parts::dock_runs(set)
            && set.dock_own_start
            && self.item(&ids[0]).is_some_and(|it| !it.is_virtual() && rf_win::dock::startpins::takes(std::path::Path::new(&it.name), it.is_dir));
        let archives = ids.iter().all(|i| self.item(i).is_some_and(|it| rf_archive::is_supported(std::path::Path::new(&it.name))));
        let image = single && self.item(&ids[0]).is_some_and(|it| rf_win::fileactions::is_image(std::path::Path::new(&it.name)));
        let ctx = ItemCtx { read_only: self.read_only(), bin_full, bin_locked: self.is_scratch(), compress: cx.global::<crate::settings::Settings>().menu.compress, archives, image, dock_pin, start_pin, ferry: crate::ferry::running(cx) };
        let as_admin = self.admin_program(&ids);
        let items: Vec<Item> = item_menu(&kinds, ctx)
            .into_iter()
            .map(|row| match row {
                Row::Sep => Item::Separator,
                Row::More => Item::Sub { hint: None, mnemonic: None, label: t!("Diğer seçenekleri göster").into(), icon: icon(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None },
                Row::Cmd(cmd, enabled) => {
                    let row = item_of(&me, cmd, &self.paths_of(&ids), cx).enabled(enabled);
                    match (cmd, &as_admin) {
                        (ItemCmd::Open, Some(p)) => run_as_admin_beside(row, p.clone()),
                        _ => row,
                    }
                }
            })
            .collect();
        let q = item_quick(&kinds, ctx);
        // (a system icon such as the Recycle Bin can do none of the four: four dimmed rows would only push its own commands down)
        let any = q.cut || q.copy || q.rename || q.delete;
        let quick = if !any { Vec::new() } else { vec![
            Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), q.cut, act(&me, |v, _, cx| v.copy_selection(Transfer::Move, cx))).keys("Ctrl+X"),
            Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), q.copy, act(&me, |v, _, cx| v.copy_selection(Transfer::Copy, cx))).keys("Ctrl+C"),
            Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), q.rename, act(&me, |v, w, cx| v.begin_rename(w, cx))).keys("F2"),
            // (Shift held at the click deletes for good, as in a folder's menu)
            Quick::new(L::Trash, t!("Sil  (Del)"), q.delete, act(&me, |v, w, cx| v.delete_selection(crate::ctx_menu::shift_down(), w, cx))).keys("Del"),
        ] };
        let view = fluent_menu::show_on_desktop(Menu { quick, items }, window.mouse_position(), window, cx);

        // the shell's own commands for the selection: one origin only (they must share a parent folder)
        match self.item_shell_target(&ids, user_only, single) {
            Some(t) => self.load_shell(view.downgrade(), t, false, Vec::new(), cx),
            None => {
                let none = self.shell_items_off();
                view.update(cx, |m, cx| m.set_pending("more", none, cx));
            }
        }
    }

    /// The one selected program, or shortcut to a program, that can be started as administrator.
    fn admin_program(&self, ids: &[ItemId]) -> Option<PathBuf> {
        let [id] = ids else { return None };
        if self.item(id).is_none_or(|it| it.is_dir || it.is_virtual()) {
            return None;
        }
        self.path_of(id).filter(|p| rf_win::fileactions::is_runnable(p) || rf_win::fileactions::is_program_shortcut(p))
    }

    /// The second menu of the classic menu's Ferry row: the devices nearby and Ferry's settings (issue 8104).
    fn ferry_menu(&self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let peers = crate::ferry::peers(cx);
        let mut items: Vec<ExtraItem> = peers.iter().enumerate().map(|(i, p)| ExtraItem { id: DESKTOP_MENU_FERRY_BASE + i as u32, label: p.name.clone(), enabled: true }).collect();
        if items.is_empty() {
            items.push(ExtraItem { id: DESKTOP_MENU_FERRY_BASE - 1, label: t!("Yakında cihaz yok").to_string(), enabled: false });
        }
        let settings_id = DESKTOP_MENU_FERRY_BASE + peers.len() as u32;
        items.push(ExtraItem { id: settings_id, label: t!("Ferry ayarları…").to_string(), enabled: true });
        let (tx, rx) = oneshot::channel::<Option<u32>>();
        rf_win::sta::run(move |owner| {
            let _ = tx.send(rf_win::ctxmenu::show_simple(owner, cursor(), &items));
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Some(id)) = rx.await {
                cx.update(|cx| {
                    if id == settings_id {
                        crate::ferry::open_settings(cx);
                    } else if let Some(peer) = id.checked_sub(DESKTOP_MENU_FERRY_BASE).and_then(|i| peers.get(i as usize)) {
                        crate::ferry::send(peer, paths.clone(), cx);
                    }
                });
            }
        })
        .detach();
    }

    /// What "Show more options" holds when the shell's own commands are not offered: one line that says why (not "could not be loaded",
    /// which would read as a fault).
    fn shell_items_off(&self) -> Pending {
        let why = if self.read_only() { t!("Salt okunur önizlemede kapalı") } else { t!("Bu öğeler için kullanılamıyor") };
        Pending::Ready(Rc::new(vec![Item::action(why, MenuIcon::None, |_, _| {}).enabled(false)]))
    }

    /// Opens the menu of the empty desktop. The right click that brings the desktop to the front opens it too, so after a delete the
    /// menu waits until the bin was looked at: it offered to undo a delete whose files were gone (issue 7819). A drive that is slow to
    /// answer holds it up for a moment only.
    pub(super) fn show_background_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(look) = crate::undo::forgetting_emptied(cx) else { return self.open_background_menu(window, cx) };
        let limit = cx.background_executor().timer(std::time::Duration::from_millis(150));
        cx.spawn_in(window, async move |this, cx| {
            futures::future::select(look, limit).await;
            let _ = this.update_in(cx, |v, window, cx| v.open_background_menu(window, cx));
        })
        .detach();
    }

    /// The menu of the empty desktop, at the pointer. WHICH commands it holds, and in which groups, is `menu_plan::background_menu`'s
    /// (tested; it follows Windows 11's own menu); this draws them.
    fn open_background_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let read_only = self.read_only();
        let (size, room, sort, align, auto) = {
            let st = self.store.get();
            (st.icon_size_step(), st.room, st.sort, st.align_to_grid, st.auto_arrange)
        };
        let (undo, redo) = crate::undo::next_labels();
        let ctx = BgCtx {
            read_only,
            // (files with paths, or another program's files with none: a remote desktop session's, which `paste` takes too; issue 4141)
            clipboard_files: rf_win::clipboard::has_files() || rf_win::vfiles::clipboard_has(),
            undo: undo.map(str::to_string),
            redo: redo.map(str::to_string),
            has_folder: self.backend.as_ref().and_then(|b| b.target_dir()).is_some(),
            icons_forced_hidden: super::choices::hidden_without_the_menu(
                self.backend.as_ref().filter(|b| !b.is_scratch()).map(|_| rf_core::desktop::virtuals::read(&rf_win::desktop::registry::SystemRegistry)),
            ),
            slideshow: self.slideshow_running(),
            hide_refresh: !cx.global::<crate::settings::Settings>().menu.refresh,
            hide_sort: !cx.global::<crate::settings::Settings>().menu.sort,
            hide_terminal: !cx.global::<crate::settings::Settings>().menu.terminal,
        };
        let shown = !super::choices::menu_hidden();
        let shift = shift_held();
        let menu_set = &cx.global::<crate::settings::Settings>().menu;
        if should_use_classic(menu_set.always_classic, menu_set.shift_classic, shift) && !read_only {
            if let Some(dir) = self.backend.as_ref().and_then(|b| b.target_dir()) {
                let pt = cursor();
                let extra = vec![
                    ExtraItem { id: DESKTOP_MENU_REFRESH, label: crate::keymap_editor::native_label(t!("Yenile\tCtrl+R"), "Ctrl+R", cx), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_PASTE, label: crate::keymap_editor::native_label(t!("Yapıştır\tCtrl+V"), "Ctrl+V", cx), enabled: ctx.clipboard_files },
                    ExtraItem { id: DESKTOP_MENU_DISPLAY, label: t!("Görüntü ayarları").into(), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_PERSONALIZE, label: t!("Kişiselleştir").into(), enabled: true },
                    ExtraItem { id: DESKTOP_MENU_OPEN_IN_RF, label: t!("rustyfiles'ta aç").into(), enabled: true },
                ];
                let (subs, does) = classic_subs(&ctx, &LayoutNow { size, room, sort: sort.key, descending: sort.descending, align, auto, shown });
                let hidden = crate::ctx_menu::native_hidden_filter(menu_set, &[], &dir);
                let (tx, rx) = oneshot::channel();
                rf_win::sta::run_menu(move |owner| {
                    let r = rf_win::ctxmenu::show_for_desktop(owner, &dir, pt, shift, &extra, &subs, hidden.as_deref());
                    if let Err(e) = &r {
                        log::warn!("desktop native background menu: {e:#}");
                    }
                    let _ = tx.send(r.ok());
                });
                cx.spawn_in(window, async move |_, cx| {
                    let outcome = rx.await;
                    let _ = me.update_in(cx, |v, window, cx| match outcome {
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_REFRESH))) => v.refresh(cx),
                        Ok(Some(MenuOutcome::Custom(DESKTOP_MENU_PASTE))) => v.paste(Via::Menu, window, cx),
                        Ok(Some(MenuOutcome::Custom(id))) if id >= DESKTOP_MENU_LAYOUT => {
                            if let Some(&cmd) = does.get((id - DESKTOP_MENU_LAYOUT) as usize) {
                                v.run_layout(cmd, cx);
                            }
                        }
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
        let p = crate::theme::Palette::for_window(window);
        // the chosen one of a group is marked with a dot in front (a check mark is for switches)
        let dot = |on: bool| if on { MenuIcon::Dot(p.text) } else { MenuIcon::None };

        let room_items: Vec<Item> = Room::ALL.iter().map(|&r| Item::action(room_label(r), dot(room == r), act(&me, move |v, _, cx| v.set_room(r, cx)))).collect();
        let view_items: Vec<Item> = view_menu(&ctx)
            .into_iter()
            .map(|row| match row {
                Row::Sep | Row::More => Item::Separator,
                Row::Cmd(cmd, enabled) => match cmd {
                    ViewCmd::Size(s) => Item::action(size_label(s), dot(size == s), act(&me, move |v, _, cx| v.set_icon_size(s, cx))).hint(size_hint(s)),
                    ViewCmd::Spacing => Item::sub(t!("Simge aralığı"), MenuIcon::None, room_items.clone()),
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
                    act(&me, move |v, _, cx| v.choose_sort(k, cx)),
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
        let view = fluent_menu::show_on_desktop(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
        let own = more_prefix(&ctx);
        match self.backend.as_ref().and_then(|b| b.target_dir()).filter(|_| !read_only) {
            Some(dir) => self.load_shell(view.downgrade(), ShellTarget::Desktop(dir), true, own, cx),
            None => {
                let none = with_own(own.iter().map(|c| own_more_item(&me, c.clone())).collect(), self.shell_items_off());
                view.update(cx, |m, cx| m.set_pending("more", none, cx));
            }
        }
    }

    /// Fills "Show more options" (and, for the background, the shell's templates under "New") when the shell has answered.
    fn load_shell(&mut self, menu: WeakEntity<MenuView>, target: ShellTarget, background: bool, own: Vec<BgCmd>, cx: &mut Context<Self>) {
        let file_type = match &target {
            ShellTarget::One(p) if !background => crate::ctx_menu::file_type_of(std::slice::from_ref(p)),
            ShellTarget::Items(list) if !background => crate::ctx_menu::file_type_of(list),
            _ => String::new(),
        };
        let _ = menu.update(cx, |m, _| m.expect_rows(if background { "desktop background" } else { "desktop items" }, file_type));
        let names = crate::ctx_menu::names_of_target(&target);
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run_menu(move |owner| {
            let _ = tx.send(rf_win::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
        });
        let me = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
            cx.update(|cx| {
                let (more, new) = match result {
                    Ok((session, shell)) => split_shell_items(&me, session, shell, background, &names, cx),
                    Err(e) => {
                        log::warn!("desktop shell menu: {e}");
                        (Pending::Failed, Pending::Failed)
                    }
                };
                // (ours first, whatever the shell answered: they are there even when it did not)
                let more = with_own(own.iter().map(|c| own_more_item(&me, c.clone())).collect(), more);
                let inline = cx.global::<crate::settings::Settings>().menu.effective_inline_more();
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

/// The wording of the room between the icons.
fn room_label(r: Room) -> &'static str {
    match r {
        Room::Narrow => t!("Dar"),
        Room::Normal => t!("Normal"),
        Room::Wide => t!("Geniş"),
        Room::ExtraWide => t!("Çok geniş"),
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
fn split_shell_items(me: &Me, session: u64, shell: Vec<ShellItem>, background: bool, names: &[String], cx: &mut App) -> (Pending, Pending) {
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
    // (without the commands hidden one by one in Settings › Menu, as in the folder windows: issue 6396)
    let more = to_items(me, session, &tidy(more), cx);
    let more = Pending::Ready(Rc::new(crate::ctx_menu::without_hidden_commands(more, &cx.global::<crate::settings::Settings>().menu, names)));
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
            // (a kind of New that Windows makes: its rename box opens once the watcher has told of it, as for a text file, issue 7966)
            Ok(Some(MenuOutcome::NewFile(path))) => {
                if crate::settings::starts_rename_after_create(cx.global::<crate::settings::Settings>()) {
                    v.want_rename = path.file_name().map(|n| (ItemId::user(&n.to_string_lossy()), std::time::Instant::now()));
                }
                v.refresh(cx);
            }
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
    // (not `super::*`: it brings gpui's own `test`)
    use super::{BgCtx, DESKTOP_MENU_LAYOUT, IconSize, LayoutCmd, LayoutNow, Room, SortName, SubMark, SubRow, classic_subs, should_use_classic};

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

    /// A Discord report, 2026-12-26: Windows' own menu on our desktop has View and Sort by, with the marks where they belong.
    #[test]
    fn the_classic_menu_has_view_and_sort_by() {
        let ctx = |hide_sort| BgCtx { hide_sort, ..Default::default() };
        let now = LayoutNow { size: IconSize::Medium, room: Room::Normal, sort: SortName::Size, descending: true, align: true, auto: false, shown: true };
        let (subs, does) = classic_subs(&ctx(false), &now);
        assert_eq!(subs.len(), 2);
        fn flat<'a>(rows: &'a [SubRow], out: &mut Vec<(u32, &'a str, SubMark)>) {
            for r in rows {
                match r {
                    SubRow::Item { id, label, mark, .. } => out.push((*id, label, *mark)),
                    SubRow::Sub(s) => flat(&s.rows, out),
                    SubRow::Separator => {}
                }
            }
        }
        let mut rows = Vec::new();
        subs.iter().for_each(|s| flat(&s.rows, &mut rows));
        assert_eq!(rows.len(), does.len());
        assert!(rows.iter().enumerate().all(|(i, r)| r.0 == DESKTOP_MENU_LAYOUT + i as u32), "a row's id is its place in the list");
        let marked: Vec<LayoutCmd> = rows.iter().zip(&does).filter(|(r, _)| r.2 != SubMark::None).map(|(_, d)| *d).collect();
        use LayoutCmd as C;
        assert_eq!(marked, [C::Size(IconSize::Medium), C::Room(Room::Normal), C::Align(false), C::ShowIcons(false), C::Sort(SortName::Size)]);
        assert!(rows.last().is_some_and(|r| r.2 == SubMark::None) && rows.iter().any(|r| r.1.ends_with("\t\u{2193}")), "the way the order runs");
        assert_eq!(classic_subs(&ctx(true), &now).0.len(), 1, "Sort by hidden in Settings");
    }
}
